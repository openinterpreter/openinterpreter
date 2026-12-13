use super::thread_input::DIRECT_INPUT_TO_MULTI_AGENT_V2_SUBAGENT_ERROR;
use super::thread_input::can_accept_direct_input;
use super::thread_input::ensure_direct_input_allowed;
use super::*;
use codex_app_server_protocol::ThreadGoalDocument;
use codex_app_server_protocol::ThreadGoalDocumentCreateParams;
use codex_app_server_protocol::ThreadGoalDocumentCreatePrecondition;
use codex_app_server_protocol::ThreadGoalDocumentCreateResponse;
use codex_app_server_protocol::ThreadGoalDocumentGetParams;
use codex_app_server_protocol::ThreadGoalDocumentGetResponse;
use codex_app_server_protocol::ThreadGoalDocumentSetParams;
use codex_app_server_protocol::ThreadGoalDocumentSetResponse;
use codex_app_server_protocol::ThreadGoalMutationOrigin;
use codex_app_server_protocol::ThreadGoalRevision;
use codex_core::context::UserGoalUpdate;
use codex_goal_extension::GoalDocumentCreateRequest;
use codex_goal_extension::GoalObjectiveUpdate;
use codex_goal_extension::GoalService;
use codex_goal_extension::GoalServiceError;
use codex_goal_extension::GoalSetRequest;
use codex_goal_extension::GoalTokenBudgetUpdate;
use codex_goal_extension::MAX_GOAL_DOCUMENT_BYTES;
use codex_goal_extension::read_managed_goal_document;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_rollout::RolloutRecorder;
use codex_rollout::WriterLockCoordinator;
use sha2::Digest;
use sha2::Sha256;

#[path = "thread_goal_user_context.rs"]
mod user_context;

enum GoalAccess {
    Read,
    Mutate,
}

#[derive(Clone)]
pub(crate) struct ThreadGoalRequestProcessor {
    thread_manager: Arc<ThreadManager>,
    outgoing: Arc<OutgoingMessageSender>,
    config: Arc<Config>,
    thread_state_manager: ThreadStateManager,
    state_db: Option<StateDbHandle>,
    goal_service: Arc<GoalService>,
    config_manager: ConfigManager,
    writer_locks: Arc<WriterLockCoordinator>,
}

impl ThreadGoalRequestProcessor {
    pub(crate) fn new(
        thread_manager: Arc<ThreadManager>,
        outgoing: Arc<OutgoingMessageSender>,
        config: Arc<Config>,
        thread_state_manager: ThreadStateManager,
        state_db: Option<StateDbHandle>,
        goal_service: Arc<GoalService>,
        config_manager: ConfigManager,
    ) -> Self {
        let writer_locks = Arc::new(WriterLockCoordinator::new(&config.codex_home));
        Self {
            thread_manager,
            outgoing,
            config,
            thread_state_manager,
            state_db,
            goal_service,
            config_manager,
            writer_locks,
        }
    }

    pub(crate) async fn thread_goal_set(
        &self,
        request_id: ConnectionRequestId,
        params: ThreadGoalSetParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.thread_goal_set_inner(request_id, params)
            .await
            .map(|()| None)
    }

    pub(crate) async fn thread_goal_get(
        &self,
        params: ThreadGoalGetParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.thread_goal_get_inner(params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn thread_goal_document_get(
        &self,
        params: ThreadGoalDocumentGetParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        if !self.config.features.enabled(Feature::Goals) {
            return Err(invalid_request("goals feature is disabled"));
        }
        let thread_id = parse_thread_id_for_request(&params.thread_id)?;
        let state_db = self
            .state_db_for_materialized_thread(thread_id, GoalAccess::Read)
            .await?;
        let store = state_db.thread_goals();
        let goal = store
            .get_thread_goal(thread_id)
            .await
            .map_err(|err| internal_error(format!("failed to read thread goal: {err}")))?;
        let metadata = store
            .get_thread_goal_document(thread_id)
            .await
            .map_err(|err| {
                internal_error(format!("failed to read Goal document metadata: {err}"))
            })?;
        let mut response = ThreadGoalDocumentGetResponse {
            goal: goal.clone().map(api_thread_goal_from_state),
            document: None,
            content: None,
        };
        if let Some(metadata) = metadata {
            if !goal
                .as_ref()
                .is_some_and(|goal| metadata.mission_revision <= goal.mission_revision)
            {
                return Err(internal_error(
                    "Goal document revision is not bound to the Goal",
                ));
            }
            let content = read_managed_goal_document(state_db.sqlite().home(), &metadata)
                .await
                .map_err(internal_error)?;
            response.document = Some(ThreadGoalDocument {
                path: metadata.path,
                sha256: metadata.sha256,
                byte_length: metadata.byte_length,
                mission_revision: metadata.mission_revision,
            });
            response.content = Some(content);
        }
        let reread = store
            .get_thread_goal(thread_id)
            .await
            .map_err(|err| internal_error(format!("failed to reread thread goal: {err}")))?;
        if goal.as_ref().map(api_thread_goal_revision_from_state)
            != reread.as_ref().map(api_thread_goal_revision_from_state)
        {
            return Err(internal_error("Goal changed during document read"));
        }
        Ok(Some(response.into()))
    }

    pub(crate) async fn thread_goal_document_set(
        &self,
        request_id: ConnectionRequestId,
        params: ThreadGoalDocumentSetParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        if !self.config.features.enabled(Feature::Goals) {
            return Err(invalid_request("goals feature is disabled"));
        }
        let thread_id = parse_thread_id_for_request(&params.thread_id)?;
        let expected = ThreadGoalRevision {
            goal_id: params.expected_goal_id,
            status: params.expected_status,
            mission_revision: params.expected_mission_revision,
            lifecycle_revision: params.expected_lifecycle_revision,
        };
        validate_goal_predecessor(&expected)?;
        let objective = params.objective.trim();
        codex_protocol::protocol::validate_thread_goal_objective(objective)
            .map_err(invalid_params)?;
        validate_goal_document_content(&params.document)?;

        let _goal_resume_guard = self.thread_state_manager.lock_goal_resume(thread_id).await;
        let state_db = self
            .state_db_for_materialized_thread(thread_id, GoalAccess::Mutate)
            .await?;
        self.reconcile_thread_goal_rollout(thread_id, &state_db)
            .await?;
        let previous = state_db
            .thread_goals()
            .get_thread_goal(thread_id)
            .await
            .map_err(|err| internal_error(format!("failed to read thread goal: {err}")))?
            .filter(|goal| api_thread_goal_revision_from_state(goal) == expected)
            .ok_or_else(stale_goal_revision)?;
        let live_thread = self.thread_manager.get_thread(thread_id).await.ok();
        let status = params.status.map(ThreadGoalStatus::to_core);
        if status.unwrap_or_else(|| expected.status.to_core())
            == codex_protocol::protocol::ThreadGoalStatus::Active
            && let Some(thread) = live_thread.as_ref()
        {
            self.config_manager
                .check_thread_model_provider(thread.config().await.as_ref())
                .await
                .map_err(|error| config_load_error(&error))?;
        }
        let metadata = stage_managed_goal_document(
            state_db.sqlite().home(),
            thread_id,
            expected.mission_revision + 1,
            params.document,
        )
        .await?;
        let outcome = self
            .goal_service
            .set_thread_goal_document(&state_db, &previous, objective, status, &metadata)
            .await
            .map_err(goal_service_error)?
            .ok_or_else(stale_goal_revision)?;
        let revision = api_thread_goal_revision_from_state(outcome.persisted_goal());
        let goal = ThreadGoal::from(outcome.goal.clone());
        if let Some(thread) = live_thread
            && let Err(err) = thread
                .append_rollout_items(&[outcome.thread_goal_updated_item()])
                .await
        {
            warn!("failed to persist managed Goal update for live thread {thread_id}: {err}");
        }
        let listener_command_tx = {
            let thread_state = self.thread_state_manager.thread_state(thread_id).await;
            thread_state.lock().await.listener_command_tx()
        };
        self.outgoing
            .send_response(
                request_id,
                ThreadGoalDocumentSetResponse {
                    goal: goal.clone(),
                    document: ThreadGoalDocument {
                        path: metadata.path,
                        sha256: metadata.sha256,
                        byte_length: metadata.byte_length,
                        mission_revision: metadata.mission_revision,
                    },
                    revision,
                },
            )
            .await;
        self.emit_thread_goal_updated_ordered(thread_id, goal, listener_command_tx)
            .await;
        outcome.apply_runtime_effects(&self.goal_service).await;
        Ok(None)
    }

    pub(crate) async fn thread_goal_document_create(
        &self,
        request_id: ConnectionRequestId,
        params: ThreadGoalDocumentCreateParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        use codex_state::ThreadGoalDocumentCreateOutcome;
        if !self.config.features.enabled(Feature::Goals) {
            return Err(invalid_request("goals feature is disabled"));
        }
        let thread_id = parse_thread_id_for_request(&params.thread_id)?;
        if params.creation_id.trim().is_empty() || params.creation_id.len() > 256 {
            return Err(invalid_params("invalid managed Goal creationId"));
        }
        if params.status != ThreadGoalStatus::Active {
            return Err(invalid_params(
                "managed Goal creation requires active status",
            ));
        }
        let previous = match params.precondition {
            ThreadGoalDocumentCreatePrecondition::Absent { admission_state }
                if admission_state == "noGoal" =>
            {
                None
            }
            ThreadGoalDocumentCreatePrecondition::Completed {
                expected_goal_id,
                expected_status: ThreadGoalStatus::Complete,
                expected_mission_revision,
                expected_lifecycle_revision,
            } => {
                let revision = ThreadGoalRevision {
                    goal_id: expected_goal_id,
                    status: ThreadGoalStatus::Complete,
                    mission_revision: expected_mission_revision,
                    lifecycle_revision: expected_lifecycle_revision,
                };
                validate_goal_predecessor(&revision)?;
                Some(revision)
            }
            _ => return Err(invalid_params("invalid managed Goal creation precondition")),
        };
        let objective = params.objective.trim();
        codex_protocol::protocol::validate_thread_goal_objective(objective)
            .map_err(invalid_params)?;
        validate_goal_document_content(&params.document)?;

        // Use the retained receipt hash representation so lock-bound retries
        // cannot turn into a second identity transition across an upgrade.
        let precondition = match previous.as_ref() {
            None => serde_json::json!({"kind": "absent", "admission_state": "no_goal"}),
            Some(revision) => serde_json::json!({
                "kind": "completed",
                "expected_goal_id": revision.goal_id,
                "expected_status": "complete",
                "expected_mission_revision": revision.mission_revision,
                "expected_lifecycle_revision": revision.lifecycle_revision,
            }),
        };
        let payload = serde_json::to_vec(&serde_json::json!({
            "document": params.document,
            "objective": objective,
            "status": "active",
            "token_budget": null,
            "precondition": precondition,
        }))
        .map_err(|err| internal_error(format!("failed to hash Goal creation request: {err}")))?;
        let request_digest = format!("{:x}", Sha256::digest(payload));
        let _goal_resume_guard = self.thread_state_manager.lock_goal_resume(thread_id).await;
        let state_db = self
            .state_db_for_materialized_thread(thread_id, GoalAccess::Mutate)
            .await?;
        self.reconcile_thread_goal_rollout(thread_id, &state_db)
            .await?;
        let live_thread = self.thread_manager.get_thread(thread_id).await.ok();
        let max_goal_token_budget = if let Some(thread) = live_thread.as_ref() {
            let config = thread.config().await;
            self.config_manager
                .check_thread_model_provider(config.as_ref())
                .await
                .map_err(|error| config_load_error(&error))?;
            config.max_goal_token_budget
        } else {
            self.config.max_goal_token_budget
        };
        let document =
            stage_managed_goal_document(state_db.sqlite().home(), thread_id, 1, params.document)
                .await?;
        let (result, outcome) = self
            .goal_service
            .create_thread_goal_document(
                &state_db,
                GoalDocumentCreateRequest {
                    thread_id,
                    creation_id: &params.creation_id,
                    request_digest: &request_digest,
                    objective,
                    completed_predecessor: previous.as_ref().map(|revision| {
                        (
                            revision.goal_id.as_str(),
                            revision.mission_revision,
                            revision.lifecycle_revision,
                        )
                    }),
                    max_goal_token_budget,
                    document: &document,
                },
            )
            .await
            .map_err(goal_service_error)?;
        let (receipt, replayed) = match result {
            ThreadGoalDocumentCreateOutcome::Created(receipt) => (receipt, false),
            ThreadGoalDocumentCreateOutcome::Replayed(receipt) => (receipt, true),
            ThreadGoalDocumentCreateOutcome::Conflict(_) => return Err(stale_goal_revision()),
        };
        let revision = api_thread_goal_revision_from_state(&receipt.goal);
        let goal = api_thread_goal_from_state(receipt.goal);
        if let (Some(thread), Some(outcome)) = (live_thread, outcome.as_ref())
            && let Err(err) = thread
                .append_rollout_items(&[outcome.thread_goal_updated_item()])
                .await
        {
            warn!("failed to persist managed Goal creation for live thread {thread_id}: {err}");
        }
        let listener_command_tx = {
            let thread_state = self.thread_state_manager.thread_state(thread_id).await;
            thread_state.lock().await.listener_command_tx()
        };
        self.outgoing
            .send_response(
                request_id,
                ThreadGoalDocumentCreateResponse {
                    creation_id: receipt.creation_id,
                    previous_revision: receipt
                        .previous_goal
                        .as_ref()
                        .map(api_thread_goal_revision_from_state),
                    goal: goal.clone(),
                    document: ThreadGoalDocument {
                        path: receipt.document.path,
                        sha256: receipt.document.sha256,
                        byte_length: receipt.document.byte_length,
                        mission_revision: receipt.document.mission_revision,
                    },
                    revision,
                    replayed,
                },
            )
            .await;
        if let Some(outcome) = outcome {
            self.emit_thread_goal_updated_ordered(thread_id, goal, listener_command_tx)
                .await;
            outcome.apply_runtime_effects(&self.goal_service).await;
        }
        Ok(None)
    }

    pub(crate) async fn thread_goal_clear(
        &self,
        request_id: ConnectionRequestId,
        params: ThreadGoalClearParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.thread_goal_clear_inner(request_id, params)
            .await
            .map(|()| None)
    }

    pub(crate) async fn emit_resume_goal_snapshot(&self, thread_id: ThreadId) {
        if !self.config.features.enabled(Feature::Goals) {
            return;
        }
        self.emit_thread_goal_snapshot(thread_id).await;
    }

    pub(crate) async fn pending_resume_goal_state(
        &self,
        thread: &CodexThread,
    ) -> (bool, Option<StateDbHandle>) {
        let emit_thread_goal_update = self.config.features.enabled(Feature::Goals);
        let thread_goal_state_db = if emit_thread_goal_update {
            if let Some(state_db) = thread.state_db() {
                Some(state_db)
            } else {
                self.state_db.clone()
            }
        } else {
            None
        };
        (emit_thread_goal_update, thread_goal_state_db)
    }

    pub(crate) async fn restore_inherited_goal_runtime(&self, thread_id: ThreadId) {
        if let Err(err) = self
            .goal_service
            .restore_thread_runtime_after_resume(thread_id)
            .await
        {
            warn!("failed to restore inherited goal runtime for {thread_id}: {err}");
        }
    }

    pub(crate) async fn flush_goal_progress_for_fork(
        &self,
        thread_id: ThreadId,
    ) -> Result<(), String> {
        self.goal_service
            .flush_thread_goal_progress_for_fork(thread_id)
            .await
            .map_err(|err| err.to_string())
    }

    async fn thread_goal_set_inner(
        &self,
        request_id: ConnectionRequestId,
        params: ThreadGoalSetParams,
    ) -> Result<(), JSONRPCErrorError> {
        if !self.config.features.enabled(Feature::Goals) {
            return Err(invalid_request("goals feature is disabled"));
        }

        let thread_id = parse_thread_id_for_request(params.thread_id.as_str())?;
        let _goal_resume_guard = self.thread_state_manager.lock_goal_resume(thread_id).await;
        let state_db = self
            .state_db_for_materialized_thread(thread_id, GoalAccess::Mutate)
            .await?;
        self.reconcile_thread_goal_rollout(thread_id, &state_db)
            .await?;
        // Active goals can immediately inject an objective or start an idle turn.
        // Stopping a goal must remain possible after managed policy changes.
        let existing_goal = self
            .goal_service
            .get_thread_goal(&state_db, thread_id)
            .await
            .map_err(goal_service_error)?;
        let resulting_status = params
            .status
            .map(ThreadGoalStatus::to_core)
            .or_else(|| existing_goal.as_ref().map(|goal| goal.status))
            .unwrap_or(codex_protocol::protocol::ThreadGoalStatus::Active);
        if resulting_status == codex_protocol::protocol::ThreadGoalStatus::Active
            && let Ok(thread) = self.thread_manager.get_thread(thread_id).await
        {
            self.config_manager
                .check_thread_model_provider(thread.config().await.as_ref())
                .await
                .map_err(|error| config_load_error(&error))?;
        }
        let max_goal_token_budget = match self.thread_manager.get_thread(thread_id).await {
            Ok(thread) => thread.config().await.max_goal_token_budget,
            Err(_) => self.config.max_goal_token_budget,
        };

        let listener_command_tx = {
            let thread_state = self.thread_state_manager.thread_state(thread_id).await;
            let thread_state = thread_state.lock().await;
            thread_state.listener_command_tx()
        };
        let status = params.status.map(ThreadGoalStatus::to_core);
        let objective = params.objective.as_deref().map(str::trim);

        let outcome = self
            .goal_service
            .set_thread_goal(
                &state_db,
                GoalSetRequest {
                    thread_id,
                    objective: objective
                        .map(GoalObjectiveUpdate::Set)
                        .unwrap_or(GoalObjectiveUpdate::Keep),
                    status,
                    token_budget: match params.token_budget {
                        Some(token_budget) => GoalTokenBudgetUpdate::Set(token_budget),
                        None => GoalTokenBudgetUpdate::Keep,
                    },
                    max_goal_token_budget,
                },
                Box::pin(async {
                    if params.origin == Some(ThreadGoalMutationOrigin::User)
                        && (objective.is_some() || status.is_some())
                    {
                        self.record_user_goal_update(
                            thread_id,
                            UserGoalUpdate::Set {
                                objective: objective.map(str::to_owned),
                                status,
                            },
                        )
                        .await?;
                    }
                    Ok(())
                }),
            )
            .await
            .map_err(goal_service_error)?;
        let goal = ThreadGoal::from(outcome.goal.clone());

        let persist_result = match self.thread_manager.get_thread(thread_id).await {
            Ok(thread) => {
                let needs_settings_checkpoint = match thread.rollout_path() {
                    Some(path) => codex_rollout::existing_rollout_path(&path).await.is_none(),
                    None => false,
                };
                match thread
                    .append_rollout_items(&[outcome.thread_goal_updated_item()])
                    .await
                {
                    // Automatic and legacy callers still need goal-first settings persisted,
                    // even though they do not record a user instruction.
                    Ok(()) if needs_settings_checkpoint => {
                        thread.checkpoint_thread_settings().await
                    }
                    result => result,
                }
            }
            Err(_) => Ok(()),
        };
        if let Err(err) = persist_result {
            warn!("failed to persist goal update for live thread {thread_id}: {err}");
        }

        self.outgoing
            .send_response(
                request_id.clone(),
                ThreadGoalSetResponse { goal: goal.clone() },
            )
            .await;
        self.emit_thread_goal_updated_ordered(thread_id, goal, listener_command_tx)
            .await;
        outcome.apply_runtime_effects(&self.goal_service).await;
        Ok(())
    }

    async fn thread_goal_get_inner(
        &self,
        params: ThreadGoalGetParams,
    ) -> Result<ThreadGoalGetResponse, JSONRPCErrorError> {
        if !self.config.features.enabled(Feature::Goals) {
            return Err(invalid_request("goals feature is disabled"));
        }

        let thread_id = parse_thread_id_for_request(params.thread_id.as_str())?;
        let state_db = self
            .state_db_for_materialized_thread(thread_id, GoalAccess::Read)
            .await?;
        let goal = state_db
            .thread_goals()
            .get_thread_goal(thread_id)
            .await
            .map_err(|err| internal_error(format!("failed to read thread goal: {err}")))?;
        let revision = goal.as_ref().map(api_thread_goal_revision_from_state);
        Ok(ThreadGoalGetResponse {
            goal: goal.map(api_thread_goal_from_state),
            revision,
        })
    }

    async fn thread_goal_clear_inner(
        &self,
        request_id: ConnectionRequestId,
        params: ThreadGoalClearParams,
    ) -> Result<(), JSONRPCErrorError> {
        if !self.config.features.enabled(Feature::Goals) {
            return Err(invalid_request("goals feature is disabled"));
        }

        let thread_id = parse_thread_id_for_request(params.thread_id.as_str())?;
        let _goal_resume_guard = self.thread_state_manager.lock_goal_resume(thread_id).await;
        let state_db = self
            .state_db_for_materialized_thread(thread_id, GoalAccess::Mutate)
            .await?;
        self.reconcile_thread_goal_rollout(thread_id, &state_db)
            .await?;

        let listener_command_tx = {
            let thread_state = self.thread_state_manager.thread_state(thread_id).await;
            let thread_state = thread_state.lock().await;
            thread_state.listener_command_tx()
        };
        let cleared = self
            .goal_service
            .clear_thread_goal(
                &state_db,
                thread_id,
                Box::pin(async {
                    if params.origin == Some(ThreadGoalMutationOrigin::User) {
                        self.record_user_goal_update(thread_id, UserGoalUpdate::Clear)
                            .await?;
                    }
                    Ok(())
                }),
            )
            .await
            .map_err(goal_service_error)?;

        self.outgoing
            .send_response(request_id, ThreadGoalClearResponse { cleared })
            .await;
        if cleared {
            self.emit_thread_goal_cleared_ordered(thread_id, listener_command_tx)
                .await;
        }
        Ok(())
    }

    async fn state_db_for_materialized_thread(
        &self,
        thread_id: ThreadId,
        access: GoalAccess,
    ) -> Result<StateDbHandle, JSONRPCErrorError> {
        if let Ok(thread) = self.thread_manager.get_thread(thread_id).await {
            if matches!(access, GoalAccess::Mutate) {
                ensure_direct_input_allowed(thread.as_ref()).await?;
            }
            if thread.rollout_path().is_none() {
                return Err(invalid_request(format!(
                    "ephemeral thread does not support goals: {thread_id}"
                )));
            }
            if let Some(state_db) = thread.state_db() {
                return Ok(state_db);
            }
        } else {
            let rollout_path = codex_rollout::find_thread_path_by_id_str(
                &self.config.codex_home,
                &thread_id.to_string(),
                self.state_db.as_deref(),
            )
            .await
            .map_err(|err| {
                internal_error(format!("failed to locate thread id {thread_id}: {err}"))
            })?
            .ok_or_else(|| invalid_request(format!("thread not found: {thread_id}")))?;
            if matches!(access, GoalAccess::Mutate) {
                let session_meta = codex_rollout::read_session_meta_line(&rollout_path)
                    .await
                    .map_err(|err| {
                        internal_error(format!("failed to read thread ownership: {err}"))
                    })?;
                if session_meta.meta.id != thread_id {
                    return Err(invalid_request(
                        "thread metadata does not match requested id",
                    ));
                }
                if matches!(
                    session_meta.meta.source,
                    SessionSource::SubAgent(SubAgentSource::ThreadSpawn { .. })
                ) {
                    // Match resume's latest version metadata, including legacy TurnContext
                    // fallback, rather than trusting only the initial session header.
                    let history = RolloutRecorder::get_rollout_history(&rollout_path)
                        .await
                        .map_err(|err| {
                            internal_error(format!("failed to read thread ownership: {err}"))
                        })?;
                    if !can_accept_direct_input(
                        history.get_multi_agent_version(),
                        &session_meta.meta.source,
                    ) {
                        return Err(invalid_request(
                            DIRECT_INPUT_TO_MULTI_AGENT_V2_SUBAGENT_ERROR,
                        ));
                    }
                }
            }
        }

        self.state_db
            .clone()
            .ok_or_else(|| internal_error("sqlite state db unavailable for thread goals"))
    }

    async fn reconcile_thread_goal_rollout(
        &self,
        thread_id: ThreadId,
        state_db: &StateDbHandle,
    ) -> Result<(), JSONRPCErrorError> {
        let running_thread = self.thread_manager.get_thread(thread_id).await.ok();
        let rollout_path = match running_thread.as_ref() {
            Some(thread) => thread.rollout_path().ok_or_else(|| {
                invalid_request(format!(
                    "ephemeral thread does not support goals: {thread_id}"
                ))
            })?,
            None => codex_rollout::find_thread_path_by_id_str(
                &self.config.codex_home,
                &thread_id.to_string(),
                self.state_db.as_deref(),
            )
            .await
            .map_err(|err| {
                internal_error(format!("failed to locate thread id {thread_id}: {err}"))
            })?
            .ok_or_else(|| invalid_request(format!("thread not found: {thread_id}")))?,
        };

        if let Ok(Some(metadata)) = state_db.get_thread(thread_id).await
            && codex_rollout::plain_rollout_path(metadata.rollout_path.as_path())
                == codex_rollout::plain_rollout_path(rollout_path.as_path())
            && let Some(existing_path) =
                codex_rollout::existing_rollout_path(metadata.rollout_path.as_path()).await
            && codex_rollout::read_session_meta_line(existing_path.as_path())
                .await
                .is_ok_and(|session_meta| session_meta.meta.id == thread_id)
        {
            return Ok(());
        }

        reconcile_rollout(
            Some(state_db),
            rollout_path.as_path(),
            self.config.model_provider_id.as_str(),
            /*builder*/ None,
            &[],
            /*archived_only*/ None,
            /*new_thread_memory_mode*/ None,
        )
        .await;
        Ok(())
    }

    pub(crate) async fn emit_thread_goal_snapshot(&self, thread_id: ThreadId) {
        let state_db = match self
            .state_db_for_materialized_thread(thread_id, GoalAccess::Read)
            .await
        {
            Ok(state_db) => state_db,
            Err(err) => {
                warn!(
                    "failed to open state db before emitting thread goal resume snapshot for {thread_id}: {}",
                    err.message
                );
                return;
            }
        };
        let listener_command_tx = {
            let thread_state = self.thread_state_manager.thread_state(thread_id).await;
            let thread_state = thread_state.lock().await;
            thread_state.listener_command_tx()
        };
        if let Some(listener_command_tx) = listener_command_tx {
            let command = crate::thread_state::ThreadListenerCommand::EmitThreadGoalSnapshot {
                state_db: state_db.clone(),
            };
            if listener_command_tx.send(command).is_ok() {
                return;
            }
            warn!(
                "failed to enqueue thread goal snapshot for {thread_id}: listener command channel is closed"
            );
        }
        send_thread_goal_snapshot_notification(&self.outgoing, thread_id, &state_db).await;
    }

    async fn emit_thread_goal_updated_ordered(
        &self,
        thread_id: ThreadId,
        goal: ThreadGoal,
        listener_command_tx: Option<tokio::sync::mpsc::UnboundedSender<ThreadListenerCommand>>,
    ) {
        if let Some(listener_command_tx) = listener_command_tx {
            let command = crate::thread_state::ThreadListenerCommand::EmitThreadGoalUpdated {
                turn_id: None,
                goal: goal.clone(),
            };
            if listener_command_tx.send(command).is_ok() {
                return;
            }
            warn!(
                "failed to enqueue thread goal update for {thread_id}: listener command channel is closed"
            );
        }
        self.outgoing
            .send_server_notification(ServerNotification::ThreadGoalUpdated(
                ThreadGoalUpdatedNotification {
                    thread_id: thread_id.to_string(),
                    turn_id: None,
                    goal,
                },
            ))
            .await;
    }

    async fn emit_thread_goal_cleared_ordered(
        &self,
        thread_id: ThreadId,
        listener_command_tx: Option<tokio::sync::mpsc::UnboundedSender<ThreadListenerCommand>>,
    ) {
        if let Some(listener_command_tx) = listener_command_tx {
            let command = crate::thread_state::ThreadListenerCommand::EmitThreadGoalCleared;
            if listener_command_tx.send(command).is_ok() {
                return;
            }
            warn!(
                "failed to enqueue thread goal clear for {thread_id}: listener command channel is closed"
            );
        }
        self.outgoing
            .send_server_notification(ServerNotification::ThreadGoalCleared(
                ThreadGoalClearedNotification {
                    thread_id: thread_id.to_string(),
                },
            ))
            .await;
    }
}

const MAX_SAFE_GOAL_REVISION: i64 = 9_007_199_254_740_991;

fn stale_goal_revision() -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: -32009,
        message: "stale Goal revision".to_string(),
        data: None,
    }
}

fn validate_goal_predecessor(revision: &ThreadGoalRevision) -> Result<(), JSONRPCErrorError> {
    if !uuid::Uuid::parse_str(&revision.goal_id).is_ok_and(|id| id.to_string() == revision.goal_id)
        || !(0..MAX_SAFE_GOAL_REVISION).contains(&revision.mission_revision)
        || !(0..MAX_SAFE_GOAL_REVISION).contains(&revision.lifecycle_revision)
    {
        return Err(invalid_params("invalid Goal revision precondition"));
    }
    Ok(())
}

fn validate_goal_document_content(content: &str) -> Result<(), JSONRPCErrorError> {
    if content.trim().is_empty() || content.len() as u64 > MAX_GOAL_DOCUMENT_BYTES {
        return Err(invalid_params(
            "Goal document must be nonblank and at most 1 MiB",
        ));
    }
    Ok(())
}

async fn stage_managed_goal_document(
    home: &std::path::Path,
    thread_id: ThreadId,
    mission_revision: i64,
    content: String,
) -> Result<codex_state::ThreadGoalDocument, JSONRPCErrorError> {
    use std::io::Write;

    let owned_home = home.to_path_buf();
    let metadata = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        let sha256 = format!("{:x}", Sha256::digest(content.as_bytes()));
        let home = owned_home.canonicalize()?;
        let mut directory = home.clone();
        for component in ["managed-goals".to_string(), thread_id.to_string()] {
            directory.push(component);
            match std::fs::create_dir(&directory) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
            if !std::fs::symlink_metadata(&directory)?.is_dir()
                || directory.canonicalize()? != directory
            {
                return Err(std::io::Error::other(
                    "managed Goal directory is redirected",
                ));
            }
        }
        let filename = format!("mission-{mission_revision}-{sha256}.md");
        let path = directory.join(&filename);
        let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
        temporary.write_all(content.as_bytes())?;
        temporary.as_file().sync_all()?;
        // Another request may have staged these exact bytes. Never overwrite
        // or delete that shared immutable path, including on stale CAS.
        match temporary.persist_noclobber(path) {
            Ok(_) => {}
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.error),
        }
        #[cfg(unix)]
        std::fs::File::open(&directory)?.sync_all()?;
        Ok(codex_state::ThreadGoalDocument {
            thread_id,
            mission_revision,
            path: std::path::PathBuf::from("managed-goals")
                .join(thread_id.to_string())
                .join(filename)
                .to_string_lossy()
                .into_owned(),
            sha256,
            byte_length: content.len() as i64,
            updated_at: chrono::Utc::now(),
        })
    })
    .await
    .map_err(|err| internal_error(format!("failed to stage Goal document: {err}")))?
    .map_err(|err| internal_error(format!("failed to stage Goal document: {err}")))?;
    read_managed_goal_document(home, &metadata)
        .await
        .map_err(internal_error)?;
    Ok(metadata)
}

fn api_thread_goal_revision_from_state(goal: &codex_state::ThreadGoal) -> ThreadGoalRevision {
    ThreadGoalRevision {
        goal_id: goal.goal_id.clone(),
        status: api_thread_goal_status_from_state(goal.status),
        mission_revision: goal.mission_revision,
        lifecycle_revision: goal.lifecycle_revision,
    }
}

pub(super) fn api_thread_goal_from_state(goal: codex_state::ThreadGoal) -> ThreadGoal {
    ThreadGoal {
        thread_id: goal.thread_id.to_string(),
        objective: goal.objective,
        status: api_thread_goal_status_from_state(goal.status),
        token_budget: goal.token_budget,
        tokens_used: goal.tokens_used,
        time_used_seconds: goal.time_used_seconds,
        created_at: goal.created_at.timestamp(),
        updated_at: goal.updated_at.timestamp(),
    }
}

fn api_thread_goal_status_from_state(status: codex_state::ThreadGoalStatus) -> ThreadGoalStatus {
    match status {
        codex_state::ThreadGoalStatus::Active => ThreadGoalStatus::Active,
        codex_state::ThreadGoalStatus::Paused => ThreadGoalStatus::Paused,
        codex_state::ThreadGoalStatus::Blocked => ThreadGoalStatus::Blocked,
        codex_state::ThreadGoalStatus::UsageLimited => ThreadGoalStatus::UsageLimited,
        codex_state::ThreadGoalStatus::BudgetLimited => ThreadGoalStatus::BudgetLimited,
        codex_state::ThreadGoalStatus::Complete => ThreadGoalStatus::Complete,
    }
}

fn goal_service_error(err: GoalServiceError) -> JSONRPCErrorError {
    match err {
        GoalServiceError::InvalidRequest(message) => invalid_request(message),
        GoalServiceError::Internal(message) => internal_error(message),
    }
}

fn parse_thread_id_for_request(thread_id: &str) -> Result<ThreadId, JSONRPCErrorError> {
    ThreadId::from_string(thread_id)
        .map_err(|err| invalid_request(format!("invalid thread id: {err}")))
}
