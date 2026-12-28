//! Exercise real dispatch with a loopback response fixture. The default suite
//! never starts a command. The Linux probes require a known denial-only host.
use super::*;
use codex_app_server_protocol::ThreadItemPayload;
use codex_config::harness::HarnessMode;
use codex_config::test_support::CloudConfigBundleFixture;
use codex_protocol::dynamic_tools::DynamicToolCallOutputContentItem;
use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
use codex_protocol::dynamic_tools::DynamicToolResponse;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::error::SandboxErr;
use codex_protocol::items::TurnItem;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_sandboxing::SandboxManager;
use codex_sandboxing::SandboxType;
use codex_sandboxing::SandboxablePreference;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_response_handler;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use wiremock::ResponseTemplate;

#[test_case::test_case(HarnessMode::Codex)]
#[test_case::test_case(HarnessMode::Minimal)]
#[test_case::test_case(HarnessMode::Terminus)]
#[tokio::test]
async fn sandbox_setup_client_control(mode: HarnessMode) -> anyhow::Result<()> {
    exercise(mode, false).await
}

#[cfg(target_os = "linux")]
#[test_case::test_case(HarnessMode::Codex)]
#[test_case::test_case(HarnessMode::Minimal)]
#[test_case::test_case(HarnessMode::Terminus)]
#[tokio::test]
#[ignore = "requires a Linux host known to deny Bubblewrap namespace setup"]
async fn devbox_setup_denial(mode: HarnessMode) -> anyhow::Result<()> {
    exercise(mode, true).await
}

async fn exercise(mode: HarnessMode, probe: bool) -> anyhow::Result<()> {
    // Both stdout and the marker would provide evidence of payload execution.
    const PROBE: &str =
        "printf synthetic-payload-ran; printf synthetic-payload-ran > ./sandbox-probe-marker";
    let (selection, model) = match mode {
        HarnessMode::Codex => (Harness::Auto, "gpt-5.5"),
        HarnessMode::Minimal => (Harness::Auto, "vendor/coder"),
        HarnessMode::Terminus => (Harness::Terminus, "vendor/coder"),
    };
    let terminus = mode == HarnessMode::Terminus;
    let before_resume = if terminus { 3 } else { 2 };
    let server = start_mock_server().await;
    let index = AtomicUsize::new(0);
    let requests = mount_response_handler(&server, move |request| {
        let i = index.fetch_add(1, Ordering::SeqCst);
        let instructions = request.message_input_texts("developer").join("\n");
        let ticket = instructions
            .rsplit_once("Use ticket \"")
            .and_then(|(_, text)| text.split('"').next())
            .unwrap_or_default();
        let id = format!("response-{i}");
        let message = |action: &str| ev_assistant_message(&format!("item-{i}"), action);
        let item = match i {
            0 if !probe => ev_function_call("client", "synthetic_lookup", "{}"),
            0 if terminus => {
                message(&json!({"action":"run","ticket":ticket,"command":PROBE}).to_string())
            }
            0 => ev_function_call("probe", "exec_command", &json!({"cmd":PROBE}).to_string()),
            _ if !probe && i == before_resume => {
                ev_function_call("pending", "synthetic_lookup", "{}")
            }
            _ if !terminus => message("Synthetic answer"),
            _ if i == 1 || i == before_resume + usize::from(!probe) => message(
                &json!({"action":"complete","ticket":ticket,"summary":"Synthetic answer"})
                    .to_string(),
            ),
            _ => message(&json!({"action":"confirm","ticket":ticket}).to_string()),
        };
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(sse(vec![ev_response_created(&id), item, ev_completed(&id)]))
    })
    .await;

    let builder = || {
        test_codex()
            .with_cloud_config_bundle(
                CloudConfigBundleFixture::loader_with_enterprise_requirement(
                    r#"allowed_sandbox_modes = ["read-only", "workspace-write"]"#,
                ),
            )
            .with_config(move |config| {
                config.harness = selection;
                config.allow_persistent_dynamic_tool_updates = !probe;
            })
            .with_model_info_override(model, |info| {
                info.tool_mode = Some(ToolMode::Direct);
                info.shell_type = ConfigShellToolType::UnifiedExec;
            })
    };
    let initial = builder().build(&server).await?;
    let config = &initial.config;
    assert_eq!(
        config.harness.resolve(model, Some(&config.model_provider)),
        mode
    );
    let profile = config.permissions.permission_profile();
    assert!(matches!(profile, PermissionProfile::Managed { .. }));
    assert!(SandboxManager::new().should_sandbox(profile, SandboxablePreference::Auto, false));
    if probe {
        assert!(config.cwd.as_path() == initial.cwd.path());
        assert!(initial.cwd.path().starts_with(std::env::temp_dir()));
        assert!(config.codex_linux_sandbox_exe.is_some());
        assert!(!config.features.use_legacy_landlock());
    } else {
        initial
            .codex
            .replace_dynamic_tools(vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "synthetic_lookup".into(),
                description: "Look up a fixed test value".into(),
                input_schema: json!({"type":"object","properties":{}}),
                output_schema: None,
                defer_loading: false,
            })])
            .await?;
    }

    let marker = initial.cwd.path().join("sandbox-probe-marker");
    assert!(!marker.try_exists()?);
    initial
        .start_text_turn("Check the synthetic fixture.")
        .await?;
    let stop = |ev: &EventMsg| {
        matches!(
            ev,
            EventMsg::TurnComplete(_)
                | EventMsg::TurnAborted(_)
                | EventMsg::ExecApprovalRequest(_)
                | EventMsg::DynamicToolCallRequest(_)
                | EventMsg::Error(_)
        )
    };
    if !probe {
        let call = wait_for_event(&initial.codex, stop).await;
        assert!(matches!(call, EventMsg::DynamicToolCallRequest(c) if c.call_id == "client"));
        initial
            .codex
            .submit(Op::DynamicToolResponse {
                id: "client".into(),
                response: DynamicToolResponse {
                    content_items: vec![DynamicToolCallOutputContentItem::InputText {
                        text: "synthetic result".into(),
                    }],
                    success: true,
                },
            })
            .await?;
    }
    let mut starts = Vec::new();
    let mut commands = Vec::new();
    let mut warnings = 0;
    let done = wait_for_event(&initial.codex, |ev| {
        if matches!(ev, EventMsg::Warning(w) if w.message == SandboxErr::BubblewrapSetup.to_string()) {
            warnings += 1;
        }
        if let EventMsg::ItemStarted(start) = ev
            && let TurnItem::CommandExecution(item) = &start.item
        {
            starts.push(item.id.clone());
        }
        if let EventMsg::ItemCompleted(end) = ev
            && let TurnItem::CommandExecution(item) = &end.item
        {
            commands.push(item.clone());
        }
        if let EventMsg::ExecCommandOutputDelta(delta) = ev {
            let preview = String::from_utf8_lossy(&delta.chunk);
            assert!(!preview.contains("synthetic-payload-ran"));
            assert!(!preview.contains(initial.cwd.path().to_str().unwrap()));
        }
        stop(ev)
    })
    .await;
    assert!(!marker.try_exists()?);
    assert!(
        matches!(&done, EventMsg::TurnComplete(t) if t.last_agent_message.as_deref() == Some("Synthetic answer")),
        "unexpected stop (approval = {}, error = {})",
        matches!(done, EventMsg::ExecApprovalRequest(_)),
        matches!(done, EventMsg::Error(_))
    );
    let first = requests.requests();
    assert_eq!(first.len(), before_resume);
    assert_eq!(
        first[0].body_contains_text(MINIMAL_INSTRUCTIONS),
        mode == HarnessMode::Minimal
    );
    assert_eq!(first[1].inputs_of_type("function_call_output").len(), 1);
    if terminus {
        assert!(first[2].body_contains_text("Review your proposed answer"));
    }
    if probe {
        let calls = first[1].inputs_of_type("function_call");
        assert_eq!(calls.len(), 1);
        let id = calls[0]["call_id"].as_str().unwrap();
        let observation = first[1].function_call_output_text(id).unwrap();
        let safe = SandboxErr::BubblewrapSetup.to_string();
        assert!(
            observation.contains(&safe),
            "setup guidance missing (launcher = {}, namespace = {}, loopback = {}, denied = {})",
            observation.contains("bwrap"),
            observation.contains("namespace"),
            observation.contains("RTM_NEW"),
            observation.contains("denied")
        );
        assert!(!observation.contains("synthetic-payload-ran"));
        assert!(!observation.contains("Process running"));
        assert!(!observation.contains("bwrap:"));
        assert!(!observation.contains(initial.cwd.path().to_str().unwrap()));
        assert_eq!(starts, [id]);
        assert_eq!(commands.len(), 1);
        let command = commands.pop().unwrap();
        assert_eq!(command.id, id);
        assert_eq!(command.sandbox_type, Some(SandboxType::LinuxSeccomp));
        let wire =
            serde_json::to_value(ThreadItemPayload::from(TurnItem::CommandExecution(command)))?;
        assert_eq!(wire["type"], "commandExecution");
        assert_eq!(wire["status"], "failed");
        assert_eq!(wire["exitCode"], 1);
        assert!(wire["processId"].is_null());
        assert!(wire["aggregatedOutput"] == safe);
    } else {
        assert!(starts.is_empty() && commands.is_empty());
        assert!(first[1].body_contains_text("synthetic result"));
        // Interrupt only a pending client call. No subprocess is involved.
        initial.start_text_turn("Hold the client lookup.").await?;
        let pending = wait_for_event(&initial.codex, stop).await;
        assert!(matches!(pending, EventMsg::DynamicToolCallRequest(c) if c.call_id == "pending"));
        initial.codex.submit(Op::Interrupt).await?;
        assert!(matches!(
            wait_for_event(&initial.codex, stop).await,
            EventMsg::TurnAborted(_)
        ));
    }

    assert_eq!(warnings, usize::from(probe));
    let resumed = builder().restart(&server, &initial).await?;
    assert!(matches!(
        resumed.config.permissions.permission_profile(),
        PermissionProfile::Managed { .. }
    ));
    resumed
        .start_text_turn("Answer without repeating any action.")
        .await?;
    let done = wait_for_event(&resumed.codex, |ev| {
        assert!(!matches!(ev, EventMsg::ItemStarted(start) if matches!(start.item, TurnItem::CommandExecution(_))));
        assert!(!matches!(ev, EventMsg::ItemCompleted(end) if matches!(end.item, TurnItem::CommandExecution(_))));
        assert!(!matches!(ev, EventMsg::ExecCommandOutputDelta(_)));
        stop(ev)
    }).await;
    assert!(
        matches!(done, EventMsg::TurnComplete(t) if t.last_agent_message.as_deref() == Some("Synthetic answer"))
    );
    resumed.codex.shutdown_and_wait().await?;
    assert_eq!(
        requests.requests().len(),
        before_resume + usize::from(!probe) + 1 + usize::from(terminus)
    );
    assert!(!marker.try_exists()?);
    assert!(
        !resumed
            .cwd
            .path()
            .join("sandbox-probe-marker")
            .try_exists()?
    );
    Ok(())
}
