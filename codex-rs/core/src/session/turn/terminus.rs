//! Turn-local, whole-response terminal actions. Nothing in transcript history
//! is executable input. Only a successfully settled response can spend a ticket.
use super::*;
use serde::Deserialize;

const MAX_ACTION_BYTES: usize = 32 * 1024;
const MAX_INVALID: u8 = 3;
const MAX_STEPS: u8 = 64;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Run {
        ticket: String,
        command: String,
        #[serde(default)]
        workdir: String,
    },
    Complete {
        ticket: String,
        summary: String,
    },
    Confirm {
        ticket: String,
    },
}

#[derive(Default)]
pub(super) struct State {
    // Never serialize tickets, pending answers or working directories to a rollout.
    ticket: Option<String>,
    model: String,
    workdir: Option<String>,
    proposed: Option<String>,
    problem: Option<&'static str>,
    invalid: u8,
    steps: u8,
    client_calls: HashSet<String>,
}

/// Keep the entire response behind a commit boundary. A second item, a
/// dangling start, or an incomplete message invalidates the whole action.
#[derive(Default)]
pub(super) struct Response {
    item: Option<ResponseItem>,
    pending: Option<(std::mem::Discriminant<ResponseItem>, Option<String>)>,
    invalid: bool,
    settled: bool,
    guardian_probe: Option<bool>,
    continuation: bool,
    moderation: Option<codex_protocol::protocol::TargetedAnswerModeration>,
}

impl Response {
    pub(super) fn started(&mut self, item: &ResponseItem) {
        self.invalid |= self.pending.is_some() || self.item.is_some();
        self.pending = Some((
            std::mem::discriminant(item),
            item.id().map(|id| id.as_str().to_owned()),
        ));
    }

    pub(super) fn received(&mut self, item: ResponseItem, guardian_probe: Option<bool>) {
        self.guardian_probe = guardian_probe;
        if let Some((kind, id)) = self.pending.take() {
            self.invalid |= kind != std::mem::discriminant(&item)
                || id.is_some_and(|id| item.id().is_none_or(|done| done.as_str() != id));
        }
        self.invalid |= self.item.is_some();
        self.item = Some(item);
    }

    pub(super) fn settle(
        &mut self,
        continuation: bool,
        moderation: Option<codex_protocol::protocol::TargetedAnswerModeration>,
    ) {
        self.settled = true;
        self.continuation = continuation;
        self.moderation = moderation;
    }
}

enum Decision {
    Command(ResponseItem),
    Client(ResponseItem),
    Final(ResponseItem),
    Retry,
}

fn message(role: &str, text: String) -> ResponseItem {
    let content = if role == "assistant" {
        ContentItem::OutputText {
            text,
            annotations: None,
            logprobs: None,
        }
    } else {
        ContentItem::InputText { text }
    };
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: role.to_owned(),
        content: vec![content],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

impl State {
    pub(super) fn interrupt(&mut self) {
        self.ticket = None;
        self.proposed = None;
        self.problem = None;
        self.workdir = None;
    }

    pub(super) fn prepare(
        &mut self,
        step: &StepContext,
        prompt: &mut Prompt,
    ) -> CodexResult<Option<Response>> {
        let Some(native) = &step.tool_router.terminus else {
            self.interrupt();
            return Ok(None);
        };
        if prompt.output_schema.is_some() || step.turn.mode() == ModeKind::Plan {
            return Err(CodexErr::InvalidRequest("Terminus requires a coding turn without an output schema. Choose another harness for plan or structured-output tasks.".into()));
        }
        let model = &step.settings.model_info.slug;
        if self.model != *model {
            self.interrupt();
            self.model.clone_from(model);
        }
        if self.steps >= MAX_STEPS {
            return Err(CodexErr::Fatal(
                "Terminus reached its 64-step limit. Review the last result and start a new turn."
                    .into(),
            ));
        }
        if self.steps == 0 {
            for item in &prompt.input {
                if let ResponseItem::FunctionCall { call_id, .. }
                | ResponseItem::ToolSearchCall {
                    call_id: Some(call_id),
                    ..
                } = item
                {
                    self.client_calls.insert(call_id.clone());
                }
            }
        }
        let ticket = Uuid::new_v4().simple().to_string();
        let mut instruction = format!(
            r#"Terminus. Send one JSON object as your entire assistant message, without fences or commentary. Use ticket "{ticket}" exactly once. You may instead call one listed client tool on its own.
To propose completion send {{"action":"complete","ticket":"{ticket}","summary":"your answer with checks and limitations"}}. You must confirm separately."#
        );
        if native.exposes_tool(&ToolName::plain("exec_command")) {
            instruction.push_str(&format!(
                r#"
To run a foreground command send {{"action":"run","ticket":"{ticket}","command":"...","workdir":"."}}. Each command has a fresh shell and a 180 second limit. Omit workdir to reuse the previous requested directory. Paths resolve from the workspace. Shell state and cd do not carry over. Inspect exit status and output in the tool result. Never start background jobs."#
            ));
        } else {
            instruction.push_str("\nTerminal execution is unavailable under the current policy or environment selection. Explain the limitation if it blocks the task.");
        }
        if let Some(summary) = &self.proposed {
            // A model-provided answer is never promoted to developer instructions.
            prompt.input.push(message("assistant", summary.clone()));
            instruction.push_str(&format!(
                r#"
Review your proposed answer above against the task and observations. If satisfied send {{"action":"confirm","ticket":"{ticket}"}}. Otherwise continue working."#
            ));
        }
        if let Some(problem) = self.problem {
            instruction.push_str("\nPrevious response rejected without execution. ");
            instruction.push_str(problem);
        }
        self.ticket = Some(ticket);
        prompt.parallel_tool_calls = false;
        prompt.input.push(message("developer", instruction));
        Ok(Some(Response::default()))
    }

    fn reject(&mut self, problem: &'static str) -> CodexResult<Decision> {
        self.proposed = None;
        self.problem = Some(problem);
        self.invalid += 1;
        if self.invalid >= MAX_INVALID {
            return Err(CodexErr::Fatal(format!(
                "Terminus stopped after three invalid responses. {problem} Review the last observation before retrying."
            )));
        }
        Ok(Decision::Retry)
    }

    fn decide(&mut self, step: &StepContext, mut response: Response) -> CodexResult<Decision> {
        let Some(expected) = self.ticket.take() else {
            return self.reject("Missing or already used ticket.");
        };
        self.steps += 1;
        if !response.settled || response.pending.is_some() || response.invalid {
            return self.reject("Return exactly one complete action.");
        }
        let Some(item) = response.item.take() else {
            return self.reject("No action received.");
        };
        let decision = match item {
            ResponseItem::FunctionCall {
                ref name,
                ref namespace,
                ref call_id,
                ref status,
                ref arguments,
                ..
            } if !call_id.trim().is_empty()
                && serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
                    arguments,
                )
                .is_ok()
                && status.as_deref().is_none_or(|s| s == "completed")
                && step
                    .tool_router
                    .exposes_tool(&ToolName::new(namespace.clone(), name.as_str()))
                && self.client_calls.insert(call_id.clone()) =>
            {
                self.proposed = None;
                Decision::Client(item)
            }
            ResponseItem::ToolSearchCall {
                call_id: Some(ref call_id),
                ref execution,
                ref status,
                ..
            } if execution == "client"
                && !call_id.trim().is_empty()
                && status.as_deref().is_none_or(|s| s == "completed")
                && step
                    .tool_router
                    .model_visible_specs()
                    .iter()
                    .any(|spec| matches!(spec, ToolSpec::ToolSearch { .. }))
                && self.client_calls.insert(call_id.clone()) =>
            {
                self.proposed = None;
                Decision::Client(item)
            }
            ResponseItem::Message {
                role,
                content,
                status,
                phase,
                encrypted_content: None,
                id,
                ..
            } if role == "assistant"
                && !response.continuation
                && matches!(phase, None | Some(MessagePhase::FinalAnswer))
                && status.as_deref().is_none_or(|s| s == "completed") =>
            {
                let [ContentItem::OutputText { text, .. }] = content.as_slice() else {
                    return self.reject("Expected a single JSON text block.");
                };
                if text.len() > MAX_ACTION_BYTES {
                    return self.reject("Shorten the action to at most 32 KiB.");
                }
                let Ok(action) = serde_json::from_str::<Action>(text) else {
                    return self.reject(
                        "Invalid JSON or unexpected fields. Match one of the provided forms.",
                    );
                };
                match action {
                    Action::Run {
                        ticket,
                        command,
                        workdir,
                    } if ticket == expected => {
                        if command.trim().is_empty()
                            || command.contains('\0')
                            || workdir.contains('\0')
                            || (!workdir.is_empty() && workdir.trim().is_empty())
                        {
                            return self.reject("Invalid command or workdir.");
                        }
                        if !step.tool_router.terminus.as_ref().is_some_and(|native| {
                            native.exposes_tool(&ToolName::plain("exec_command"))
                        }) {
                            return self.reject("Terminal execution is unavailable.");
                        }
                        self.proposed = None;
                        if !workdir.is_empty() {
                            self.workdir = Some(workdir);
                        }
                        let arguments = serde_json::json!({
                            "cmd": command,
                            "workdir": self.workdir,
                            "timeout_ms": 180_000,
                            "max_output_tokens": 2500,
                        });
                        Decision::Command(ResponseItem::FunctionCall {
                            id: None,
                            status: None,
                            encrypted_content: None,
                            namespace: None,
                            name: "exec_command".into(),
                            call_id: format!("term_{}", Uuid::new_v4().simple()),
                            arguments: arguments.to_string(),
                            encrypted_function_args: None,
                            internal_chat_message_metadata_passthrough: None,
                        })
                    }
                    Action::Complete { ticket, summary }
                        if ticket == expected && !summary.trim().is_empty() =>
                    {
                        self.proposed = Some(summary);
                        Decision::Retry
                    }
                    Action::Confirm { ticket } if ticket == expected => {
                        let Some(summary) = self.proposed.take() else {
                            return self.reject("Propose completion before confirming.");
                        };
                        let mut answer = message("assistant", summary);
                        if let ResponseItem::Message {
                            id: answer_id,
                            phase,
                            ..
                        } = &mut answer
                        {
                            *answer_id = id;
                            *phase = Some(MessagePhase::FinalAnswer);
                        }
                        Decision::Final(answer)
                    }
                    _ => return self.reject("Use the latest ticket and a nonempty summary."),
                }
            }
            _ => {
                return self
                    .reject("Expected a complete action or a single advertised client call.");
            }
        };
        self.problem = None;
        self.invalid = 0;
        Ok(decision)
    }

    pub(super) async fn finish(
        &mut self,
        response: Response,
        mut ctx: HandleOutputCtx,
        output: &mut SamplingRequestResult,
    ) -> CodexResult<()> {
        if ctx.cancellation_token.is_cancelled()
            || ctx.step_context.turn_cancellation.is_cancelled()
        {
            self.interrupt();
            return Err(CodexErr::TurnAborted);
        }
        output.needs_follow_up = true;
        if output.mailbox_preempted
            || ctx
                .step_context
                .preempt
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            || ctx
                .sess
                .input_queue
                .has_pending_input(&ctx.sess.active_turn)
                .await
        {
            self.interrupt();
            return Ok(());
        }
        let guardian_probe = response.guardian_probe;
        let moderation = response.moderation.clone();
        if moderation
            .as_ref()
            .is_some_and(|decision| decision.moderated)
        {
            self.interrupt();
            return Err(CodexErr::Fatal(
                "Terminus stopped on a moderated response.".into(),
            ));
        }
        let item = match self.decide(&ctx.step_context, response)? {
            Decision::Retry => return Ok(()),
            Decision::Final(item) | Decision::Client(item) => item,
            Decision::Command(item) => {
                let native = ctx
                    .step_context
                    .tool_router
                    .terminus
                    .clone()
                    .ok_or_else(|| CodexErr::Fatal("Terminus terminal unavailable".into()))?;
                let step = Arc::make_mut(&mut ctx.step_context);
                step.tool_router = native;
                ctx.tool_runtime.step_context = Arc::clone(&ctx.step_context);
                item
            }
        };
        if guardian_probe.is_some() {
            let step = Arc::make_mut(&mut ctx.tool_runtime.step_context);
            step.serving_assessment = None;
            step.guardian_probe = guardian_probe;
        }
        // Use the same history, hook, approval, cancellation and process lifetime
        // paths as a direct tool call. This runs outside transport retry handling.
        let result = handle_output_item_done(&mut ctx, item, None, moderation.as_ref()).await?;
        if let Some(tool) = result.tool_future {
            let observation = tool.await?;
            mark_thread_memory_mode_polluted_if_external_context(
                &ctx.sess,
                &ctx.step_context.turn,
                &observation.item,
            )
            .await;
            ctx.sess
                .record_step_items(
                    &ctx.step_context,
                    vec![observation],
                    &ctx.cancellation_token,
                )
                .await;
        }
        if ctx.cancellation_token.is_cancelled()
            || ctx.step_context.turn_cancellation.is_cancelled()
        {
            self.interrupt();
            return Err(CodexErr::TurnAborted);
        }
        if let Some(answer) = result.last_agent_message {
            output.last_agent_message.record(answer);
        }
        output.needs_follow_up = result.needs_follow_up;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
