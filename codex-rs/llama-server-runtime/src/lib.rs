//! Own one packaged llama-server for the built-in Local Chat provider.
//! The caller checks provider policy and Chat routing. The runtime verifies the GGUF and
//! the caller holds its lease through the entire turn, including streamed responses.

mod cpu;
mod listener;
mod package;
#[cfg(test)]
mod tests;

use codex_gguf_cache::VerifiedFile;
use std::fs::File;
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

fn engine_command(binary: &Path) -> Result<Command, Error> {
    let mut command = Command::new(binary);
    command.env_clear();
    // Windows needs SystemRoot for loopback startup. Never inherit a caller's value.
    #[cfg(windows)]
    command.env("SystemRoot", system_windows_directory()?);
    Ok(command)
}

#[cfg(windows)]
fn system_windows_directory() -> Result<PathBuf, Error> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }

    let mut buffer = vec![0u16; 32_768];
    // SAFETY: the buffer is writable for the supplied number of UTF-16 code units.
    let len =
        unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(Error::Child);
    }
    let root = PathBuf::from(OsString::from_wide(&buffer[..len]));
    if !root.is_absolute() {
        return Err(Error::Child);
    }
    Ok(root)
}

/// Reserve this listener even when a caller changes the provider name, path
/// or wire format. It must never receive ordinary gateway credentials.
pub fn is_engine_endpoint(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    url.port() == Some(PORT)
        && url.host_str().is_some_and(|host| {
            host.trim_end_matches('.') == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| {
                        let ip = ip.to_canonical();
                        ip == Ipv4Addr::LOCALHOST || ip.is_unspecified()
                    })
        })
}

// Only an open, catalog-verified file can back a production child.
trait Binding: Send + Sync {
    #[cfg(not(target_os = "linux"))]
    fn path(&self) -> &Path;
    fn handle(&self) -> &File;
    fn current(&self, home: &Path, id: &str) -> bool;
}

impl Binding for VerifiedFile {
    #[cfg(not(target_os = "linux"))]
    fn path(&self) -> &Path {
        self.path()
    }
    fn handle(&self) -> &File {
        self.handle()
    }
    fn current(&self, home: &Path, id: &str) -> bool {
        self.current(home, id)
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
    #[error("Local model has not been downloaded")]
    Missing,
    #[error("Local model cache verification failed")]
    Cache,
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

/// The cache identity is scoped to one model and one verified child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalPrefix {
    SimpleV1,
    AdvancedV1,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrefixState {
    Cold,
    Pending,
    Ready(LocalPrefix),
}

struct Server {
    child: Child,
    lock: File,
    id: String,
    binding: Box<dyn Binding>,
    invalidated: bool,
    generation: Arc<()>,
    selection: Option<CancellationToken>,
    used: bool,
    prefix: PrefixState,
    context_window: u32,
}

impl Server {
    fn current(&mut self, home: &Path) -> bool {
        // A transient loss of identity also retires the proof. Restoring the
        // name or permissions cannot make this child trusted again.
        if self.invalidated || !self.check_file(home) {
            self.invalidated = true;
            return false;
        }
        true
    }

    fn check_file(&mut self, home: &Path) -> bool {
        let Some(pid) = self.child.id() else {
            return false;
        };
        if !self.binding.current(home, &self.id) {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let Ok(child) = std::fs::metadata(format!("/proc/{pid}/fd/0")) else {
                return false;
            };
            let Ok(ours) = self.binding.handle().metadata() else {
                return false;
            };
            if child.dev() != ours.dev() || child.ino() != ours.ino() {
                return false;
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = pid;
        matches!(self.child.try_wait(), Ok(None))
    }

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
    turns: Arc<Mutex<()>>,
    idle: Duration,
    shutdown: CancellationToken,
    state_dir: PathBuf,
    host: PathBuf,
    address: SocketAddrV4,
    timeout: Duration,
}

#[must_use = "hold the lease until the Chat response stream ends"]
pub struct Lease {
    slot: Arc<Mutex<Option<Server>>>,
    _turn: OwnedMutexGuard<()>,
    _released: tokio::sync::oneshot::Sender<()>,
    home: PathBuf,
    address: SocketAddrV4,
}

impl Lease {
    /// A tool loop can pause between requests. Never send the next prompt to
    /// a replacement listener if the child exited while the lease was held.
    pub async fn check_listener(&mut self) -> Result<(), Error> {
        let mut slot = self.slot.lock().await;
        let server = slot.as_mut().ok_or(Error::Child)?;
        let pid = server.child.id().ok_or(Error::Child)?;
        if let Err(error) = check_owner(pid, self.address).await {
            server.invalidated = true;
            return Err(error);
        }
        match server.child.try_wait() {
            Ok(None) if server.current(&self.home) => Ok(()),
            _ => Err(Error::Child),
        }
    }
}

async fn check_owner(pid: u32, address: SocketAddrV4) -> Result<(), Error> {
    tokio::task::spawn_blocking(move || listener::check(pid, address))
        .await
        .map_err(|_| Error::Busy)?
}

impl Runtime {
    /// Check the installed resource using the same host and platform rules as startup.
    /// This neither creates runtime state nor starts a child process.
    pub fn package_available() -> bool {
        std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .is_ok_and(|host| package::executable(&host).is_ok())
    }

    /// Use the same existing, private application state directory across processes.
    pub fn new(state_dir: &Path) -> Result<Self, Error> {
        Ok(Self {
            slot: Arc::default(),
            turns: Arc::default(),
            idle: Duration::from_secs(300),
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
        id: &str,
        context_window: u32,
        chat_base_url: &str,
        cancel: &CancellationToken,
    ) -> Result<Lease, Error> {
        self.acquire_catalog(id, context_window, chat_base_url, cancel, None)
            .await
    }

    /// Startup only. Withdrawal retires this selection after any foreground
    /// lease has finished. Never start a separate timer or a second owner.
    pub async fn prepare(
        &self,
        id: &str,
        context_window: u32,
        chat_base_url: &str,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        drop(
            self.acquire_catalog(id, context_window, chat_base_url, cancel, Some(cancel))
                .await?,
        );
        Ok(())
    }

    /// Keep the preparation lease through the final byte. The caller supplies
    /// only the fixed, non-streaming Local request, never a foreground turn.
    pub async fn prepare_prefix(
        &self,
        id: &str,
        context_window: u32,
        chat_base_url: &str,
        version: LocalPrefix,
        cancel: &CancellationToken,
        send: impl Future<Output = bool>,
    ) -> Result<(), Error> {
        let mut lease = self
            .acquire_catalog(id, context_window, chat_base_url, cancel, Some(cancel))
            .await?;
        self.prime_once(&mut lease, version, cancel, send).await
    }

    async fn prime_once(
        &self,
        lease: &mut Lease,
        version: LocalPrefix,
        cancel: &CancellationToken,
        send: impl Future<Output = bool>,
    ) -> Result<(), Error> {
        lease.check_listener().await?;
        {
            let mut slot = self.slot.lock().await;
            let server = slot.as_mut().ok_or(Error::Child)?;
            // Never displace a real conversation or repeat a completed hint.
            if server.used || server.prefix == PrefixState::Ready(version) {
                return Ok(());
            }
            server.prefix = PrefixState::Pending;
        }
        // A dropped future must wake the lease's withdrawal task, too.
        let abandoned = cancel.clone().drop_guard();
        // Keep status queries responsive. The lease excludes other writers.
        let result = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err(Error::Cancelled),
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = tokio::time::sleep(self.timeout.min(Duration::from_secs(90))) => Err(Error::Timeout),
            ok = send => if ok { Ok(()) } else { Err(Error::Child) },
        };
        let mut slot = self.slot.lock().await;
        if result.is_ok()
            && !cancel.is_cancelled()
            && !self.shutdown.is_cancelled()
            && let Some(server) = slot.as_mut()
            && server.current(&self.state_dir)
        {
            server.prefix = PrefixState::Ready(version);
            let _ = abandoned.disarm();
            return Ok(());
        }
        // Closing HTTP alone does not guarantee llama.cpp has stopped decoding.
        // Reap the owned child before permitting any waiting foreground lease.
        if let Some(server) = slot.take() {
            server.stop().await?;
        }
        result?;
        Err(Error::Cache)
    }

    async fn acquire_catalog(
        &self,
        id: &str,
        context_window: u32,
        chat_base_url: &str,
        cancel: &CancellationToken,
        selection: Option<&CancellationToken>,
    ) -> Result<Lease, Error> {
        self.acquire_inner(
            id,
            context_window,
            chat_base_url,
            cancel,
            selection,
            async {
                let file = codex_gguf_cache::open_verified(&self.state_dir, id, cancel)
                    .await
                    .map_err(|err| match err {
                        codex_gguf_cache::Error::Cancelled => Error::Cancelled,
                        _ => Error::Cache,
                    })?
                    .ok_or(Error::Missing)?;
                Ok(Box::new(file) as Box<dyn Binding>)
            },
        )
        .await
    }

    /// Read-only admission. Never start an engine or probe it over HTTP.
    /// A negative result requires normal full verification, never a download.
    pub async fn verified_live(&self, home: &Path, id: &str) -> bool {
        if self.state_dir != home || self.shutdown.is_cancelled() {
            return false;
        }
        let mut slot = self.slot.lock().await;
        let Some(server) = slot.as_mut() else {
            return false;
        };
        if server.id != id {
            return false;
        }
        let Some(pid) = server.child.id() else {
            return false;
        };
        if check_owner(pid, self.address).await.is_err() {
            server.invalidated = true;
            return false;
        }
        server.current(home) && !self.shutdown.is_cancelled()
    }

    fn lease(
        &self,
        server: &mut Server,
        turn: OwnedMutexGuard<()>,
        selection: Option<&CancellationToken>,
    ) -> Lease {
        if let Some(selection) = selection {
            server.selection = Some(selection.clone());
        } else {
            server.used = true;
            // A new send can race retirement of a previous, withdrawn hint.
            if server
                .selection
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                server.selection = None;
            }
        }
        let withdrawal = server.selection.clone();
        // A previous timer can never evict a newer lease. A list does not
        // extend lifetime. The timer owns neither the child nor the runtime.
        server.generation = Arc::new(());
        let generation = Arc::downgrade(&server.generation);
        let slot = Arc::downgrade(&self.slot);
        let idle = if server.used {
            self.idle
        } else {
            self.idle.min(Duration::from_secs(60))
        };
        let (released, release) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = release.await;
            if let Some(token) = withdrawal {
                tokio::select! {
                    _ = token.cancelled() => {}
                    _ = tokio::time::sleep(idle) => {}
                }
            } else {
                tokio::time::sleep(idle).await;
            }
            if generation.upgrade().is_none() {
                return;
            }
            if let Some(slot) = slot.upgrade() {
                let mut slot = slot.lock().await;
                if generation.upgrade().is_some()
                    && let Some(server) = slot.take()
                {
                    let _ = server.stop().await;
                }
            }
        });
        Lease {
            slot: self.slot.clone(),
            _turn: turn,
            _released: released,
            home: self.state_dir.clone(),
            address: self.address,
        }
    }

    async fn acquire_inner(
        &self,
        id: &str,
        context_window: u32,
        chat_base_url: &str,
        cancel: &CancellationToken,
        selection: Option<&CancellationToken>,
        verify: impl Future<Output = Result<Box<dyn Binding>, Error>>,
    ) -> Result<Lease, Error> {
        if chat_base_url != format!("http://{}/v1", self.address) {
            return Err(Error::Endpoint);
        }
        if id.is_empty()
            || id.len() > 512
            || id.starts_with('-')
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/:".contains(&b))
            || !(1..=i32::MAX as u32).contains(&context_window)
        {
            return Err(Error::Model);
        }
        let (turn, mut slot) = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Err(Error::Cancelled),
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            locks = async { (self.turns.clone().lock_owned().await, self.slot.lock().await) } => locks,
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|_| Error::Child)?;

        if let Some(server) = slot.as_mut() {
            if server.child.try_wait().map_err(|_| Error::Child)?.is_some() {
                *slot = None;
            } else if server.id == id
                // An abandoned HTTP future cannot prove that the slot is idle.
                && server.prefix != PrefixState::Pending
                // Withdrawal can race a new hint before the idle task runs.
                && !(matches!(server.prefix, PrefixState::Ready(_))
                    && server
                        .selection
                        .as_ref()
                        .is_some_and(CancellationToken::is_cancelled))
                && server.context_window == context_window
                && server.current(&self.state_dir)
            {
                package::executable(&self.host)?;
                if let Err(error) =
                    check_owner(server.child.id().ok_or(Error::Child)?, self.address).await
                {
                    server.invalidated = true;
                    return Err(error);
                }
                match self.ready(server, &client, cancel).await {
                    Ok(()) if server.current(&self.state_dir) => {
                        return Ok(self.lease(server, turn, selection));
                    }
                    Ok(()) => return Err(Error::Cache),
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

        // Only the slot owner can verify for a new launch. Waiters share
        // that child after readiness, never a previous process's proof.
        let binding = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Err(Error::Cancelled),
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            result = verify => result?,
        };
        let binary = package::executable(&self.host)?;
        if !binding.current(&self.state_dir, id) {
            return Err(Error::Cache);
        }
        // b12774 accepts distinct generation and prompt-evaluation budgets.
        let (threads, batch) = cpu::threads();
        let mut command = engine_command(&binary)?;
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
        // On Linux the model argument reopens the inherited, verified inode,
        // never a path that could have been renamed while spawning.
        #[cfg(target_os = "linux")]
        let model_path = Path::new("/proc/self/fd/0");
        #[cfg(not(target_os = "linux"))]
        let model_path = binding.path();
        let input = binding.handle().try_clone().map_err(|_| Error::Cache)?;
        if !binding.current(&self.state_dir, id) {
            return Err(Error::Cache);
        }
        let child = command
            .current_dir(binary.parent().ok_or(Error::Package)?)
            .stdin(Stdio::from(input))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .arg("--model")
            .arg(model_path)
            .args(["--alias", id, "--host", "127.0.0.1", "--port"])
            .arg(self.address.port().to_string())
            .args(["--jinja", "--no-webui", "--parallel", "1", "--ctx-size"])
            .arg(context_window.to_string())
            .args([
                "--threads",
                &threads.to_string(),
                "--threads-batch",
                &batch.to_string(),
            ])
            .spawn()
            .map_err(|_| Error::Child)?;
        let mut server = Server {
            child,
            lock,
            id: id.to_owned(),
            binding,
            invalidated: false,
            generation: Arc::new(()),
            selection: None,
            used: false,
            prefix: PrefixState::Cold,
            context_window,
        };
        if let Err(error) = self.ready(&mut server, &client, cancel).await {
            server.stop().await?;
            return Err(error);
        }
        if !server.current(&self.state_dir) {
            server.stop().await?;
            return Err(Error::Cache);
        }
        Ok(self.lease(slot.insert(server), turn, selection))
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
            check_owner(pid, address).await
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
        let _turn = self.turns.lock().await;
        let mut slot = self.slot.lock().await;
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
