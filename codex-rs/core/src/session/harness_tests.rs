use crate::harness::MINIMAL_INSTRUCTIONS;
use crate::session::tests::make_session_and_context;
use crate::session::turn::build_prompt;
use codex_config::harness::Harness;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::BaseInstructionsProvenance;
use codex_protocol::openai_models::ConfigShellToolType;
use codex_protocol::openai_models::ToolMode;
use codex_tools::ToolName;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn model_base() -> BaseInstructions {
    BaseInstructions {
        text: "Original model instructions".into(),
        provenance: Some(BaseInstructionsProvenance::Model {
            model: "gpt-5".into(),
        }),
    }
}

#[tokio::test]
async fn interpreter_harness_changes_real_prompts_and_registered_tools_on_switch() {
    for selection in [Harness::Auto, Harness::Minimal, Harness::Codex] {
        let (session, mut turn) = make_session_and_context().await;
        let config = Arc::make_mut(&mut turn.config);
        config.harness = selection;
        config
            .features
            .enable(codex_features::Feature::ViewImage)
            .unwrap();
        let session = Arc::new(session);
        let turn = Arc::new(turn);
        for (slug, auto_minimal) in [
            ("openai/gpt-5", false),
            ("vendor/coder", true),
            ("openrouter/openai/o3-mini", true),
            ("router/chatgpt-4o-latest", false),
        ] {
            // Switch the live step only. Reading the frozen turn model here is a bug.
            let mut settings = turn.initial_settings.as_ref().clone();
            let model = Arc::make_mut(&mut settings.model_info);
            model.slug = slug.into();
            model.apply_patch_tool_type = None;
            model.shell_type = ConfigShellToolType::UnifiedExec;
            model.tool_mode = Some(if selection == Harness::Minimal {
                ToolMode::CodeModeOnly
            } else {
                ToolMode::Direct
            });
            turn.next_step_settings.store(Arc::new(settings));
            let step = session
                .capture_step_context(Arc::clone(&turn), &CancellationToken::new())
                .await
                .unwrap();
            let prompt = build_prompt(Vec::new(), &step, model_base(), false);
            let names: Vec<_> = prompt.tools.iter().map(|tool| tool.name()).collect();
            if selection == Harness::Minimal || (selection == Harness::Auto && auto_minimal) {
                assert_eq!(prompt.base_instructions.text, MINIMAL_INSTRUCTIONS);
                assert_eq!(names, ["exec_command", "write_stdin", "apply_patch"]);
                let registered = step.tool_router.registered_tool_names_for_test();
                assert_eq!(registered.len(), names.len());
                for name in names {
                    assert!(
                        step.tool_router
                            .registered_tool(&ToolName::plain(name))
                            .is_some(),
                        "missing runtime for {name}"
                    );
                }
            } else {
                assert_eq!(prompt.base_instructions, model_base());
                assert!(!names.contains(&"apply_patch"));
                assert!(names.contains(&"view_image"));
            }
        }
    }
}

#[tokio::test]
async fn interpreter_harness_preserves_custom_instructions_and_host_tool_ceiling() {
    let (mut session, mut turn) = make_session_and_context().await;
    Arc::make_mut(&mut turn.config).harness = Harness::Minimal;
    Arc::make_mut(&mut session.tool_policy).allowed_tools = Some(Vec::new());
    let step = Arc::new(session)
        .capture_step_context(Arc::new(turn), &CancellationToken::new())
        .await
        .unwrap();
    let custom = BaseInstructions {
        text: "Custom instructions".into(),
        provenance: Some(BaseInstructionsProvenance::Custom),
    };
    let prompt = build_prompt(Vec::new(), &step, custom.clone(), false);
    assert_eq!(prompt.base_instructions, custom);
    assert!(prompt.tools.is_empty());
    assert!(step.tool_router.registered_tool_names_for_test().is_empty());
}

#[tokio::test]
async fn interpreter_harness_incremental_window_uses_minimal_instructions() {
    let (session, mut turn) = make_session_and_context().await;
    Arc::make_mut(&mut turn.config)
        .features
        .enable(codex_features::Feature::IncrementalTools)
        .unwrap();
    super::update_turn_settings_for_test(&mut turn, |settings| {
        let model = Arc::make_mut(&mut settings.model_info);
        model.slug = "vendor/coder".into();
        model.use_responses_lite = true;
        model.model_messages.as_mut().unwrap().instructions_template = Some("Long template".into());
    });
    session.state.lock().await.base_instructions_provenance = model_base().provenance;
    let items = super::build_initial_context(&session, &Arc::new(turn)).await;
    let text = super::developer_input_texts(&items).join("\n");
    assert!(text.contains(MINIMAL_INSTRUCTIONS));
    assert!(!text.contains("Long template"));
}

#[tokio::test]
async fn interpreter_harness_preserves_workstation_tools_in_mixed_and_dynamic_only_sessions() {
    use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
    use codex_protocol::dynamic_tools::DynamicToolNamespaceSpec;
    use codex_protocol::dynamic_tools::DynamicToolNamespaceTool;
    use codex_protocol::dynamic_tools::DynamicToolSpec;

    for selection in [Harness::Minimal, Harness::Terminus] {
        for dynamic_only in [false, true] {
            let (mut session, mut turn) = make_session_and_context().await;
            Arc::make_mut(&mut turn.config).harness = selection;
            Arc::make_mut(&mut session.tool_policy).dynamic_tools_only = dynamic_only;
            let step = super::StepContext::for_test(Arc::new(turn));
            let function = DynamicToolFunctionSpec {
                name: "workstation_test".into(),
                description: "Synthetic client tool".into(),
                input_schema: serde_json::json!({"type":"object","properties":{}}),
                output_schema: None,
                defer_loading: false,
            };
            let client = DynamicToolSpec::Function(function.clone());
            let namespace = DynamicToolSpec::Namespace(DynamicToolNamespaceSpec {
                name: "synthetic_client".into(),
                description: "Synthetic client tools".into(),
                tools: vec![DynamicToolNamespaceTool::Function(function)],
            });
            let router = crate::tools::spec_plan::build_tool_router(
                &session,
                &step.turn,
                &step.settings.model_info,
                &step.environments,
                &step.mcp,
                false,
                &step.extension_data,
                None,
                &[client, namespace],
            )
            .unwrap();
            for tool in [
                ToolName::plain("workstation_test"),
                ToolName::namespaced("synthetic_client", "workstation_test"),
            ] {
                assert!(router.exposes_tool(&tool));
                assert!(router.registered_tool(&tool).is_some());
            }
            let shell = ToolName::plain("exec_command");
            assert_eq!(
                router.exposes_tool(&shell),
                !dynamic_only && selection == Harness::Minimal
            );
            assert_eq!(
                router.terminus.is_some(),
                !dynamic_only && selection == Harness::Terminus
            );
            if dynamic_only {
                assert_eq!(router.registered_tool_names_for_test().len(), 2);
            }
        }
    }
}

#[tokio::test]
async fn interpreter_harness_terminus_preserves_custom_base_and_cannot_bypass_host_policy() {
    for allow_shell in [false, true] {
        let (mut session, mut turn) = make_session_and_context().await;
        Arc::make_mut(&mut turn.config).harness = Harness::Terminus;
        if !allow_shell {
            Arc::make_mut(&mut session.tool_policy).allowed_tools = Some(Vec::new());
        }
        let step = Arc::new(session)
            .capture_step_context(Arc::new(turn), &CancellationToken::new())
            .await
            .unwrap();
        let native = step.tool_router.terminus.as_ref().unwrap();
        assert_eq!(
            native.exposes_tool(&ToolName::plain("exec_command")),
            allow_shell
        );
        assert!(!native.exposes_tool(&ToolName::plain("write_stdin")));
        assert!(
            !step
                .tool_router
                .exposes_tool(&ToolName::plain("exec_command"))
        );
        let prompt = build_prompt(Vec::new(), &step, model_base(), false);
        assert_eq!(
            prompt.base_instructions.text,
            crate::harness::TERMINUS_INSTRUCTIONS
        );
        let custom = BaseInstructions {
            text: "Keep this instruction".into(),
            provenance: Some(BaseInstructionsProvenance::Custom),
        };
        assert_eq!(
            build_prompt(Vec::new(), &step, custom.clone(), false).base_instructions,
            custom
        );
    }
}

#[tokio::test]
async fn interpreter_harness_terminus_settles_actions_observes_output_and_resumes_without_replay()
-> anyhow::Result<()> {
    use codex_protocol::items::TurnItem;
    use codex_protocol::protocol::EventMsg;
    use core_test_support::responses::ev_assistant_message;
    use core_test_support::responses::ev_completed;
    use core_test_support::responses::ev_response_created;
    use core_test_support::responses::mount_response_handler;
    use core_test_support::responses::sse;
    use core_test_support::responses::start_mock_server;
    use core_test_support::test_codex::test_codex;
    use core_test_support::wait_for_event;
    use serde_json::json;
    use std::sync::Mutex;
    use wiremock::ResponseTemplate;

    let server = start_mock_server().await;
    let tickets = Mutex::new(Vec::<String>::new());
    let requests = mount_response_handler(&server, move |request| {
        let instructions = request.message_input_texts("developer").join("\n");
        let ticket = instructions
            .rsplit_once("Use ticket \"")
            .and_then(|(_, rest)| rest.split('"').next())
            .unwrap_or_default();
        let mut seen = tickets.lock().unwrap();
        let index = seen.len();
        let command =
            json!({"action":"run","ticket":ticket,"command":"printf 'synthetic-%s' observation"});
        let action = match index {
            0 => "{".to_string(),
            1 | 2 => command.to_string(),
            3 | 6 => json!({"action":"run","ticket":seen[2],"command":"printf replay"}).to_string(),
            4 | 7 => json!({"action":"complete","ticket":ticket,"summary":"Synthetic answer"})
                .to_string(),
            _ => json!({"action":"confirm","ticket":ticket}).to_string(),
        };
        seen.push(ticket.to_owned());
        let id = format!("response-{index}");
        let mut events = vec![
            ev_response_created(&id),
            ev_assistant_message(&format!("item-{index}"), &action),
        ];
        if index == 1 {
            // A complete-looking first item must never run ahead of a bad second item.
            events.push(ev_assistant_message("extra", "incomplete"));
        }
        events.push(ev_completed(&id));
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(sse(events))
    })
    .await;
    let builder = || test_codex().with_config(|config| config.harness = Harness::Terminus);
    let initial = builder().build(&server).await?;
    initial
        .start_text_turn("Exercise the synthetic observation.")
        .await?;
    let mut completed = Vec::new();
    let event = wait_for_event(&initial.codex, |ev| {
        if let EventMsg::ItemCompleted(item) = ev
            && let TurnItem::CommandExecution(end) = &item.item
        {
            completed.push(end.clone());
        }
        matches!(
            ev,
            EventMsg::TurnComplete(_) | EventMsg::Error(_) | EventMsg::ExecApprovalRequest(_)
        )
    })
    .await;
    let first = requests.requests();
    assert!(
        matches!(event, EventMsg::TurnComplete(ref turn) if turn.last_agent_message.as_deref() == Some("Synthetic answer")),
        "expected confirmed completion after {} requests (approval requested = {}, error = {})",
        first.len(),
        matches!(event, EventMsg::ExecApprovalRequest(_)),
        matches!(event, EventMsg::Error(_))
    );
    assert_eq!(first.len(), 6);
    for request in &first[..3] {
        assert!(request.inputs_of_type("function_call").is_empty());
    }
    assert!(first[1].body_contains_text("rejected without execution"));
    let calls = first[3].inputs_of_type("function_call");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["name"], "exec_command");
    let call_id = calls[0]["call_id"].as_str().unwrap();
    let observation = first[3].function_call_output_text(call_id).unwrap();
    assert!(!observation.contains("Process running with session ID"));
    assert!(first[5].body_contains_text("Review your proposed answer"));
    let resumed = builder().restart(&server, &initial).await?;
    resumed
        .submit_text_turn("Continue with a new ticket.")
        .await?;
    let all = requests.requests();
    assert_eq!(all.len(), 9);
    assert!(all[7].body_contains_text("rejected without execution"));
    assert_eq!(all[8].inputs_of_type("function_call").len(), 1);
    resumed.codex.shutdown_and_wait().await?;

    // A sandbox denial can happen while opening the session, before the
    // manager publishes a process. It must still reach the model exactly once.
    assert_eq!(first[3].inputs_of_type("function_call_output").len(), 1);
    if cfg!(target_os = "linux")
        && observation.contains(&codex_protocol::error::SandboxErr::BubblewrapSetup.to_string())
    {
        assert!(!observation.contains("synthetic-observation"));
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id, call_id);
        assert_eq!(completed[0].exit_code, Some(1));
    } else {
        assert_eq!(
            completed.len(),
            1,
            "expected native execution (sandbox = {}, denied = {}, bwrap = {}, exit = {})",
            observation.contains("sandbox"),
            observation.contains("denied"),
            observation.contains("bwrap"),
            observation.contains("Process exited")
        );
        let end = &completed[0];
        assert_eq!(end.id, call_id);
        assert_eq!(end.exit_code, Some(0));
        assert!(
            end.aggregated_output
                .as_deref()
                .unwrap()
                .contains("synthetic-observation")
        );
        assert!(observation.contains("Process exited with code 0"));
        assert!(observation.contains("synthetic-observation"));
    }
    Ok(())
}

#[tokio::test]
async fn interpreter_harness_terminus_managed_sandbox_requirement_blocks_external_environment() {
    use crate::environment_selection::TurnEnvironmentState;
    use codex_protocol::models::PermissionProfile;
    use codex_protocol::models::PermissionProfileSnapshot;
    use codex_protocol::permissions::NetworkSandboxPolicy;

    let (mut session, mut turn) = make_session_and_context().await;
    Arc::make_mut(&mut turn.config).harness = Harness::Terminus;
    Arc::make_mut(&mut session.tool_policy).require_managed_sandbox = true;
    let TurnEnvironmentState::Ready(environment) = &mut turn.initial_environments.environments[0]
    else {
        panic!("expected ready test environment");
    };
    environment.config_mut().permission_profile =
        PermissionProfileSnapshot::legacy(PermissionProfile::External {
            network: NetworkSandboxPolicy::Restricted,
        });
    let step = super::StepContext::for_test(Arc::new(turn));
    let router = crate::tools::spec_plan::build_tool_router(
        &session,
        &step.turn,
        &step.settings.model_info,
        &step.environments,
        &step.mcp,
        false,
        &step.extension_data,
        None,
        &[],
    )
    .unwrap();
    let native = router.terminus.unwrap();
    assert!(
        native
            .registered_tool(&ToolName::plain("exec_command"))
            .is_none()
    );
}

#[tokio::test]
async fn interpreter_harness_local_uses_minimal_even_with_an_openai_alias() {
    let (session, mut turn) = make_session_and_context().await;
    let config = Arc::make_mut(&mut turn.config);
    config.harness = Harness::Auto;
    config.model_provider_id = "local".into();
    config.model_provider =
        codex_model_provider_info::built_in_model_providers(None)["local"].clone();
    super::update_turn_settings_for_test(&mut turn, |settings| {
        Arc::make_mut(&mut settings.model_info).slug = "openai/gpt-synthetic".into();
    });
    let step = Arc::new(session)
        .capture_step_context(Arc::new(turn), &CancellationToken::new())
        .await
        .unwrap();
    let prompt = build_prompt(Vec::new(), &step, model_base(), false);
    assert_eq!(prompt.base_instructions.text, MINIMAL_INSTRUCTIONS);
    assert!(
        step.tool_router
            .exposes_tool(&ToolName::plain("apply_patch"))
    );
    assert!(step.tool_router.terminus.is_none());
}

#[tokio::test]
async fn interpreter_harness_deferred_client_discovery_obeys_model_and_host_policy() {
    use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
    use codex_protocol::dynamic_tools::DynamicToolNamespaceSpec;
    use codex_protocol::dynamic_tools::DynamicToolNamespaceTool;
    use codex_protocol::dynamic_tools::DynamicToolSpec;

    for mode in Harness::MODES {
        for (supports_search, allowed) in [(true, true), (false, true), (true, false)] {
            let (mut session, mut turn) = make_session_and_context().await;
            Arc::make_mut(&mut turn.config).harness = mode.definition().selection;
            super::update_turn_settings_for_test(&mut turn, |settings| {
                let model = Arc::make_mut(&mut settings.model_info);
                model.supports_search_tool = supports_search;
                model.tool_mode = Some(ToolMode::Direct);
            });
            let lookup = ToolName::namespaced("synthetic_client", "lookup");
            let mut allowed_tools = vec![lookup.clone()];
            if allowed {
                allowed_tools.push(ToolName::plain("tool_search"));
            }
            Arc::make_mut(&mut session.tool_policy).allowed_tools = Some(allowed_tools);
            let step = super::StepContext::for_test(Arc::new(turn));
            let function = DynamicToolFunctionSpec {
                name: "lookup".into(),
                description: "Synthetic lookup".into(),
                input_schema: serde_json::json!({"type":"object","properties":{}}),
                output_schema: None,
                defer_loading: true,
            };
            let namespace = DynamicToolSpec::Namespace(DynamicToolNamespaceSpec {
                name: "synthetic_client".into(),
                description: "Synthetic client tools".into(),
                tools: vec![DynamicToolNamespaceTool::Function(function.clone())],
            });
            let router = crate::tools::spec_plan::build_tool_router(
                &session,
                &step.turn,
                &step.settings.model_info,
                &step.environments,
                &step.mcp,
                false,
                &step.extension_data,
                None,
                &[namespace, DynamicToolSpec::Function(function)],
            )
            .unwrap();
            assert!(router.registered_tool(&lookup).is_some());
            assert!(router.registered_tool(&ToolName::plain("lookup")).is_none());
            assert_eq!(
                router.exposes_tool(&lookup),
                supports_search && allowed,
                "{mode:?}"
            );
            assert!(!router.exposes_tool(&ToolName::plain("exec_command")));
            if let Some(native) = router.terminus {
                assert!(native.registered_tool_names_for_test().is_empty());
            }
        }
    }
}

#[path = "sandbox_setup_tests.rs"]
mod sandbox_setup_tests;
