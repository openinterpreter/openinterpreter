use super::*;
use crate::session::tests::make_session_and_context;
use codex_config::harness::Harness;
use serde_json::json;

async fn fixture() -> (Arc<Session>, Arc<StepContext>) {
    let (session, mut turn) = make_session_and_context().await;
    Arc::make_mut(&mut turn.config).harness = Harness::Terminus;
    let session = Arc::new(session);
    let step = session
        .capture_step_context(Arc::new(turn), &CancellationToken::new())
        .await
        .unwrap();
    (session, step)
}

fn issue(state: &mut State, step: &StepContext) -> String {
    let mut prompt = Prompt::default();
    state.prepare(step, &mut prompt).unwrap().unwrap();
    assert!(!prompt.parallel_tool_calls);
    state.ticket.clone().unwrap()
}

fn reply(text: String) -> Response {
    let mut response = Response::default();
    response.started(&message("assistant", String::new()));
    response.received(message("assistant", text), None);
    response.settle(false, None);
    response
}

#[tokio::test]
async fn interpreter_harness_terminus_rejects_invalid_whole_actions_and_bounds_recovery() {
    let (_session, step) = fixture().await;
    for bad in [
        r#"{"action":"run","ticket":"T","command":"printf ok"} trailing"#,
        r#"{"action":"run","ticket":"T","command":"printf ok","command":"true"}"#,
        r#"{"action":"run","ticket":"T","command":"printf ok","tty":true}"#,
        r#"{"action":"run","ticket":"T","command":"printf ok","sandbox_permissions":"require_escalated"}"#,
        r#"{"action":"run","ticket":"T","command":" "}"#,
        r#"{"action":"run","ticket":"T","command":"a\u0000b"}"#,
        r#"{"action":"run","ticket":"T","command":"printf ok""#,
        r#"{"action":"confirm","ticket":"T"}"#,
        r#"{"action":"complete","ticket":"T","summary":""}"#,
    ] {
        let mut state = State::default();
        let ticket = issue(&mut state, &step);
        let response = reply(bad.replace('T', &ticket));
        assert!(matches!(
            state.decide(&step, response).unwrap(),
            Decision::Retry
        ));
        assert!(state.problem.is_some());
        assert!(state.ticket.is_none());
    }
    let mut state = State::default();
    for count in 1..=MAX_INVALID {
        let ticket = issue(&mut state, &step);
        let mut response =
            reply(json!({"action":"run","command":"printf no","ticket":ticket}).to_string());
        match count {
            1 => response.started(&message("assistant", String::new())),
            2 => response.continuation = true,
            _ => response.received(message("assistant", "extra".into()), None),
        }
        let result = state.decide(&step, response);
        if count < MAX_INVALID {
            assert!(matches!(result, Ok(Decision::Retry)));
        } else {
            assert!(result.is_err());
        }
    }
}

#[tokio::test]
async fn interpreter_harness_terminus_binds_state_to_step_and_invalidates_confirmation() {
    let (_session, mut step) = fixture().await;
    let mut state = State::default();
    for set_directory in [true, false] {
        let ticket = issue(&mut state, &step);
        let mut action = json!({"action":"run","ticket":ticket,"command":"pwd"});
        if set_directory {
            action["workdir"] = json!("synthetic");
        }
        let Decision::Command(ResponseItem::FunctionCall {
            name, arguments, ..
        }) = state.decide(&step, reply(action.to_string())).unwrap()
        else {
            panic!("expected command")
        };
        assert_eq!(name, "exec_command");
        let args: serde_json::Value = serde_json::from_str(&arguments).unwrap();
        assert_eq!(args["workdir"], "synthetic");
        assert_eq!(args["timeout_ms"], 180_000);
        assert!(args.get("tty").is_none());
        assert!(matches!(
            state.decide(&step, reply(action.to_string())).unwrap(),
            Decision::Retry
        ));
    }
    let ticket = issue(&mut state, &step);
    let proposal = json!({"action":"complete","ticket":ticket,"summary":"pending answer"});
    assert!(matches!(
        state.decide(&step, reply(proposal.to_string())).unwrap(),
        Decision::Retry
    ));
    assert!(state.proposed.is_some());
    let settings = Arc::make_mut(&mut Arc::make_mut(&mut step).settings);
    Arc::make_mut(&mut settings.model_info).slug = "router/vendor/other".into();
    let ticket = issue(&mut state, &step);
    assert!(state.workdir.is_none());
    assert!(state.proposed.is_none());
    let stale = json!({"action":"confirm","ticket":ticket});
    assert!(matches!(
        state.decide(&step, reply(stale.to_string())).unwrap(),
        Decision::Retry
    ));
    state.steps = MAX_STEPS;
    assert!(state.prepare(&step, &mut Prompt::default()).is_err());
}

#[tokio::test]
async fn interpreter_harness_terminus_only_accepts_fresh_advertised_client_calls() {
    use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
    use codex_protocol::dynamic_tools::DynamicToolSpec;
    use core_test_support::responses::ev_function_call;

    let (session, original) = fixture().await;
    session
        .replace_dynamic_tools(vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
            name: "synthetic_client".into(),
            description: "Test client tool".into(),
            input_schema: json!({"type":"object","properties":{}}),
            output_schema: None,
            defer_loading: false,
        })])
        .await
        .unwrap();
    let step = session
        .capture_step_context(Arc::clone(&original.turn), &CancellationToken::new())
        .await
        .unwrap();
    let mut state = State::default();
    for (name, id, arguments, accepted) in [
        ("exec_command", "bypass", "{}", false),
        ("synthetic_client", "one", "{", false),
        ("synthetic_client", "one", "{}", true),
        ("synthetic_client", "one", "{}", false),
    ] {
        issue(&mut state, &step);
        let item = ev_function_call(id, name, arguments)["item"].clone();
        let mut response = Response::default();
        response.received(serde_json::from_value(item).unwrap(), None);
        response.settle(true, None);
        let decision = state.decide(&step, response).unwrap();
        assert_eq!(matches!(decision, Decision::Client(_)), accepted);
    }
}

#[tokio::test]
async fn interpreter_harness_terminus_cancellation_discards_queued_action_before_dispatch() {
    let (session, step) = fixture().await;
    let mut state = State::default();
    let ticket = issue(&mut state, &step);
    let response =
        reply(json!({"action":"run","command":"printf never","ticket":ticket}).to_string());
    let cancel = CancellationToken::new();
    cancel.cancel();
    let ctx = HandleOutputCtx {
        sess: Arc::clone(&session),
        step_context: Arc::clone(&step),
        turn_store: Arc::clone(&step.turn.extension_data),
        tool_runtime: ToolCallRuntime::new(
            Arc::clone(&session),
            step,
            Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
        ),
        cancellation_token: cancel,
    };
    let mut output = SamplingRequestResult {
        needs_follow_up: false,
        worker_self_stop: false,
        mailbox_preempted: false,
        last_agent_message: AssistantMessages::default(),
    };
    assert!(state.finish(response, ctx, &mut output).await.is_err());
    assert!(state.ticket.is_none());
    assert!(!session.services.unified_exec_manager.has_processes().await);
    assert!(
        !session
            .clone_history()
            .await
            .raw_items()
            .any(|item| matches!(item, ResponseItem::FunctionCall { .. }))
    );
}

#[tokio::test]
async fn interpreter_harness_terminus_host_denial_never_starts_a_process_or_replays() {
    let (mut session, mut turn) = make_session_and_context().await;
    Arc::make_mut(&mut turn.config).harness = Harness::Terminus;
    Arc::make_mut(&mut session.tool_policy).allowed_tools = Some(Vec::new());
    let session = Arc::new(session);
    let step = session
        .capture_step_context(Arc::new(turn), &CancellationToken::new())
        .await
        .unwrap();
    let mut state = State::default();
    let ticket = issue(&mut state, &step);
    let denied = json!({"action":"run","ticket":ticket,"command":"printf denied"}).to_string();
    assert!(matches!(
        state.decide(&step, reply(denied.clone())).unwrap(),
        Decision::Retry
    ));
    assert_eq!(state.problem, Some("Terminal execution is unavailable."));
    issue(&mut state, &step);
    assert!(matches!(
        state.decide(&step, reply(denied)).unwrap(),
        Decision::Retry
    ));
    let ticket = issue(&mut state, &step);
    let answer = json!({"action":"complete","ticket":ticket,"summary":"No command ran."});
    assert!(matches!(
        state.decide(&step, reply(answer.to_string())).unwrap(),
        Decision::Retry
    ));
    let ticket = issue(&mut state, &step);
    let confirm = json!({"action":"confirm","ticket":ticket}).to_string();
    assert!(matches!(
        state.decide(&step, reply(confirm.clone())).unwrap(),
        Decision::Final(_)
    ));
    assert!(matches!(
        state.decide(&step, reply(confirm)).unwrap(),
        Decision::Retry
    ));
    assert!(!session.services.unified_exec_manager.has_processes().await);
}
