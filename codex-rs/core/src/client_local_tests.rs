use super::*;
use crate::client::ModelClientSession;
use crate::client::local::SharedRuntime;
use crate::client::local::is_native;
use crate::client_common::ResponseStream;
use pretty_assertions::assert_eq;

const MODEL: &str = "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M";

async fn local_config() -> crate::config::Config {
    let mut config = crate::config::test_config().await;
    config.model_provider_id = "local".into();
    config.model_provider = config.model_providers["local"].clone();
    config.model = Some(MODEL.into());
    config
}

fn client_for(provider: ModelProviderInfo) -> ModelClient {
    test_model_client_with_provider(
        ThreadId::new(),
        SessionSource::Cli,
        thread_context_ids(),
        provider,
    )
}

async fn sample(
    session: &mut ModelClientSession,
    id: &str,
) -> codex_protocol::error::Result<ResponseStream> {
    let mut model = test_model_info();
    model.slug = id.into();
    let prompt = Arc::new(Prompt {
        input: vec![ResponseItem::Message {
            id: None,
            encrypted_content: None,
            status: None,
            role: "user".into(),
            content: vec![ContentItem::InputText {
                text: "synthetic ping".into(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        }],
        ..Default::default()
    });
    let metadata = test_responses_metadata_for_client(
        &session.client,
        Some("local-turn"),
        format!("{}:0", session.client.state.thread_id),
        None,
        TestCodexResponsesRequestKind::Turn,
    );
    session
        .stream(
            &prompt,
            &model,
            &test_session_telemetry(),
            None,
            codex_protocol::config_types::ReasoningSummary::None,
            None,
            &metadata,
            &InferenceTraceContext::disabled(),
        )
        .await
}

#[tokio::test]
async fn explicit_id_and_managed_policy_are_required() -> anyhow::Result<()> {
    let mut config = local_config().await;
    let info = config.model_provider.clone();
    assert!(is_native(&config, &info)?);
    let mut changed = config.clone();
    changed.model_provider.env_key = Some("SYNTHETIC_ONLY".into());
    changed
        .model_providers
        .insert("local".into(), changed.model_provider.clone());
    assert!(is_native(&changed, &changed.model_provider).is_err());
    config.model_provider_id = "other".into();
    assert!(is_native(&config, &info).is_err());
    config.model_provider_id = "local".into();
    config.config_layer_stack = codex_config::ConfigLayerStack::new(
        Vec::new(),
        Default::default(),
        codex_config::ConfigRequirementsToml {
            allowed_model_providers: Some(vec!["openai".into()]),
            ..Default::default()
        },
    )?;
    assert!(is_native(&config, &info).is_err());
    Ok(())
}

#[tokio::test]
async fn configured_gateway_keeps_chat_dispatch_under_local_id() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string("data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"))
        .expect(1).mount(&server).await;
    let mut config = local_config().await;
    let url = format!("{}/v1", server.uri());
    let gateway = create_oss_provider_with_base_url(&url, WireApi::Chat);
    config
        .model_providers
        .insert("local".into(), gateway.clone());
    config.model_provider = gateway.clone();
    assert!(is_native(&config, &gateway).is_err());
    config.config_layer_stack = config
        .config_layer_stack
        .with_session_config(toml::from_str(&format!(
            "[model_providers.local]\nname='{}'\nwire_api='chat'\nbase_url='{url}'",
            gateway.name
        ))?)?;
    assert!(!is_native(&config, &gateway)?);
    let mut changed = config.clone();
    changed.model_provider.base_url = Some("http://127.0.0.1:1/v1".into());
    changed
        .model_providers
        .insert("local".into(), changed.model_provider.clone());
    assert!(is_native(&changed, &changed.model_provider).is_err());
    let mut session = client_for(gateway).new_session();
    let mut stream = sample(&mut session, "custom").await?;
    while let Some(event) = stream.next().await {
        if matches!(event?, ResponseEvent::Completed { .. }) {
            return Ok(());
        }
    }
    anyhow::bail!("missing gateway completion")
}

#[tokio::test]
async fn native_errors_are_terminal_and_never_reach_http_setup() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    let state = tempfile::tempdir()?;
    let home = state.path().join("models");
    let shared = SharedRuntime::default();
    let mut config = local_config().await;
    config.codex_home =
        codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(state.path())?;
    let runtime = shared.get(&config)?;
    assert!(Arc::ptr_eq(&runtime, &shared.get(&config)?));
    assert!(shared.get(&local_config().await).is_err());
    let provider = config.model_provider;
    let mut unbound = client_for(provider.clone()).new_session();
    assert!(sample(&mut unbound, MODEL).await.is_err());
    let mut wrong = provider.clone();
    wrong.base_url = Some(format!("{}/v1", server.uri()));
    for (info, model, expected) in [
        (wrong, MODEL, "built-in Local"),
        (provider.clone(), "unlisted", "invalid Local model"),
        (provider, MODEL, "has not been downloaded"),
    ] {
        let client = client_for(info).with_local_runtime(Some(Arc::clone(&runtime)));
        client.prewarm_auth().await?;
        assert!(client.auth_owner().is_none());
        assert!(client.auth_manager().is_none());
        assert!(!client.responses_websocket_enabled());
        assert!(
            client
                .current_client_setup(crate::client::ClientRouting::Workspace)
                .await
                .is_err()
        );
        let mut session = client.new_session();
        let error = sample(&mut session, model).await.err().expect("must fail");
        assert!(
            matches!(error.details(), CodexErrorDetails::InvalidRequest(message) if message.contains(expected))
        );
        assert!(error.retry_delay(0).is_none());
        assert!(!session.try_switch_fallback_transport(&test_session_telemetry(), &error));
    }
    assert!(!home.exists());
    assert!(server.received_requests().await.unwrap().is_empty());
    shared.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn dropping_a_stalled_stream_cancels_the_relay() -> anyhow::Result<()> {
    use codex_chat_wire_compat::local::Error;
    let (opened, response) = tokio::sync::oneshot::channel();
    let stream =
        futures::stream::once(async { Ok(ResponseEvent::OutputTextDelta("first".into())) })
            .chain(futures::stream::pending());
    let task = tokio::spawn(crate::client::local::relay(stream, opened));
    let mut events = response.await??;
    assert!(
        matches!(events.next().await, Some(Ok(ResponseEvent::OutputTextDelta(delta))) if delta == "first")
    );
    drop(events);
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), task).await??;
    assert!(matches!(result, Err(Error::Cancelled)));
    Ok(())
}

#[tokio::test]
async fn truncated_sse_is_a_terminal_local_error() -> anyhow::Result<()> {
    let (opened, response) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(crate::client::local::relay(
        futures::stream::empty(),
        opened,
    ));
    let mut events = response.await??;
    assert!(
        matches!(events.next().await, Some(Err(ApiError::InvalidRequest {message})) if message == "Local Chat request failed")
    );
    assert!(events.next().await.is_none());
    assert!(task.await?.is_err());
    Ok(())
}

#[tokio::test]
async fn startup_never_substitutes_a_default_for_local() -> anyhow::Result<()> {
    let mut config = local_config().await;
    let manager = create_model_provider(config.model_provider.clone(), None)
        .models_manager(config.codex_home.to_path_buf(), None);
    for model in [None, Some("unlisted"), Some(" Qwen"), Some(MODEL)] {
        config.model = model.map(str::to_owned);
        let resolved = crate::session::session::Session::resolve_startup_model(
            manager.as_ref(),
            &config,
            &SessionSource::Cli,
            true,
        )
        .await;
        if model == Some(MODEL) {
            let (id, info) = resolved?;
            assert_eq!(id, MODEL);
            assert_eq!(info.slug, MODEL);
        } else {
            assert!(resolved.is_err());
        }
    }
    Ok(())
}

#[tokio::test]
async fn provider_and_wire_overrides_cannot_reopen_the_engine_as_a_gateway() -> anyhow::Result<()> {
    let mut config = local_config().await;
    for wire in [WireApi::Chat, WireApi::Responses, WireApi::Messages] {
        let mut info = config.model_provider.clone();
        info.wire_api = wire;
        info.name = "alias".into();
        info.base_url = Some("http://127.1:17654/v1/".into());
        info.env_key = Some("SYNTHETIC_ONLY".into());
        assert!(is_native(&config, &info).is_err());
        let client = client_for(info).with_local_runtime(None);
        assert!(client.require_network_provider().is_err());
        assert!(client.auth_manager().is_none());
        assert!(!client.responses_websocket_enabled());
    }
    config.config_layer_stack = config.config_layer_stack.with_session_config(toml::from_str(
        "[model_providers.local]\nname='Local'\nwire_api='chat'\nbase_url='http://127.0.0.1:17654/v1'",
    )?)?;
    assert!(is_native(&config, &config.model_provider).is_err());
    Ok(())
}

#[tokio::test]
async fn explicit_and_synthetic_catalog_entries_cannot_authorize_local() -> anyhow::Result<()> {
    let config = local_config().await;
    let mut entry = test_model_info();
    entry.slug = MODEL.into();
    entry.context_window = Some(32768);
    for models in [vec![entry], vec![]] {
        let manager = create_model_provider(config.model_provider.clone(), None).models_manager(
            config.codex_home.to_path_buf(),
            Some(codex_protocol::openai_models::ModelsResponse { models }),
        );
        let result = crate::session::session::Session::resolve_startup_model(
            manager.as_ref(),
            &config,
            &SessionSource::Cli,
            true,
        )
        .await;
        assert!(result.is_err());
    }
    Ok(())
}
