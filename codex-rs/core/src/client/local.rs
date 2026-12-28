//! Core's native Local route. Never construct the authenticated HTTP executor here.
use super::*;
use crate::config::Config;
use codex_chat_wire_compat::local::Error;
use codex_chat_wire_compat::local::LocalChat;
use codex_chat_wire_compat::local::LocalPrefix;
use codex_chat_wire_compat::local::LocalTurn;
use codex_chat_wire_compat::local::stock_instructions;
use std::path::PathBuf;
use tokio_util::sync::DropGuard;

fn eligible_prefix(
    config: &Config,
    provider: &ModelProviderInfo,
    model: &str,
    prefix: LocalPrefix,
) -> bool {
    // Workstation supplies its fixed base at thread start. At app open the
    // server may have no override yet. Never send a configured base as input.
    config
        .base_instructions
        .as_deref()
        .is_none_or(|base| base == stock_instructions(prefix))
        && config.harness.resolve(model, Some(provider))
            == codex_config::harness::HarnessMode::Minimal
}

fn failure(error: Error) -> CodexErr {
    match error {
        Error::Cancelled => CodexErr::TurnAborted,
        other => CodexErr::InvalidRequest(other.to_string()),
    }
}

/// The built-in ID is overridable. Only a configured gateway may use the
/// generic route under this ID. A stale or altered built-in must fail closed.
pub(crate) fn is_native(config: &Config, provider: &ModelProviderInfo) -> Result<bool> {
    if config.model_provider_id != "local" {
        if !Route::unbound(provider).is_network() {
            return Err(failure(Error::Provider));
        }
        return Ok(false);
    }
    let layers = &config.config_layer_stack;
    let requirements = layers.requirements_toml();
    if !requirements.allows_model_provider("local")
        || layers
            .required_model_provider()
            .is_some_and(|id| id != "local")
        || config.model_providers.get("local") != Some(provider)
        || config.model_provider != *provider
    {
        return Err(failure(Error::Provider));
    }
    // Effective layers already apply managed definitions over user entries.
    if let Some(definition) = layers
        .effective_config()
        .get("model_providers")
        .and_then(|map| map.get("local"))
    {
        let configured: ModelProviderInfo = definition
            .clone()
            .try_into()
            .map_err(|_| failure(Error::Provider))?;
        if configured != *provider || !Route::unbound(provider).is_network() {
            return Err(failure(Error::Provider));
        }
        return Ok(false);
    }
    if config.managed_network_requirements_enabled() {
        return Err(CodexErr::InvalidRequest(
            "Local cannot enforce the managed network policy".into(),
        ));
    }
    let entry = provider
        .bundled_compat_catalog()
        .filter(|entry| entry.id == "local")
        .ok_or_else(|| failure(Error::Provider))?;
    // Reject extra transport, discovery and auth settings before startup.
    let expected = ModelProviderInfo {
        name: entry.name.clone(),
        base_url: Some(entry.base_url.clone()),
        wire_api: WireApi::Chat,
        ..Default::default()
    };
    if *provider != expected {
        return Err(failure(Error::Provider));
    }
    Ok(true)
}

#[derive(Default)]
pub(crate) struct SharedRuntime(StdMutex<Option<Arc<Runtime>>>);

pub(crate) struct Runtime {
    chat: LocalChat,
    state: PathBuf,
    // A nested generation (e.g. compaction) must never wait on its own turn.
    active: Arc<tokio::sync::Mutex<()>>,
    preparing: StdMutex<Option<Arc<CancellationToken>>>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Local")
    }
}

impl SharedRuntime {
    pub(crate) async fn verified_live(&self, home: &std::path::Path, id: &str) -> bool {
        let runtime = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match runtime {
            Some(runtime) => runtime.chat.verified_live(home, id).await,
            None => false,
        }
    }

    pub(crate) fn get(&self, config: &Config) -> Result<Arc<Runtime>> {
        let state = config.codex_home.to_path_buf();
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(runtime) = slot.as_ref() {
            if runtime.state != state {
                return Err(failure(Error::Cache));
            }
            return Ok(Arc::clone(runtime));
        }
        let runtime = Arc::new(Runtime {
            chat: LocalChat::new(&state).map_err(failure)?,
            state,
            active: Default::default(),
            preparing: Default::default(),
        });
        *slot = Some(Arc::clone(&runtime));
        Ok(runtime)
    }

    pub(crate) async fn prepare(
        &self,
        config: &Config,
        model: &str,
        prefix: Option<LocalPrefix>,
        cancel: &CancellationToken,
    ) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        let Some(info) = config.model_providers.get("local") else {
            return false;
        };
        let Ok(runtime) = self.get(config) else {
            return false;
        };
        let cancel = Arc::new(cancel.child_token());
        if !runtime.begin_preparation(&cancel) {
            return false;
        }
        let ready = runtime
            .chat
            .prepare_with_prefix(
                "local",
                info,
                model,
                prefix.filter(|hint| eligible_prefix(config, info, model, *hint)),
                &cancel,
            )
            .await
            .is_ok();
        // After readiness, only selection withdrawal (or expiry) retires the
        // child. A foreground admission must not cancel a completed warmup.
        let mut pending = runtime.pending();
        if pending
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &cancel))
        {
            pending.take();
        }
        ready && !cancel.is_cancelled()
    }

    pub(crate) async fn shutdown(&self) {
        let runtime = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(runtime) = runtime {
            if let Some(pending) = runtime.pending().take() {
                pending.cancel();
            }
            if let Err(error) = runtime.chat.shutdown().await {
                warn!("Local shutdown failed: {error}");
            }
        }
    }
}

impl Runtime {
    // Serialize only admission. Background work must never own the active
    // generation guard or turn a concurrent real send into a busy error.
    fn pending(&self) -> std::sync::MutexGuard<'_, Option<Arc<CancellationToken>>> {
        self.preparing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn begin_preparation(&self, cancel: &Arc<CancellationToken>) -> bool {
        let mut pending = self.pending();
        if cancel.is_cancelled() || self.active.try_lock().is_err() {
            return false;
        }
        if let Some(previous) = pending.replace(cancel.clone()) {
            previous.cancel();
        }
        true
    }

    fn begin_turn(&self) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let mut pending = self.pending();
        let active = Arc::clone(&self.active)
            .try_lock_owned()
            .map_err(|_| CodexErr::InvalidRequest("Local engine is busy".into()))?;
        if let Some(previous) = pending.take() {
            previous.cancel();
        }
        Ok(active)
    }
}

#[derive(Debug, Clone)]
pub(super) enum Route {
    Network,
    Native(Arc<Runtime>),
    Unbound,
}

impl Route {
    // Auxiliary clients lack the effective provider ID and managed policy.
    // Do not let those calls use the built-in endpoint as an ordinary gateway.
    pub(super) fn unbound(provider: &ModelProviderInfo) -> Self {
        if provider
            .base_url
            .as_deref()
            .is_some_and(codex_chat_wire_compat::local::is_engine_endpoint)
        {
            Self::Unbound
        } else {
            Self::Network
        }
    }

    pub(super) fn is_network(&self) -> bool {
        matches!(self, Self::Network)
    }
}

impl ModelClient {
    pub(crate) fn with_local_runtime(mut self, runtime: Option<Arc<Runtime>>) -> Self {
        if let Some(runtime) = runtime {
            self.route = Route::Native(runtime);
        }
        self
    }

    pub(super) fn require_network_provider(&self) -> Result<()> {
        if !self.route.is_network() {
            return Err(CodexErr::InvalidRequest(
                "Local requires a verified Chat turn".into(),
            ));
        }
        Ok(())
    }
}

struct Request {
    body: ResponsesApiRequest,
    opened: oneshot::Sender<Result<codex_api::ResponseStream>>,
}

/// The adapter lends the stream for the duration of its lease. Keep both in
/// one task and hand core an owned, bounded event receiver for each sample.
pub(super) struct Turn {
    requests: mpsc::Sender<Request>,
    _cancel: DropGuard,
    _active: tokio::sync::OwnedMutexGuard<()>,
}

impl Turn {
    async fn start(runtime: Arc<Runtime>, info: ModelProviderInfo, model: String) -> Result<Self> {
        let cancel = CancellationToken::new();
        let (requests, mut rx) = mpsc::channel(1);
        let active = runtime.begin_turn()?;
        let handle = Self {
            requests,
            _cancel: cancel.clone().drop_guard(),
            _active: active,
        };
        let (started, ready) = oneshot::channel();
        tokio::spawn(async move {
            let mut started = Some(started);
            let result = runtime
                .chat
                .with_turn("local", &info, &model, &cancel, async |turn| {
                    if let Some(started) = started.take() {
                        started.send(Ok(())).map_err(|_| Error::Cancelled)?;
                    }
                    while let Some(request) = rx.recv().await {
                        forward(turn, request).await?;
                    }
                    Ok(())
                })
                .await;
            if let Some(started) = started {
                let _ = started.send(result.map_err(failure));
            }
        });
        ready.await.map_err(|_| CodexErr::TurnAborted)??;
        Ok(handle)
    }

    async fn stream(&self, body: ResponsesApiRequest) -> Result<codex_api::ResponseStream> {
        let (opened, response) = oneshot::channel();
        self.requests
            .send(Request { body, opened })
            .await
            .map_err(|_| CodexErr::TurnAborted)?;
        response.await.map_err(|_| CodexErr::TurnAborted)?
    }
}

async fn forward(
    turn: &mut LocalTurn,
    Request { body, mut opened }: Request,
) -> std::result::Result<(), Error> {
    let stream = tokio::select! {
        biased;
        _ = opened.closed() => return Err(Error::Cancelled),
        result = turn.stream_request(body) => match result {
            Ok(stream) => stream,
            Err(error) => {
                let _ = opened.send(Err(failure(error)));
                return Err(Error::Chat);
            }
        },
    };
    relay(stream, opened).await
}

pub(super) async fn relay(
    stream: impl futures::Stream<Item = std::result::Result<ResponseEvent, Error>>,
    opened: oneshot::Sender<Result<codex_api::ResponseStream>>,
) -> std::result::Result<(), Error> {
    let (tx, rx_event) = mpsc::channel(16);
    opened
        .send(Ok(codex_api::ResponseStream {
            rx_event,
            routing_affinity: None,
            upstream_request_id: None,
            interrupt: None,
        }))
        .map_err(|_| Error::Cancelled)?;
    let mut stream = std::pin::pin!(stream);
    loop {
        let event = tokio::select! {
            biased;
            _ = tx.closed() => return Err(Error::Cancelled),
            event = stream.next() => event.unwrap_or(Err(Error::Chat)),
        };
        let complete = matches!(event, Ok(ResponseEvent::Completed { .. }));
        let failed = event.is_err();
        tx.send(event.map_err(|error| ApiError::InvalidRequest {
            message: error.to_string(),
        }))
        .await
        .map_err(|_| Error::Cancelled)?;
        if failed {
            return Err(Error::Chat);
        }
        if complete {
            return Ok(());
        }
    }
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn open(
        self: &Arc<Self>,
        client: &ModelClient,
        turn: &mut Option<Turn>,
        prompt: &Prompt,
        model: &ModelInfo,
        telemetry: &SessionTelemetry,
        sampling: SamplingOptions,
        metadata: &CodexResponsesMetadata,
        trace: &InferenceTraceContext,
    ) -> Result<OpenedModelResponse> {
        client.validate_required_cyber_access_program(None)?;
        if prompt.cyber_access_program.is_some() || !metadata.request_country.is_omitted() {
            return Err(CodexErr::InvalidRequest(
                "Local cannot satisfy the requested routing policy".into(),
            ));
        }
        let mut model = model.clone();
        model.use_responses_lite = false;
        let mut request = client.build_responses_request(
            prompt,
            &model,
            sampling.reasoning_effort,
            sampling.reasoning_summary,
            sampling.service_tier,
            metadata,
            false,
        )?;
        client.prepare_response_items_for_request(&mut request.input);
        if let Some(recorder) = &client.executed_tool_calls {
            recorder.scope_request_metadata(|| &mut request.input);
        }
        let telemetry = session_telemetry_for_request(telemetry, &request);
        let thread_id = client.state.thread_id.to_string();
        let kind = codex_extension_api::ModelRequestKind::Generation;
        crate::model_request::check_budget(&client.request_contributors, &thread_id, kind).await?;
        client.check_generation_start(metadata)?;
        let interceptors = crate::model_request::prepare(
            &client.request_contributors,
            &thread_id,
            &model.slug,
            kind,
            &mut request.client_metadata,
        );
        if let Some(input) = tool_metadata::bounded_input(&request, &request.input) {
            if let Some(recorder) = &client.executed_tool_calls {
                recorder.invalidate_wire_inventory_loss(&request.input, &input);
            }
            request.input = input;
        }
        let trace = trace.start_attempt();
        // Taking the handle makes a cancelled open release the lease immediately.
        let current = match turn.take() {
            Some(current) => current,
            None => {
                Turn::start(
                    Arc::clone(self),
                    client.state.provider.info().clone(),
                    model.slug,
                )
                .await?
            }
        };
        let stream = current.stream(request).await?;
        *turn = Some(current);
        Ok(OpenedModelResponse {
            stream,
            wait_for_output: false,
            telemetry,
            trace,
            client: Arc::clone(&client.state),
            interceptors,
            continuation: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_matching_stock_desktop_hints_can_prefill() {
        use codex_config::harness::Harness;

        let mut config = crate::config::test_config().await;
        let info = config.model_providers.get("local").unwrap().clone();
        for model in [
            "unsloth/Qwen3-1.7B-GGUF:Q4_K_M",
            "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M",
        ] {
            for hint in [LocalPrefix::SimpleV1, LocalPrefix::AdvancedV1] {
                for base in [None, Some(stock_instructions(hint).to_owned())] {
                    config.base_instructions = base;
                    for mode in [Harness::Auto, Harness::Minimal] {
                        config.harness = mode;
                        assert!(eligible_prefix(&config, &info, model, hint));
                    }
                    for mode in [Harness::Codex, Harness::Terminus] {
                        config.harness = mode;
                        assert!(!eligible_prefix(&config, &info, model, hint));
                    }
                }
                config.harness = Harness::Auto;
                let other = match hint {
                    LocalPrefix::SimpleV1 => LocalPrefix::AdvancedV1,
                    LocalPrefix::AdvancedV1 => LocalPrefix::SimpleV1,
                };
                config.base_instructions = Some(stock_instructions(other).to_owned());
                assert!(!eligible_prefix(&config, &info, model, hint));
                config.base_instructions = Some("synthetic override".to_owned());
                assert!(!eligible_prefix(&config, &info, model, hint));
            }
        }
    }

    #[tokio::test]
    async fn real_turn_preempts_preparation_and_shutdown_cancels_it() -> anyhow::Result<()> {
        let config = crate::config::test_config().await;
        let shared = SharedRuntime::default();
        let runtime = shared.get(&config)?;
        let warming = Arc::new(CancellationToken::new());
        assert!(runtime.begin_preparation(&warming));
        let turn = runtime.begin_turn()?;
        assert!(warming.is_cancelled());
        assert!(!runtime.begin_preparation(&Arc::new(CancellationToken::new())));
        assert!(runtime.begin_turn().is_err());
        drop(turn);
        let next = Arc::new(CancellationToken::new());
        assert!(runtime.begin_preparation(&next));
        assert!(!runtime.begin_preparation(&warming));
        assert!(!next.is_cancelled());
        shared.shutdown().await;
        assert!(next.is_cancelled());
        Ok(())
    }

    #[tokio::test]
    async fn missing_or_cancelled_model_never_creates_cache_or_engine_lock() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let mut config = crate::config::test_config().await;
        config.codex_home =
            codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(home.path())?;
        let shared = SharedRuntime::default();
        let model = "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M";
        let cancel = CancellationToken::new();
        assert!(
            !shared
                .prepare(&config, model, Some(LocalPrefix::AdvancedV1), &cancel)
                .await
        );
        cancel.cancel();
        assert!(
            !shared
                .prepare(&config, model, Some(LocalPrefix::AdvancedV1), &cancel)
                .await
        );
        shared.shutdown().await;
        assert_eq!(std::fs::read_dir(home.path())?.count(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn nested_and_concurrent_generations_fail_before_cache_or_listener_access()
    -> anyhow::Result<()> {
        let config = crate::config::test_config().await;
        let shared = SharedRuntime::default();
        let runtime = shared.get(&config)?;
        let _lease = runtime.active.lock().await;
        let start = || {
            Turn::start(
                Arc::clone(&runtime),
                config.model_providers["local"].clone(),
                "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M".into(),
            )
        };
        let (nested, concurrent) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::join!(start(), start())
        })
        .await?;
        for result in [nested, concurrent] {
            let error = result
                .err()
                .expect("a second generation cannot take the active turn");
            assert!(error.to_string().contains("busy"));
            assert!(error.retry_delay(0).is_none());
        }
        shared.shutdown().await;
        Ok(())
    }
}
