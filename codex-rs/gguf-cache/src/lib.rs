//! Verified local GGUF files. Only [`download`] can initiate network traffic.

use std::fs;
use std::fs::TryLockError;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use codex_http_client::ClientRouteClass;
use codex_http_client::HttpClientFactory;
use codex_http_client::HttpResponse;
use codex_http_client::RouteAwareClientPool;
use codex_provider_catalog::BundledProviderModelEntry;
use codex_provider_catalog::bundled_provider_catalog_entry;
use http::StatusCode;
use http::header;
use sha2::Digest;
use sha2::Sha256;
use tempfile::TempPath;
use thiserror::Error;
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use url::Url;

mod binding;
pub use binding::VerifiedFile;
pub use binding::open_verified;

#[cfg(test)]
mod tests;

const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const GGUF_V3: &[u8; 8] = b"GGUF\x03\0\0\0";

#[derive(Debug, Error)]
pub enum Error {
    #[error("unknown local model")]
    UnknownModel,
    #[error("missing or invalid GGUF catalog metadata")]
    Metadata,
    #[error("unsafe cache entry")]
    UnsafePath,
    #[error("another download holds the model lock")]
    Busy,
    #[error("operation cancelled")]
    Cancelled,
    #[error("model request failed or timed out")]
    Transport,
    #[error("unexpected model download status {0}")]
    Status(StatusCode),
    #[error("unapproved model redirect")]
    Redirect,
    #[error("model length does not match catalog")]
    Size,
    #[error("expected a GGUF v3 model")]
    Format,
    #[error("model SHA-256 does not match catalog")]
    Digest,
    #[error("model cache I/O failed: {0}")]
    Io(#[from] io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub downloaded: u64,
    pub total: u64,
}

struct Model<'a> {
    repo: &'a str,
    filename: &'a str,
    revision: &'a str,
    size: u64,
    digest: [u8; 32],
}

fn lookup(id: &str) -> Result<Model<'static>, Error> {
    let entry = bundled_provider_catalog_entry("local")
        .and_then(|provider| provider.models.iter().find(|model| model.id == id))
        .ok_or(Error::UnknownModel)?;
    Model::from_entry(entry)
}

fn valid_component(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl<'a> Model<'a> {
    fn from_entry(entry: &'a BundledProviderModelEntry) -> Result<Self, Error> {
        let artifact = entry.gguf.as_ref().ok_or(Error::Metadata)?;
        let repo = entry.id.strip_suffix(":Q4_K_M").ok_or(Error::Metadata)?;
        let (owner, name) = repo.split_once('/').ok_or(Error::Metadata)?;
        if !valid_component(owner)
            || !valid_component(name)
            || !valid_component(&artifact.filename)
            || !artifact.filename.to_ascii_lowercase().ends_with("q4_k_m.gguf")
            || artifact.expected_bytes < 24 // magic, version and two u64 counts
            || artifact.revision.len() != 40
            || !artifact.revision.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::Metadata);
        }
        let mut digest = [0; 32];
        hex::decode_to_slice(&artifact.sha256, &mut digest).map_err(|_| Error::Metadata)?;
        Ok(Self {
            repo,
            filename: &artifact.filename,
            revision: &artifact.revision,
            size: artifact.expected_bytes,
            digest,
        })
    }

    fn url(&self) -> Result<Url, Error> {
        Url::parse(&format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.revision, self.filename
        ))
        .map_err(|_| Error::Metadata)
    }

    // The caller owns the trusted root. Reject links below it, including
    // directory links that would move staging outside the cache.
    fn path(&self, root: &Path, create: bool) -> Result<PathBuf, Error> {
        if create {
            fs::create_dir_all(root)?;
        }
        let mut dir = std::path::absolute(root)?;
        for component in ["huggingface"].into_iter().chain(self.repo.split('/')) {
            dir.push(component);
            if create {
                match fs::create_dir(&dir) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    result => result?,
                }
            }
            match dir.symlink_metadata() {
                Ok(meta) if !meta.is_dir() => return Err(Error::UnsafePath),
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(dir.join(self.filename))
    }

    async fn verify(&self, file: &mut File) -> Result<(), Error> {
        #[cfg(test)]
        tests::VERIFY_CALLS.set(tests::VERIFY_CALLS.get() + 1);
        if file.metadata().await?.len() != self.size {
            return Err(Error::Size);
        }
        let mut header = [0; 8];
        file.read_exact(&mut header).await?;
        if &header != GGUF_V3 {
            return Err(Error::Format);
        }
        let mut hash = Sha256::new();
        hash.update(header);
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let n = file.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            hash.update(&buffer[..n]);
        }
        if hash.finalize()[..] != self.digest {
            return Err(Error::Digest);
        }
        Ok(())
    }

    async fn cached(&self, path: &Path) -> Result<bool, Error> {
        if !regular_file_exists(path)? {
            return Ok(false);
        }
        self.verify(&mut File::open(path).await?).await?;
        Ok(true)
    }
}

fn regular_file_exists(path: &Path) -> Result<bool, Error> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(Error::UnsafePath),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Resolve the private model root beneath the effective application home.
/// Only an explicit acquisition may request creation. Recheck on every turn,
/// since a shared runtime can outlive changes to the directory.
pub fn model_home(home: &Path, create: bool) -> Result<PathBuf, Error> {
    if !home.is_absolute() {
        return Err(Error::UnsafePath);
    }
    let root = home.join("models");
    if create {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(error) = builder.create(&root)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(Error::UnsafePath);
        }
    }
    match root.symlink_metadata() {
        Ok(meta) if meta.is_dir() && !meta.is_symlink() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.mode() & 0o022 != 0
                    || meta.uid() != home.metadata().map_err(|_| Error::UnsafePath)?.uid()
                {
                    return Err(Error::UnsafePath);
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(Error::UnsafePath);
                }
            }
        }
        Err(error) if !create && error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(Error::UnsafePath),
    }
    Ok(root)
}

/// Read-only lookup under the model home. Absence is `Ok(None)`. An existing
/// file that fails verification returns an error and is left in place.
pub async fn cached(
    root: &Path,
    id: &str,
    cancel: &CancellationToken,
) -> Result<Option<PathBuf>, Error> {
    let model = lookup(id)?;
    let path = model.path(root, false)?;
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        result = model.cached(&path) => Ok(result?.then_some(path)),
    }
}

/// Call only after explicit download consent. A verified hit skips HTTP and
/// progress. Byte progress is synchronous and precedes final verification.
/// Only the returned path indicates success. Retry [`Error::Busy`] later.
pub async fn download(
    root: &Path,
    id: &str,
    factory: &HttpClientFactory,
    cancel: &CancellationToken,
    progress: impl FnMut(Progress),
) -> Result<PathBuf, Error> {
    let model = lookup(id)?;
    let client = RouteAwareClientPool::new_without_redirects_or_request_logging(
        factory.clone(),
        ClientRouteClass::Other,
    );
    acquire(root, &model, cancel, progress, |url| async {
        client
            .get(url)
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|_| Error::Transport)
    })
    .await
}

async fn acquire<F: Future<Output = Result<HttpResponse, Error>>>(
    root: &Path,
    model: &Model<'_>,
    cancel: &CancellationToken,
    progress: impl FnMut(Progress),
    mut get: impl FnMut(Url) -> F,
) -> Result<PathBuf, Error> {
    let operation = async {
        let path = model.path(root, true)?;
        // Keep the lock file in place so concurrent openers lock the same inode.
        let lock_path = path.with_extension("gguf.lock");
        regular_file_exists(&lock_path)?;
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::Busy),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }

        let partial = path.with_extension("gguf.partial");
        if regular_file_exists(&partial)? {
            fs::remove_file(&partial)?;
        }
        if model.cached(&path).await? {
            return Ok(path);
        }

        let response = request(model, &mut get).await?;
        let staged = stage(model, partial, response, progress).await?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        staged
            .persist_noclobber(&path)
            .map_err(|e| Error::Io(e.error))?;
        Ok(path)
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        result = operation => result,
    }
}

async fn stage(
    model: &Model<'_>,
    partial: PathBuf,
    mut response: HttpResponse,
    mut progress: impl FnMut(Progress),
) -> Result<TempPath, Error> {
    let handle = fs::File::create_new(&partial)?;
    let staged = TempPath::try_from_path(partial)?;
    let mut file = File::from_std(handle);
    let mut count = Progress {
        downloaded: 0,
        total: model.size,
    };
    progress(count);
    while let Some(chunk) = timeout(IDLE_TIMEOUT, response.chunk())
        .await
        .map_err(|_| Error::Transport)?
        .map_err(|_| Error::Transport)?
    {
        if chunk.len() as u64 > count.total - count.downloaded {
            return Err(Error::Size);
        }
        file.write_all(&chunk).await?;
        count.downloaded += chunk.len() as u64;
        progress(count);
    }
    if count.downloaded != count.total {
        return Err(Error::Size);
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    // Verify the actual staging path with the same checks used for a cache hit.
    if !model.cached(&staged).await? {
        return Err(Error::UnsafePath);
    }
    Ok(staged)
}

async fn request<F: Future<Output = Result<HttpResponse, Error>>>(
    model: &Model<'_>,
    get: &mut impl FnMut(Url) -> F,
) -> Result<HttpResponse, Error> {
    let mut url = model.url()?;
    for _ in 0..4 {
        let response = timeout(IDLE_TIMEOUT, get(url.clone()))
            .await
            .map_err(|_| Error::Transport)??;
        match response.status() {
            StatusCode::OK => {
                if let Some(length) = response.headers().get(header::CONTENT_LENGTH)
                    && length.to_str().ok().and_then(|v| v.parse().ok()) != Some(model.size)
                {
                    return Err(Error::Size);
                }
                return Ok(response);
            }
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT => {
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(Error::Redirect)?;
                url = url.join(location).map_err(|_| Error::Redirect)?;
                // Regional CDN hosts documented by Hugging Face:
                // https://huggingface.co/docs/hub/en/models-downloading#downloading-behind-a-proxy-or-firewall
                if url.scheme() != "https"
                    || url.port().is_some()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || !matches!(
                        url.host_str(),
                        Some(
                            "cas-bridge.xethub.hf.co"
                                | "cdn-lfs.hf.co"
                                | "cdn-lfs.huggingface.co"
                                | "us.gcp.cdn.hf.co"
                                | "us.aws.cdn.hf.co"
                                | "cdn-lfs-us-1.hf.co"
                                | "cdn-lfs-eu-1.hf.co"
                        )
                    )
                {
                    return Err(Error::Redirect);
                }
            }
            status => return Err(Error::Status(status)),
        }
    }
    Err(Error::Redirect)
}
