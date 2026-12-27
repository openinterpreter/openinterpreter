//! Built-in Local only. The owner supplies the effective provider after policy
//! checks and shares one runtime across sessions. Read-only admission can
//! consult that same live child before doing a full independent cache check.

#[path = "local_prefix.rs"]
mod prefix;

use crate::ChatCompletionsCompatClient;
use codex_api::AuthError;
use codex_api::AuthProvider;
use codex_api::ResponseEvent;
use codex_api::ResponsesApiRequest;
use codex_api::ResponsesOptions;
use codex_client::HttpClient;
use codex_client::ReqwestTransport;
use codex_llama_server_runtime as engine;
pub use codex_llama_server_runtime::LocalPrefix;
pub use codex_llama_server_runtime::is_engine_endpoint;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::WireApi;
use futures::Stream;
use futures::StreamExt;
use http::HeaderMap;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Immutable desktop instructions. Changing either requires a new prefix version.
pub const SIMPLE_V1: &str = include_str!("simple-v1.txt");
pub const ADVANCED_V1: &str = include_str!("advanced-v1.txt");
const _: () = assert!(SIMPLE_V1.len() == 4421);
const _: () = assert!(ADVANCED_V1.len() == 11895);

pub fn stock_instructions(prefix: LocalPrefix) -> &'static str {
    match prefix {
        LocalPrefix::SimpleV1 => SIMPLE_V1,
        LocalPrefix::AdvancedV1 => ADVANCED_V1,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("expected the built-in Local Chat provider")]
    Provider,
    #[error("invalid Local model or context window")]
    Model,
    #[error("Local model has not been downloaded")]
    Missing,
    #[error("Local model cache verification failed")]
    Cache,
    #[error(transparent)]
    Engine(engine::Error),
    #[error("Local turn cancelled")]
    Cancelled,
    #[error("Local Chat request failed")]
    Chat,
}

impl From<engine::Error> for Error {
    fn from(error: engine::Error) -> Self {
        match error {
            engine::Error::Cancelled => Self::Cancelled,
            engine::Error::Missing => Self::Missing,
            engine::Error::Cache => Self::Cache,
            other => Self::Engine(other),
        }
    }
}

pub struct LocalChat {
    runtime: engine::Runtime,
    shutdown: CancellationToken,
}

impl LocalChat {
    /// Use the effective application home for both the runtime and cache.
    /// Keep verified files stable for the lifetime of the runtime.
    pub fn new(state: &Path) -> Result<Self, Error> {
        if !state.is_absolute() {
            return Err(Error::Cache);
        }
        Ok(Self {
            runtime: engine::Runtime::new(state)?,
            shutdown: CancellationToken::new(),
        })
    }

    /// Call after the existing managed, gateway and host admission checks.
    /// This never starts a process, sends a request or extends the idle timer.
    pub async fn verified_live(&self, home: &Path, model: &str) -> bool {
        self.runtime.verified_live(home, model).await
    }

    /// Start the verified engine without sampling.
    pub async fn prepare(
        &self,
        provider_id: &str,
        info: &ModelProviderInfo,
        model: &str,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        self.prepare_with_prefix(provider_id, info, model, None, cancel)
            .await
    }

    /// Only an explicit matching desktop hint can select the built-in prefix.
    /// Neither the caller nor the RPC can supply text for the engine.
    pub async fn prepare_with_prefix(
        &self,
        provider_id: &str,
        info: &ModelProviderInfo,
        model: &str,
        hint: Option<LocalPrefix>,
        cancel: &CancellationToken,
    ) -> Result<(), Error> {
        let (id, context_window, url) = Self::selection(provider_id, info, model)?;
        if let Some(version) = hint
            && info
                .bundled_compat_catalog()
                .and_then(|catalog| catalog.models.iter().find(|entry| entry.id == id))
                .and_then(|entry| entry.gguf.as_ref())
                .is_some_and(|artifact| prefix::supports(id, &artifact.sha256))
        {
            self.runtime
                .prepare_prefix(
                    id,
                    context_window,
                    url,
                    version,
                    cancel,
                    prefix::send(url, id, version),
                )
                .await?;
        } else {
            self.runtime
                .prepare(id, context_window, url, cancel)
                .await?;
        }
        Ok(())
    }

    fn selection(
        provider_id: &str,
        info: &ModelProviderInfo,
        model: &str,
    ) -> Result<(&'static str, u32, &'static str), Error> {
        let catalog = info.bundled_compat_catalog().ok_or(Error::Provider)?;
        let expected = ModelProviderInfo {
            name: catalog.name.clone(),
            base_url: Some(catalog.base_url.clone()),
            wire_api: WireApi::Chat,
            ..Default::default()
        };
        // Metadata matching alone also accepts custom providers with credentials.
        if provider_id != "local" || catalog.id != provider_id || *info != expected {
            return Err(Error::Provider);
        }
        let entry = catalog
            .models
            .iter()
            .find(|m| m.id == model)
            .ok_or(Error::Model)?;
        let context_window = entry
            .context_window
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(Error::Model)?;
        Ok((&entry.id, context_window, &catalog.base_url))
    }

    /// The callback runs only after verified startup. Commit a pending selection
    /// there, leaving the previous selection intact on any preparation failure.
    /// Keep the entire tool loop in this scope, not just the first HTTP request.
    pub async fn with_turn<T>(
        &self,
        provider_id: &str,
        info: &ModelProviderInfo,
        model: &str,
        cancel: &CancellationToken,
        run: impl AsyncFnOnce(&mut LocalTurn) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let (id, context_window, url) = Self::selection(provider_id, info, model)?;
        let client = LocalTurn::client(info)?;
        let lease = self
            .runtime
            .acquire(id, context_window, url, cancel)
            .await?;
        let mut turn = LocalTurn {
            model: id,
            client,
            lease,
        };
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err(Error::Cancelled),
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = run(&mut turn) => result,
        }
    }

    pub async fn shutdown(&self) -> Result<(), Error> {
        self.shutdown.cancel();
        Ok(self.runtime.shutdown().await?)
    }
}

struct NoAuth;

impl AuthProvider for NoAuth {
    fn add_auth_headers(&self, _: &mut HeaderMap) -> Result<(), AuthError> {
        Ok(())
    }
}

pub struct LocalTurn {
    lease: engine::Lease,
    model: &'static str,
    client: ChatCompletionsCompatClient<ReqwestTransport>,
}

impl LocalTurn {
    fn client(
        info: &ModelProviderInfo,
    ) -> Result<ChatCompletionsCompatClient<ReqwestTransport>, Error> {
        let mut provider = info.to_api_provider(None).map_err(|_| Error::Provider)?;
        provider.headers.clear();
        provider.retry.max_attempts = 0;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Error::Chat)?;
        let transport =
            ReqwestTransport::from_http_client(HttpClient::new_without_request_logging(client));
        Ok(ChatCompletionsCompatClient::new(
            transport,
            provider,
            Arc::new(NoAuth),
        ))
    }

    /// Borrow the turn until the stream is dropped. No caller-supplied headers,
    /// session identifiers, auth recovery or alternative destination.
    pub async fn stream_request(
        &mut self,
        request: ResponsesApiRequest,
    ) -> Result<impl Stream<Item = Result<ResponseEvent, Error>> + '_, Error> {
        if request.model != self.model || !request.stream {
            return Err(Error::Model);
        }
        self.lease.check_listener().await?;
        let stream = self
            .client
            .stream_request(request, ResponsesOptions::default())
            .await
            .map_err(|_| Error::Chat)?;
        let model = self.model;
        Ok(futures::stream::try_unfold(
            stream,
            move |mut stream| async move {
                match stream.next().await {
                    Some(Ok(ResponseEvent::ServerModel(id))) if id != model => Err(Error::Model),
                    Some(Ok(event)) => Ok(Some((event, stream))),
                    Some(Err(_)) => Err(Error::Chat),
                    None => Ok(None),
                }
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_model_provider_info::built_in_model_providers;

    #[tokio::test]
    async fn reject_overrides_before_lookup_and_never_fetch_a_missing_file() {
        let state = tempfile::tempdir().unwrap();
        let local = LocalChat::new(state.path()).unwrap();
        let info = built_in_model_providers(None).remove("local").unwrap();
        let id = "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M";
        let cancel = CancellationToken::new();
        let check = async |key: &str, provider: &ModelProviderInfo, model: &str| {
            local
                .with_turn::<()>(key, provider, model, &cancel, async |_| {
                    panic!("unexpected dispatch")
                })
                .await
        };
        for url in [
            "https://example.invalid/v1",
            "http://localhost:17654/v1",
            "http://127.0.0.1:17655/v1",
            "http://127.0.0.1:17654/v1?other",
        ] {
            let mut bad = info.clone();
            bad.base_url = Some(url.into());
            assert!(matches!(
                check("local", &bad, id).await,
                Err(Error::Provider)
            ));
        }
        let mut bad = info.clone();
        bad.env_key = Some("SYNTHETIC_ONLY".to_owned());
        assert!(matches!(
            check("local", &bad, id).await,
            Err(Error::Provider)
        ));
        bad = info.clone();
        bad.wire_api = WireApi::Responses;
        assert!(matches!(
            check("local", &bad, id).await,
            Err(Error::Provider)
        ));
        assert!(matches!(
            check("alias", &info, id).await,
            Err(Error::Provider)
        ));
        assert!(matches!(
            check("local", &info, &id.to_lowercase()).await,
            Err(Error::Model)
        ));
        assert!(matches!(
            check("local", &info, id).await,
            Err(Error::Missing)
        ));
        #[cfg(unix)]
        {
            // Replacing the root after session startup must fail before lookup.
            let outside = tempfile::tempdir().unwrap();
            let root = state.path().join("models");
            std::os::unix::fs::symlink(outside.path(), &root).unwrap();
            assert!(matches!(check("local", &info, id).await, Err(Error::Cache)));
            std::fs::remove_file(root).unwrap();
        }
        cancel.cancel();
        assert!(matches!(
            check("local", &info, id).await,
            Err(Error::Cancelled)
        ));
        local.shutdown().await.unwrap();
        assert!(state.path().read_dir().unwrap().next().is_none());
    }
}
