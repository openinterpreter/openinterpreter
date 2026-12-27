//! Own one packaged llama-server for the built-in Local Chat provider.
//! The caller checks provider policy and Chat routing, verifies the GGUF, and
//! holds the lease through the entire turn, including any streamed response.

mod listener;
mod package;
#[cfg(test)]
mod tests;

use std::fs::File;
use std::io::Read;
use std::net::Ipv4Addr;
use std::net::SocketAddrV4;
use std::net::TcpListener;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::process::Child;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

const PORT: u16 = 17654;
const PROBE_LIMIT: usize = 64 * 1024;

/// Only pass an exact catalog entry whose file has already passed digest and
/// length verification. The cache owner must keep the file stable during use.
pub struct VerifiedModel<'a> {
    pub id: &'a str,
    pub path: &'a Path,
    pub context_window: u32,
}

impl VerifiedModel<'_> {
    fn validate(&self) -> Result<(), Error> {
        if self.id.is_empty()
            || self.id.len() > 512
            || self.id.starts_with('-')
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/:".contains(&b))
            || !(1..=i32::MAX as u32).contains(&self.context_window)
            || !self.path.is_absolute()
            || !self.path.symlink_metadata().is_ok_and(|m| m.is_file())
        {
            return Err(Error::Model);
        }
        let mut magic = [0; 4];
        File::open(self.path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .map_err(|_| Error::Model)?;
        if &magic != b"GGUF" {
            return Err(Error::Model);
        }
        Ok(())
    }
}

// No child output, response bodies, model locations or OS error strings cross
// the public error boundary.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Local requires the built-in loopback Chat endpoint")]
    Endpoint,
    #[error("invalid Local model input")]
    Model,
    #[error("packaged llama-server is missing or incompatible")]
    Package,
    #[error("Local startup lock unavailable or port already occupied")]
    Busy,
    #[error("Local server failed to start or exited")]
    Child,
    #[error("Local server did not report the selected model")]
    Identity,
    #[error("Local server readiness timed out")]
    Timeout,
    #[error("Local request cancelled")]
    Cancelled,
}

struct Server {
    child: Child,
    lock: File,
    id: String,
    path: PathBuf,
    context_window: u32,
}

impl Server {
    async fn stop(mut self) -> Result<File, Error> {
        if self.child.try_wait().map_err(|_| Error::Child)?.is_none() {
            self.child.kill().await.map_err(|_| Error::Child)?;
        }
        Ok(self.lock)
    }
}

/// A single slot serializes startup, model switches and turns. No PID files or
/// externally running servers are trusted, even if their model IDs match.
pub struct Runtime {
    slot: Arc<Mutex<Option<Server>>>,
    shutdown: CancellationToken,
    state_dir: PathBuf,
    host: PathBuf,
    address: SocketAddrV4,
    timeout: Duration,
}

#[must_use = "hold the lease until the Chat response stream ends"]
pub struct Lease {
    _slot: OwnedMutexGuard<Option<Server>>,
}

impl Runtime {
    /// Use the same existing, private application state directory across processes.
    pub fn new(state_dir: &Path) -> Result<Self, Error> {
        Ok(Self {
            slot: Arc::default(),
            shutdown: CancellationToken::new(),
            state_dir: state_dir.to_owned(),
            host: std::env::current_exe()
                .and_then(std::fs::canonicalize)
                .map_err(|_| Error::Package)?,
            address: SocketAddrV4::new(Ipv4Addr::LOCALHOST, PORT),
            timeout: Duration::from_secs(120),
        })
    }

    /// Call only after checking the effective provider is the built-in Local
    /// Chat route. Use the configured base URL verbatim. Cancelling a waiter
    /// leaves the active turn alone. Cancelling startup reaps its new child.
    pub async fn acquire(
        &self,
        model: VerifiedModel<'_>,
        chat_base_url: &str,
        cancel: &CancellationToken,
    ) -> Result<Lease, Error> {
        if chat_base_url != format!("http://{}/v1", self.address) {
            return Err(Error::Endpoint);
        }
        let mut slot = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Err(Error::Cancelled),
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            slot = self.slot.clone().lock_owned() => slot,
        };
        model.validate()?;
        let binary = package::executable(&self.host)?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|_| Error::Child)?;

        if let Some(server) = slot.as_mut() {
            if server.child.try_wait().map_err(|_| Error::Child)?.is_some() {
                *slot = None;
            } else if server.id == model.id
                && server.path == model.path
                && server.context_window == model.context_window
            {
                match self.ready(server, &client, cancel).await {
                    Ok(()) => return Ok(Lease { _slot: slot }),
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(error) => {
                        if let Some(stale) = slot.take() {
                            stale.stop().await?;
                        }
                        return Err(error);
                    }
                }
            }
        }

        // Validate the replacement before stopping our previous child. Retain
        // the same interprocess lock across a switch, including the bind gap.
        if cancel.is_cancelled() || self.shutdown.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let lock = if let Some(old) = slot.take() {
            old.stop().await?
        } else {
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(self.state_dir.join("llama-server.lock"))
                .map_err(|_| Error::Busy)?;
            file.try_lock().map_err(|_| Error::Busy)?;
            file
        };
        // Never probe or adopt an existing listener. Only start on a free port.
        drop(TcpListener::bind(self.address).map_err(|_| Error::Busy)?);
        let child = Command::new(&binary)
            .env_clear()
            .current_dir(binary.parent().ok_or(Error::Package)?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .arg("--model")
            .arg(model.path)
            .args(["--alias", model.id, "--host", "127.0.0.1", "--port"])
            .arg(self.address.port().to_string())
            .args(["--jinja", "--no-webui", "--parallel", "1", "--ctx-size"])
            .arg(model.context_window.to_string())
            .spawn()
            .map_err(|_| Error::Child)?;
        let mut server = Server {
            child,
            lock,
            id: model.id.to_owned(),
            path: model.path.to_owned(),
            context_window: model.context_window,
        };
        if let Err(error) = self.ready(&mut server, &client, cancel).await {
            server.stop().await?;
            return Err(error);
        }
        *slot = Some(server);
        Ok(Lease { _slot: slot })
    }

    async fn ready(
        &self,
        server: &mut Server,
        client: &reqwest::Client,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let pid = server.child.id().ok_or(Error::Child)?;
        let address = self.address;
        let check = async {
            probe(client, address, &server.id).await?;
            tokio::task::spawn_blocking(move || listener::check(pid, address))
                .await
                .map_err(|_| Error::Busy)?
        };
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err(Error::Cancelled),
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = server.child.wait() => Err(Error::Child),
            _ = tokio::time::sleep(self.timeout) => Err(Error::Timeout),
            result = check => {
                result?;
                if server.child.try_wait().map_err(|_| Error::Child)?.is_some() {
                    return Err(Error::Child);
                }
                Ok(())
            },
        }
    }

    /// Terminal shutdown. Interrupt startup and wait for the current turn's
    /// lease to be released before killing and reaping only our own child.
    pub async fn shutdown(&self) -> Result<(), Error> {
        self.shutdown.cancel();
        let mut slot = self.slot.clone().lock_owned().await;
        if let Some(server) = slot.take() {
            server.stop().await?;
        }
        Ok(())
    }
}

async fn probe(client: &reqwest::Client, address: SocketAddrV4, id: &str) -> Result<(), Error> {
    let health = format!("http://{address}/health");
    let models = format!("http://{address}/v1/models");
    loop {
        if let Some(status) = read_json(client, &health).await? {
            if status["status"] != "ok" {
                return Err(Error::Identity);
            }
            if let Some(json) = read_json(client, &models).await? {
                let data = json["data"].as_array().ok_or(Error::Identity)?;
                return match data.as_slice() {
                    [model] if model["id"].as_str() == Some(id) => Ok(()),
                    _ => Err(Error::Identity),
                };
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn read_json(
    client: &reqwest::Client,
    url: &str,
) -> Result<Option<serde_json::Value>, Error> {
    let mut response = match client.get(url).send().await {
        Ok(response) if response.status() == reqwest::StatusCode::OK => response,
        Ok(response) if response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE => {
            return Ok(None);
        }
        Err(error) if error.is_connect() || error.is_timeout() => return Ok(None),
        _ => return Err(Error::Identity),
    };
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Identity)? {
        if chunk.len() > PROBE_LIMIT - body.len() {
            return Err(Error::Identity);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| Error::Identity)
}
