use super::*;
use crate::session::tests::make_session_and_context_with_rx;
use crate::session::tests::update_turn_settings_for_test;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::handlers::unified_exec::preparation::ExecCommandLifetime;
use crate::tools::handlers::unified_exec::preparation::ParsedExecCommand;
use crate::tools::orchestrator::ToolOrchestrator;
use crate::tools::sandboxing::Approvable;
use crate::tools::sandboxing::ApprovalAction;
use crate::tools::sandboxing::ExecApprovalRequirement;
use crate::tools::sandboxing::SandboxAttempt;
use crate::tools::sandboxing::Sandboxable;
use crate::tools::sandboxing::ToolRuntime;
use codex_app_server_protocol::ItemCompletedNotification;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::WarningNotification;
use codex_config::harness::Harness;
use codex_protocol::error::CodexErr;
use codex_protocol::items::TurnItem;
use codex_protocol::protocol::EventMsg;
use codex_sandboxing::SandboxablePreference;
use codex_tools::ToolName;
use tokio_util::sync::CancellationToken;

/// Retain the prepared request's policy decision. Inject a failure at the
/// launch boundary without giving this fixture a process implementation.
struct SetupFailure {
    requirement: ExecApprovalRequirement,
    attempts: usize,
}

impl Approvable<PreparedExecCommand> for SetupFailure {
    fn approval_action(
        &self,
        req: &PreparedExecCommand,
        id: &str,
    ) -> std::io::Result<ApprovalAction> {
        Ok(req.approval_action(id, &self.requirement))
    }

    fn exec_approval_requirement(
        &self,
        _: &PreparedExecCommand,
    ) -> Option<ExecApprovalRequirement> {
        Some(self.requirement.clone())
    }
}

impl Sandboxable for SetupFailure {
    fn sandbox_preference(&self) -> SandboxablePreference {
        SandboxablePreference::Auto
    }
}

impl ToolRuntime<PreparedExecCommand, UnifiedExecProcess> for SetupFailure {
    fn turn_environment<'a>(&self, req: &'a PreparedExecCommand) -> &'a TurnEnvironment {
        &req.turn_environment
    }

    async fn run(
        &mut self,
        req: &PreparedExecCommand,
        attempt: &SandboxAttempt<'_>,
        ctx: &ToolCtx,
    ) -> Result<UnifiedExecProcess, ToolError> {
        self.attempts += 1;
        assert!(attempt.sandbox_requested);
        with_launch_failure_events(
            Err(ToolError::Codex(CodexErr::Sandbox(
                SandboxErr::BubblewrapSetup,
            ))),
            req,
            ctx,
            &mut CommandApproval::default(),
        )
        .await
    }
}

#[test_case::test_case(Harness::Auto, "gpt-5.5"; "codex")]
#[test_case::test_case(Harness::Auto, "vendor/coder"; "minimal")]
#[test_case::test_case(Harness::Terminus, "vendor/coder"; "terminus")]
#[tokio::test]
async fn sandbox_setup_injected_is_terminal(harness: Harness, model: &str) {
    let (session, mut turn, events) = make_session_and_context_with_rx().await;
    let context = Arc::get_mut(&mut turn).unwrap();
    Arc::make_mut(&mut context.config).harness = harness;
    update_turn_settings_for_test(context, |settings| {
        Arc::make_mut(&mut settings.model_info).slug = model.to_owned();
    });
    let cancellation_token = CancellationToken::new();
    let step_context = session
        .capture_step_context(turn, &cancellation_token)
        .await
        .unwrap();
    let ctx = ToolCtx {
        session,
        step_context,
        cancellation_token,
        call_id: "injected".into(),
        tool_name: ToolName::plain("exec_command"),
    };
    let step = &ctx.step_context;
    let env = step.environments.resolve_env(None).unwrap();
    let lifetime = if harness == Harness::Terminus {
        ExecCommandLifetime::OneShot
    } else {
        ExecCommandLifetime::Interactive
    };
    let req = ParsedExecCommand::parse(r#"{"cmd":"printf synthetic"}"#, &ctx.session, step, env)
        .unwrap()
        .prepare(lifetime)
        .unwrap();
    let mut runtime = SetupFailure {
        requirement: req.approval_requirement(&ctx.session, step).await,
        attempts: 0,
    };
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        ToolOrchestrator::new().run(&mut runtime, &req, &ctx),
    )
    .await
    .expect("unexpected approval wait");
    assert!(
        matches!(result, Err(ToolError::Codex(e)) if matches!(e.details(), CodexErrorDetails::Sandbox(SandboxErr::BubblewrapSetup)))
    );
    assert_eq!(runtime.attempts, 1);
    let mut observed = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event.msg {
            EventMsg::ExecApprovalRequest(_) => panic!("unexpected escalation"),
            EventMsg::ItemStarted(start) if matches!(start.item, TurnItem::CommandExecution(_)) => {
                observed.push("start")
            }
            EventMsg::ItemCompleted(end) => {
                let TurnItem::CommandExecution(item) = &end.item else {
                    continue;
                };
                assert_eq!(item.id, ctx.call_id);
                assert!(item.process_id.is_none());
                assert_eq!(item.exit_code, Some(1));
                assert_eq!(
                    item.aggregated_output,
                    Some(SandboxErr::BubblewrapSetup.to_string())
                );
                let notification = ServerNotification::ItemCompleted(ItemCompletedNotification {
                    item: (&end).into(),
                    thread_id: end.thread_id.to_string(),
                    turn_id: end.turn_id,
                    content_token_count: end.content_token_count,
                    completed_at_ms: end.completed_at_ms,
                });
                let wire = serde_json::to_value(notification).unwrap();
                assert_eq!(wire["method"], "item/completed");
                assert_eq!(wire["params"]["item"]["status"], "failed");
                assert!(
                    wire["params"]["item"]["aggregatedOutput"]
                        == SandboxErr::BubblewrapSetup.to_string()
                );
                observed.push("failure");
            }
            EventMsg::Warning(w) if w.message == SandboxErr::BubblewrapSetup.to_string() => {
                let notification = ServerNotification::Warning(WarningNotification {
                    thread_id: Some(ctx.session.thread_id.to_string()),
                    message: w.message,
                });
                let wire = serde_json::to_value(notification).unwrap();
                assert_eq!(wire["method"], "warning");
                assert!(wire["params"]["message"] == SandboxErr::BubblewrapSetup.to_string());
                observed.push("warning")
            }
            _ => {}
        }
    }
    assert_eq!(observed, ["start", "failure", "warning"]);
}
