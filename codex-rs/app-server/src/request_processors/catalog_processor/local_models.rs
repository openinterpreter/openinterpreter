//! Native Local is a capability of the Workstation stdio host, not of a provider
//! with a matching name or loopback URL. No client paths or URLs cross this API.
use super::CatalogRequestProcessor;
use crate::error_code::internal_error;
use crate::error_code::invalid_params;
use crate::error_code::invalid_request;
use crate::error_code::method_not_found;
use crate::outgoing_message::ConnectionId;
use crate::outgoing_message::NotificationTarget;
use crate::transport::ConnectionOrigin;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ClientResponsePayload;
use codex_app_server_protocol::InterpreterLocalAcquireResponse;
use codex_app_server_protocol::InterpreterLocalCancelResponse;
use codex_app_server_protocol::InterpreterLocalListResponse;
use codex_app_server_protocol::InterpreterLocalModel;
use codex_app_server_protocol::InterpreterLocalPrefix;
use codex_app_server_protocol::InterpreterLocalPrepareResponse;
use codex_app_server_protocol::InterpreterLocalProgressNotification;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ServerNotification;
use codex_config::ConfigLayerStack;
use codex_gguf_cache::Progress;
use codex_llama_server_runtime::LocalPrefix;
use codex_llama_server_runtime::Runtime;
use codex_provider_catalog::BundledProviderModelEntry;
use codex_provider_catalog::bundled_provider_catalog_entry;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Reply = Result<Option<ClientResponsePayload>, JSONRPCErrorError>;

fn unavailable() -> JSONRPCErrorError {
    invalid_request("Native Local is unavailable under the current settings")
}

fn cancelled() -> JSONRPCErrorError {
    invalid_request("Local acquisition cancelled")
}

fn catalog() -> Result<&'static [BundledProviderModelEntry], JSONRPCErrorError> {
    bundled_provider_catalog_entry("local")
        .map(|entry| entry.models.as_slice())
        .ok_or_else(unavailable)
}

fn list_entries(
    model: Option<&str>,
) -> Result<&'static [BundledProviderModelEntry], JSONRPCErrorError> {
    let entries = catalog()?;
    match model {
        None => Ok(entries),
        Some(id) => entries
            .iter()
            .find(|entry| entry.id == id)
            .map(std::slice::from_ref)
            .ok_or_else(|| invalid_params("Unknown Local model")),
    }
}

fn attempt_id(raw: &str) -> Result<Uuid, JSONRPCErrorError> {
    Uuid::parse_str(raw)
        .ok()
        .filter(|id| {
            id.get_version_num() == 4
                && id.get_variant() == uuid::Variant::RFC4122
                && id.to_string() == raw
        })
        .ok_or_else(|| invalid_params("Expected a lower-case UUID v4 downloadId"))
}

// Per connection. A spent ID cannot address a later attempt. A dropped queued
// request retires its reservation even if its RPC gate closed before polling.
#[derive(Clone, Debug, Default)]
pub(crate) struct Downloads(Arc<Mutex<HashMap<Uuid, Option<CancellationToken>>>>);

pub(crate) struct Download {
    owner: Downloads,
    connection: ConnectionId,
    id: Uuid,
    token: CancellationToken,
    model: &'static BundledProviderModelEntry,
}

impl Downloads {
    pub(crate) fn admit(
        &self,
        request: &ClientRequest,
        connection: ConnectionId,
        origin: ConnectionOrigin,
        name: Option<&str>,
        disconnect: &CancellationToken,
    ) -> Result<Option<Download>, JSONRPCErrorError> {
        if !matches!(
            request,
            ClientRequest::InterpreterLocalList { .. }
                | ClientRequest::InterpreterLocalAcquire { .. }
                | ClientRequest::InterpreterLocalCancel { .. }
                | ClientRequest::InterpreterLocalPrepare { .. }
        ) {
            return Ok(None);
        }
        if origin != ConnectionOrigin::Stdio || name != Some("codex_ui") {
            return Err(method_not_found(
                "Local methods require the desktop stdio host",
            ));
        }
        let ClientRequest::InterpreterLocalAcquire { params, .. } = request else {
            return Ok(None);
        };
        let id = attempt_id(&params.download_id)?;
        let model = catalog()?
            .iter()
            .find(|model| model.id == params.model)
            .ok_or_else(|| invalid_params("Unknown Local model"))?;
        let token = disconnect.child_token();
        let mut attempts = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let std::collections::hash_map::Entry::Vacant(entry) = attempts.entry(id) else {
            return Err(invalid_params("Local downloadId already used"));
        };
        entry.insert(Some(token.clone()));
        Ok(Some(Download {
            owner: self.clone(),
            connection,
            id,
            token,
            model,
        }))
    }

    pub(crate) fn cancel(&self, raw: &str) -> Reply {
        let id = attempt_id(raw)?;
        let attempts = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cancelled = match attempts.get(&id) {
            Some(Some(token)) if !token.is_cancelled() => {
                token.cancel();
                true
            }
            _ => false,
        };
        Ok(Some(InterpreterLocalCancelResponse { cancelled }.into()))
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        let mut attempts = self
            .owner
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        attempts.insert(self.id, None);
    }
}

impl Download {
    fn finish(self, result: Reply) -> Reply {
        // Serialize retirement with cancel. Once cancellation has been accepted,
        // even a racing successful publication requires a fresh list.
        let token = self.token.clone();
        drop(self);
        if token.is_cancelled() {
            Err(cancelled())
        } else {
            result
        }
    }

    fn progress(
        &self,
        outgoing: &crate::outgoing_message::OutgoingMessageSender,
        last: &mut Option<(Instant, u64)>,
        count: Progress,
    ) {
        let Some(artifact) = &self.model.gguf else {
            return;
        };
        if !report_progress(last, count, artifact.expected_bytes) {
            return;
        }
        let attempts = self
            .owner
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(attempts.get(&self.id), Some(Some(token)) if !token.is_cancelled()) {
            outgoing.try_send_server_notification(
                NotificationTarget::Connection(self.connection),
                ServerNotification::InterpreterLocalProgress(
                    InterpreterLocalProgressNotification {
                        download_id: self.id.to_string(),
                        model: self.model.id.clone(),
                        downloaded_bytes: count.downloaded,
                        total_bytes: artifact.expected_bytes,
                    },
                ),
            );
        }
    }
}

// Per stdio connection. Share only work in flight, never a cached success:
// the package, verified file, policy and process can all change after release.
#[derive(Debug, Default)]
pub(crate) struct Preparations(Mutex<Option<Arc<Preparation>>>);

#[derive(Debug)]
pub(crate) struct Preparation {
    model: &'static str,
    prefix: Option<InterpreterLocalPrefix>,
    cancel: CancellationToken,
    ready: tokio::sync::OnceCell<bool>,
}

impl Preparations {
    pub(crate) fn admit(
        &self,
        request: &ClientRequest,
        disconnect: &CancellationToken,
    ) -> Option<Arc<Preparation>> {
        let (model, prefix) = match request {
            ClientRequest::InterpreterLocalPrepare { params, .. } => {
                (params.model.as_deref(), params.prefix)
            }
            ClientRequest::TurnStart { .. }
            | ClientRequest::TurnSteer { .. }
            | ClientRequest::ThreadSettingsUpdate { .. }
            | ClientRequest::TurnSettingsUpdate { .. }
            | ClientRequest::ConfigValueWrite { .. }
            | ClientRequest::ConfigBatchWrite { .. }
            | ClientRequest::ModelProviderConfigWrite { .. }
            | ClientRequest::AccountSessionsSwitch { .. }
            | ClientRequest::LogoutAccount { .. } => (None, None),
            _ => return None,
        };
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Sends preempt unfinished startup, but consume a ready selection.
        // Retain its cancellation lineage for a subsequent explicit withdrawal.
        if matches!(
            request,
            ClientRequest::TurnStart { .. } | ClientRequest::TurnSteer { .. }
        ) && slot
            .as_ref()
            .is_some_and(|job| job.ready.get() == Some(&true))
        {
            return None;
        }
        let cancel = match slot.take() {
            Some(old)
                if Some(old.model) == model
                    && old.prefix == prefix
                    && !old.cancel.is_cancelled() =>
            {
                if !old.ready.initialized() {
                    *slot = Some(Arc::clone(&old));
                    return Some(old);
                }
                old.cancel.clone()
            }
            old => {
                if let Some(old) = old {
                    old.cancel.cancel();
                }
                disconnect.child_token()
            }
        };
        let id = model?;
        let entry = catalog().ok()?.iter().find(|entry| entry.id == id)?;
        let next = Arc::new(Preparation {
            model: &entry.id,
            prefix,
            cancel,
            ready: Default::default(),
        });
        *slot = Some(Arc::clone(&next));
        Some(next)
    }
}

impl Preparation {
    async fn run(&self, start: impl Future<Output = bool>) -> bool {
        if self.cancel.is_cancelled() {
            return false;
        }
        // Let the normal lease finish its cancellation and reap any starting
        // child. Dropping the startup future here would bypass that cleanup.
        let ready = self.ready.get_or_init(|| start).await;
        if !ready {
            self.cancel.cancel();
        }
        *ready && !self.cancel.is_cancelled()
    }
}

fn check_local(layers: &ConfigLayerStack) -> Result<(), JSONRPCErrorError> {
    let settings = layers.effective_config();
    // The native process cannot enforce managed network constraints. Do
    // not offer a download when core would reject the resulting turn.
    if layers.requirements().network.is_some()
        || layers
            .required_model_provider()
            .is_some_and(|id| id != "local")
        || !layers.requirements_toml().allows_model_provider("local")
        || settings.get("model_providers").is_some_and(|value| {
            value
                .as_table()
                .is_none_or(|table| table.contains_key("local"))
        })
    {
        return Err(unavailable());
    }
    Ok(())
}

fn model_home(home: &Path, create: bool) -> Result<PathBuf, JSONRPCErrorError> {
    codex_gguf_cache::model_home(home, create).map_err(|_| unavailable())
}

impl CatalogRequestProcessor {
    async fn local_settings(&self) -> Result<(), JSONRPCErrorError> {
        let layers = self
            .config_manager
            .offline_device_layers()
            .await
            .map_err(|_| unavailable())?;
        check_local(&layers)
    }

    async fn local_cached(
        &self,
        id: &str,
        cancel: &CancellationToken,
    ) -> Result<bool, codex_gguf_cache::Error> {
        let home = self.config_manager.codex_home();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(codex_gguf_cache::Error::Cancelled),
            live = self.thread_manager.local_model_live(home, id) => {
                if live {
                    Ok(true)
                } else {
                    codex_gguf_cache::open_verified(home, id, cancel).await.map(|file| file.is_some())
                }
            }
        }
    }

    pub(crate) async fn local_list(
        &self,
        model: Option<&str>,
        disconnect: &CancellationToken,
    ) -> Reply {
        self.local_settings().await?;
        let entries = list_entries(model)?;
        model_home(self.config_manager.codex_home(), false)?;
        let mut models = Vec::new();
        for entry in entries {
            let size_bytes = entry.gguf.as_ref().ok_or_else(unavailable)?.expected_bytes;
            let downloaded = match self.local_cached(&entry.id, disconnect).await {
                Ok(verified) => verified,
                Err(codex_gguf_cache::Error::Cancelled) => return Err(cancelled()),
                Err(_) => false,
            };
            models.push(InterpreterLocalModel {
                id: entry.id.clone(),
                display_name: entry.display_name.clone(),
                size_bytes,
                downloaded,
            });
        }
        // A full digest pass can outlive a managed settings change.
        self.local_settings().await?;
        Ok(Some(
            InterpreterLocalListResponse {
                engine_available: Runtime::package_available(),
                models,
            }
            .into(),
        ))
    }

    pub(crate) async fn local_prepare(&self, job: Option<Arc<Preparation>>) -> Reply {
        let ready = match job {
            None => false,
            Some(job) => {
                job.run(async {
                    self.config.codex_home.as_path() == self.config_manager.codex_home()
                        && check_local(&self.config.config_layer_stack).is_ok()
                        && self.local_settings().await.is_ok()
                        && Runtime::package_available()
                        && self
                            .thread_manager
                            .prepare_local_engine_with_prefix(
                                &self.config,
                                job.model,
                                job.prefix.map(|prefix| match prefix {
                                    InterpreterLocalPrefix::SimpleV1 => LocalPrefix::SimpleV1,
                                    InterpreterLocalPrefix::AdvancedV1 => LocalPrefix::AdvancedV1,
                                }),
                                &job.cancel,
                            )
                            .await
                        && self.local_settings().await.is_ok()
                })
                .await
            }
        };
        Ok(Some(InterpreterLocalPrepareResponse { ready }.into()))
    }

    pub(crate) async fn local_acquire(&self, download: Download) -> Reply {
        let result = tokio::select! {
            biased;
            _ = download.token.cancelled() => Err(cancelled()),
            result = self.acquire_verified(&download) => result,
        };
        download.finish(result)
    }

    async fn acquire_verified(&self, download: &Download) -> Reply {
        self.local_settings().await?;
        let entry = download.model;
        let token = &download.token;
        let size_bytes = entry.gguf.as_ref().ok_or_else(unavailable)?.expected_bytes;
        if !Runtime::package_available() {
            return Err(invalid_request("Local engine is unavailable"));
        }
        let home = self.config_manager.codex_home();
        model_home(home, false)?;
        let failure = |_| internal_error("Local model acquisition or verification failed");
        if !self.local_cached(&entry.id, token).await.map_err(failure)? {
            let config = self
                .config_manager
                .load_non_project_config_with_provider(Some("local"))
                .await
                .map_err(|_| unavailable())?;
            check_local(&config.config_layer_stack)?;
            if config.model_provider_id != "local"
                || !config
                    .model_provider
                    .bundled_compat_catalog()
                    .is_some_and(|catalog| catalog.id == "local")
            {
                return Err(unavailable());
            }
            let root = model_home(home, true)?;
            let mut last = None;
            codex_gguf_cache::download(
                &root,
                &entry.id,
                &config.http_client_factory(),
                token,
                |count| {
                    download.progress(&self.outgoing, &mut last, count);
                },
            )
            .await
            .map_err(failure)?;
        }
        self.local_settings().await?;
        Ok(Some(
            InterpreterLocalAcquireResponse {
                model: entry.id.clone(),
                size_bytes,
            }
            .into(),
        ))
    }
}

fn report_progress(last: &mut Option<(Instant, u64)>, count: Progress, size: u64) -> bool {
    if count.total != size || count.downloaded > size {
        return false;
    }
    let now = Instant::now();
    if let Some((previous, bytes)) = last
        && (count.downloaded <= *bytes
            || (count.downloaded < size
                && now.duration_since(*previous) < Duration::from_millis(250)))
    {
        return false;
    }
    *last = Some((now, count.downloaded));
    true
}

#[cfg(test)]
#[path = "local_models_tests.rs"]
mod tests;
