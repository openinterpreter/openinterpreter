use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::Utc;
use codex_core::StartIfIdleSubmission;
use codex_core::ThreadManager;
use codex_core::TurnInput;
use codex_core::TurnInputRequest;
use codex_core::TurnStartOptions;
use codex_protocol::ThreadId;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::ThreadGoal;
use sha2::Digest;
use sha2::Sha256;
use tokio::fs;

use crate::accounting::BudgetLimitedGoalDisposition;
use crate::accounting::GoalAccountingState;
use crate::analytics::GoalAnalytics;
use crate::analytics::GoalEventAttribution;
use crate::events::GoalEventEmitter;
use crate::metrics::GoalMetrics;
use crate::steering::continuation_steering_item;
use crate::steering::objective_updated_steering_item;
use crate::tool::protocol_goal_from_state;
use tokio::sync::Semaphore;
use tokio::sync::SemaphorePermit;

const MANAGED_GOAL_POINTER_PREFIX: &str = "managed Goal document: ";

#[derive(Clone)]
pub struct GoalRuntimeHandle {
    inner: Arc<GoalRuntimeInner>,
}

pub(crate) struct GoalRuntimeConfig {
    pub(crate) analytics: GoalAnalytics,
    pub(crate) enabled: bool,
    pub(crate) tools_available_for_thread: bool,
    pub(crate) tools_visible_for_thread: bool,
    pub(crate) root_accounting_state: Option<Arc<GoalAccountingState>>,
}

pub(crate) enum ActiveGoalStopReason {
    TurnError,
    UsageLimit,
    ExecutionUnavailable { expected_goal_id: String },
    EmptyResponse,
}

const MAX_OVERLOAD_RETRIES: i64 = 5;

struct GoalRuntimeInner {
    thread_id: ThreadId,
    state_dbs: Arc<codex_state::StateRuntime>,
    analytics: GoalAnalytics,
    event_emitter: GoalEventEmitter,
    metrics: GoalMetrics,
    thread_manager: Weak<ThreadManager>,
    accounting_state: Arc<GoalAccountingState>,
    root_accounting_state: Option<Arc<GoalAccountingState>>,
    enabled: AtomicBool,
    tools_available_for_thread: bool,
    tools_visible_for_thread: bool,
    goal_state_lock: Semaphore,
    overload_timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

pub(crate) struct AccountedGoalProgress {
    pub(crate) goal: ThreadGoal,
    pub(crate) goal_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviousGoalSnapshot {
    pub goal_id: String,
    pub status: codex_state::ThreadGoalStatus,
    pub objective: String,
}

impl From<&codex_state::ThreadGoal> for PreviousGoalSnapshot {
    fn from(goal: &codex_state::ThreadGoal) -> Self {
        Self {
            goal_id: goal.goal_id.clone(),
            status: goal.status,
            objective: goal.objective.clone(),
        }
    }
}

impl std::fmt::Debug for GoalRuntimeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoalRuntimeHandle").finish_non_exhaustive()
    }
}

impl GoalRuntimeHandle {
    pub(crate) fn new(
        thread_id: ThreadId,
        state_dbs: Arc<codex_state::StateRuntime>,
        event_emitter: GoalEventEmitter,
        metrics: GoalMetrics,
        thread_manager: Weak<ThreadManager>,
        accounting_state: Arc<GoalAccountingState>,
        config: GoalRuntimeConfig,
    ) -> Self {
        Self {
            inner: Arc::new(GoalRuntimeInner {
                thread_id,
                state_dbs,
                analytics: config.analytics,
                event_emitter,
                metrics,
                thread_manager,
                accounting_state,
                root_accounting_state: config.root_accounting_state,
                enabled: AtomicBool::new(config.enabled),
                tools_available_for_thread: config.tools_available_for_thread,
                tools_visible_for_thread: config.tools_visible_for_thread,
                goal_state_lock: Semaphore::new(/*permits*/ 1),
                overload_timer: Mutex::new(None),
            }),
        }
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.inner.enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            self.cancel_overload_timer();
        }
    }

    fn cancel_overload_timer(&self) {
        if let Some(timer) = self
            .inner
            .overload_timer
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        {
            timer.abort();
        }
    }

    pub(crate) fn stop_overload_timer(&self) {
        self.cancel_overload_timer();
    }

    fn arm_overload_timer(&self, retry: &codex_state::GoalOverloadRetry) {
        self.cancel_overload_timer();
        let delay = (retry.due_at - Utc::now())
            .to_std()
            .unwrap_or(Duration::ZERO);
        let weak = Arc::downgrade(&self.inner);
        let expected = retry.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(inner) = weak.upgrade() else { return };
            let runtime = GoalRuntimeHandle { inner };
            let current = runtime
                .inner
                .state_dbs
                .thread_goals()
                .get_thread_goal_overload_retry(runtime.thread_id())
                .await;
            if matches!(current, Ok(Some(retry)) if retry == expected) {
                if let Err(err) = runtime.continue_if_idle().await {
                    tracing::warn!(thread_id = %runtime.thread_id(), %err, "overload retry was not admitted");
                }
            }
        });
        *self
            .inner
            .overload_timer
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(timer);
    }

    /// Error callback owns the old turn; persist first, then let the existing
    /// idle admission submit a fresh Goal continuation (never the old turn).
    pub(crate) async fn schedule_overload_retry_for_turn(
        &self,
        turn_id: &str,
    ) -> Result<bool, String> {
        if !self.tools_available() {
            return Ok(false);
        }
        let _permit = self.goal_state_permit().await?;
        let Some((expected_goal_id, expected_mission, expected_lifecycle)) =
            self.inner.accounting_state.overload_retry_goal(turn_id)
        else {
            return Ok(false);
        };
        self.account_active_goal_progress(
            turn_id,
            &format!("{turn_id}:overload-progress"),
            codex_state::GoalAccountingMode::ActiveOnly,
            BudgetLimitedGoalDisposition::ClearActive,
        )
        .await?;
        let store = self.inner.state_dbs.thread_goals();
        let Some(goal) = store
            .get_thread_goal(self.thread_id())
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(false);
        };
        if goal.status != codex_state::ThreadGoalStatus::Active || goal.goal_id != expected_goal_id
        {
            return Ok(false);
        }
        if goal.mission_revision != expected_mission
            || goal.lifecycle_revision != expected_lifecycle
        {
            // A newer Goal version superseded this failed turn. Do not block
            // the newer version, and do not admit a retry for its old prompt.
            return Ok(true);
        }
        let previous = store
            .get_thread_goal_overload_retry(self.thread_id())
            .await
            .map_err(|e| e.to_string())?;
        if let Some(previous) = previous.as_ref()
            && previous.failed_turn_id == turn_id
        {
            self.arm_overload_timer(previous);
            return Ok(true);
        }
        let attempt = previous.as_ref().map_or(1, |old| old.attempt_count + 1);
        if attempt > MAX_OVERLOAD_RETRIES {
            return Ok(false);
        }
        let delay_seconds = 2_i64.pow(attempt as u32).min(32);
        let retry = codex_state::GoalOverloadRetry {
            thread_id: self.thread_id(),
            goal_id: goal.goal_id,
            mission_revision: goal.mission_revision,
            lifecycle_revision: goal.lifecycle_revision,
            failed_turn_id: turn_id.to_owned(),
            attempt_count: attempt,
            due_at: Utc::now() + chrono::Duration::seconds(delay_seconds),
        };
        if !store
            .schedule_thread_goal_overload_retry(&retry, previous.as_ref())
            .await
            .map_err(|e| e.to_string())?
        {
            if let Some(current) = store
                .get_thread_goal_overload_retry(self.thread_id())
                .await
                .map_err(|e| e.to_string())?
            {
                // Another exact-version writer won; use the durable winner.
                self.arm_overload_timer(&current);
                return Ok(true);
            }
            let current_goal = store
                .get_thread_goal(self.thread_id())
                .await
                .map_err(|e| e.to_string())?;
            if current_goal.as_ref().is_some_and(|current| {
                current.goal_id != expected_goal_id
                    || current.mission_revision != expected_mission
                    || current.lifecycle_revision != expected_lifecycle
                    || current.status != codex_state::ThreadGoalStatus::Active
            }) {
                return Ok(true);
            }
            return Ok(false);
        }
        // Read back the millisecond-normalized persisted snapshot for timer CAS.
        if let Some(persisted) = store
            .get_thread_goal_overload_retry(self.thread_id())
            .await
            .map_err(|e| e.to_string())?
        {
            self.arm_overload_timer(&persisted);
        }
        Ok(true)
    }

    pub(crate) async fn clear_overload_retry_after_success(
        &self,
        turn_id: &str,
    ) -> Result<(), String> {
        let store = self.inner.state_dbs.thread_goals();
        if let Some(retry) = store
            .get_thread_goal_overload_retry(self.thread_id())
            .await
            .map_err(|e| e.to_string())?
            && retry.failed_turn_id != turn_id
        {
            store
                .clear_thread_goal_overload_retry(&retry)
                .await
                .map_err(|e| e.to_string())?;
            self.cancel_overload_timer();
        }
        Ok(())
    }

    /// A host abort is not another overload. Disarm the old failed-turn timer
    /// so a cancellation cannot be mistaken for an authorized retry attempt.
    pub(crate) async fn disarm_overload_retry_after_abort(&self) -> Result<(), String> {
        let store = self.inner.state_dbs.thread_goals();
        if let Some(retry) = store
            .get_thread_goal_overload_retry(self.thread_id())
            .await
            .map_err(|err| err.to_string())?
        {
            store
                .clear_thread_goal_overload_retry(&retry)
                .await
                .map_err(|err| err.to_string())?;
        }
        self.cancel_overload_timer();
        Ok(())
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Relaxed)
    }

    pub(crate) fn tools_visible(&self) -> bool {
        self.is_enabled() && self.inner.tools_visible_for_thread
    }

    pub(crate) fn tools_available(&self) -> bool {
        self.is_enabled() && self.inner.tools_available_for_thread
    }

    pub(crate) fn thread_id(&self) -> ThreadId {
        self.inner.thread_id
    }

    pub(crate) fn accounting_state(&self) -> Arc<GoalAccountingState> {
        Arc::clone(&self.inner.accounting_state)
    }

    pub(crate) fn current_turn_id(&self) -> Option<String> {
        self.inner.accounting_state.current_turn_id()
    }

    pub(crate) fn root_accounting_state(&self) -> Option<Arc<GoalAccountingState>> {
        self.inner.root_accounting_state.clone()
    }

    pub(crate) async fn clear_pending_turn_start_options(&self) {
        let Some(thread_manager) = self.inner.thread_manager.upgrade() else {
            return;
        };
        let Ok(thread) = thread_manager.get_thread(self.inner.thread_id).await else {
            return;
        };
        thread.thread_extension_data().remove::<TurnStartOptions>();
    }

    pub(crate) async fn goal_state_permit(&self) -> Result<SemaphorePermit<'_>, String> {
        self.inner
            .goal_state_lock
            .acquire()
            .await
            .map_err(|err| err.to_string())
    }

    pub async fn prepare_external_goal_mutation(&self) -> Result<(), String> {
        if !self.is_enabled() {
            return Ok(());
        }
        // Invalidate the old turn before the persisted objective/status changes.
        self.inner.accounting_state.reset_empty_responses();

        if let Some(turn_id) = self.inner.accounting_state.current_turn_id() {
            self.account_active_goal_progress(
                turn_id.as_str(),
                &format!("{turn_id}:external-goal-mutation"),
                codex_state::GoalAccountingMode::ActiveOnly,
                BudgetLimitedGoalDisposition::ClearActive,
            )
            .await?;
            return Ok(());
        }

        self.account_idle_goal_progress(
            &format!("{}:external-goal-mutation", self.inner.thread_id),
            codex_state::GoalAccountingMode::ActiveOnly,
            BudgetLimitedGoalDisposition::ClearActive,
        )
        .await?;
        Ok(())
    }

    pub async fn apply_external_goal_set(
        &self,
        goal: codex_state::ThreadGoal,
        previous_goal: Option<PreviousGoalSnapshot>,
    ) -> Result<(), String> {
        if !self.is_enabled() {
            return Ok(());
        }

        self.inner.accounting_state.reset_empty_responses();
        let replaced_existing_goal = previous_goal
            .as_ref()
            .is_some_and(|previous_goal| previous_goal.goal_id != goal.goal_id);
        if previous_goal.is_none() || replaced_existing_goal {
            self.inner.metrics.record_created();
            self.inner
                .analytics
                .created(&goal, GoalEventAttribution::NoTurn);
        }
        let previous_status = previous_goal
            .as_ref()
            .and_then(|previous_goal| (!replaced_existing_goal).then_some(previous_goal.status));
        self.inner
            .metrics
            .record_resumed_if_status_changed(previous_status, goal.status);
        self.inner
            .metrics
            .record_terminal_if_status_changed(previous_status, &goal);
        self.inner
            .analytics
            .status_changed(&goal, previous_status, GoalEventAttribution::NoTurn);
        let objective_changed = previous_goal.as_ref().is_some_and(|previous_goal| {
            !replaced_existing_goal && previous_goal.objective != goal.objective
        });
        match goal.status {
            codex_state::ThreadGoalStatus::Active => {
                if self.inner.accounting_state.current_turn_id().is_some() {
                    let _ = self
                        .inner
                        .accounting_state
                        .mark_current_turn_goal_active(goal.goal_id.clone());
                } else {
                    self.inner
                        .accounting_state
                        .mark_idle_goal_active(goal.goal_id.clone());
                }
                if objective_changed {
                    match self.goal_for_prompt(&goal).await {
                        Ok(goal) => {
                            let item = objective_updated_steering_item(&goal);
                            self.inject_active_turn_steering(item).await;
                        }
                        Err(err) => {
                            tracing::warn!(
                                thread_id = %self.inner.thread_id,
                                %err,
                                "skipping managed Goal objective steering"
                            );
                        }
                    }
                }
                self.continue_if_idle().await?;
            }
            codex_state::ThreadGoalStatus::BudgetLimited => {
                if self.inner.accounting_state.current_turn_id().is_none() {
                    self.inner.accounting_state.clear_active_goal();
                }
            }
            codex_state::ThreadGoalStatus::Paused
            | codex_state::ThreadGoalStatus::Blocked
            | codex_state::ThreadGoalStatus::UsageLimited
            | codex_state::ThreadGoalStatus::Complete => {
                self.inner.accounting_state.clear_active_goal();
            }
        }
        Ok(())
    }

    pub async fn apply_external_goal_clear(
        &self,
        goal: codex_state::ThreadGoal,
    ) -> Result<(), String> {
        if !self.is_enabled() {
            return Ok(());
        }

        self.inner.analytics.cleared(&goal);
        self.inner.accounting_state.clear_active_goal();
        Ok(())
    }

    pub async fn usage_limit_active_goal_for_turn(&self, turn_id: &str) -> Result<(), String> {
        self.stop_active_goal_for_turn(turn_id, ActiveGoalStopReason::UsageLimit)
            .await
    }

    /// Accounts the ending turn and stops its active goal after an error or repeated empty output.
    pub(crate) async fn stop_active_goal_for_turn(
        &self,
        turn_id: &str,
        reason: ActiveGoalStopReason,
    ) -> Result<(), String> {
        if !self.is_enabled() {
            return Ok(());
        }

        // Hold this through accounting and the status update so external goal
        // mutations and idle continuation cannot interleave between them.
        let _goal_state_permit = self.goal_state_permit().await?;
        let Some(accounting_goal_id) = self
            .inner
            .accounting_state
            .current_active_goal_id_for_turn(turn_id)
        else {
            return Ok(());
        };
        if let ActiveGoalStopReason::ExecutionUnavailable { expected_goal_id } = &reason
            && accounting_goal_id != *expected_goal_id
        {
            return Ok(());
        }

        let (event_name, status, expected_goal_id) = match reason {
            ActiveGoalStopReason::TurnError => {
                ("turn-error", codex_state::ThreadGoalStatus::Blocked, None)
            }
            ActiveGoalStopReason::UsageLimit => (
                "usage-limit",
                codex_state::ThreadGoalStatus::UsageLimited,
                None,
            ),
            ActiveGoalStopReason::EmptyResponse => {
                let Some(expected_goal_id) =
                    self.inner.accounting_state.empty_response_goal(turn_id)
                else {
                    return Ok(());
                };
                if accounting_goal_id != expected_goal_id {
                    return Ok(());
                }
                (
                    "empty-response",
                    codex_state::ThreadGoalStatus::Blocked,
                    Some(expected_goal_id),
                )
            }
            ActiveGoalStopReason::ExecutionUnavailable { expected_goal_id } => (
                "execution-unavailable",
                codex_state::ThreadGoalStatus::Blocked,
                Some(expected_goal_id),
            ),
        };
        self.account_active_goal_progress(
            turn_id,
            &format!("{turn_id}:{event_name}-progress"),
            codex_state::GoalAccountingMode::ActiveOnly,
            BudgetLimitedGoalDisposition::ClearActive,
        )
        .await?;

        let Some(active_goal) = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal(self.thread_id())
            .await
            .map_err(|err| err.to_string())?
        else {
            self.inner.accounting_state.clear_active_goal();
            return Ok(());
        };
        if expected_goal_id
            .as_ref()
            .is_some_and(|expected_goal_id| active_goal.goal_id != *expected_goal_id)
        {
            return Ok(());
        }
        let can_stop = active_goal.status == codex_state::ThreadGoalStatus::Active
            || (active_goal.status == codex_state::ThreadGoalStatus::BudgetLimited
                && status == codex_state::ThreadGoalStatus::UsageLimited);
        if !can_stop {
            self.inner.accounting_state.clear_active_goal();
            return Ok(());
        }
        let previous_status = Some(active_goal.status);
        let Some(goal) = self
            .inner
            .state_dbs
            .thread_goals()
            .update_thread_goal(
                self.thread_id(),
                codex_state::GoalUpdate {
                    objective: None,
                    status: Some(status),
                    token_budget: None,
                    expected_goal_id: Some(active_goal.goal_id),
                },
            )
            .await
            .map_err(|err| err.to_string())?
        else {
            return Ok(());
        };
        self.inner
            .metrics
            .record_terminal_if_status_changed(previous_status, &goal);
        self.inner.analytics.status_changed(
            &goal,
            previous_status,
            GoalEventAttribution::Turn(turn_id),
        );
        self.inner.accounting_state.clear_active_goal();
        let goal_id = goal.goal_id.clone();
        let goal = protocol_goal_from_state(goal);
        self.inner.event_emitter.thread_goal_updated(
            format!("{turn_id}:{event_name}"),
            Some(turn_id.to_string()),
            goal_id,
            goal,
        );
        Ok(())
    }

    pub async fn restore_after_resume(&self) -> Result<(), String> {
        if !self.is_enabled() {
            return Ok(());
        }

        let goal = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal(self.thread_id())
            .await
            .map_err(|err| err.to_string())?;
        match goal {
            Some(goal) if goal.status == codex_state::ThreadGoalStatus::Active => {
                self.goal_for_prompt(&goal).await?;
                self.inner
                    .accounting_state
                    .mark_idle_goal_active(goal.goal_id);
                self.inner.metrics.record_resumed();
                if let Some(retry) = self
                    .inner
                    .state_dbs
                    .thread_goals()
                    .get_thread_goal_overload_retry(self.thread_id())
                    .await
                    .map_err(|err| err.to_string())?
                {
                    self.arm_overload_timer(&retry);
                }
            }
            Some(_) | None => self.inner.accounting_state.clear_active_goal(),
        }
        Ok(())
    }

    pub(crate) async fn continue_if_idle(&self) -> Result<(), String> {
        if !self.tools_available() {
            self.inner.accounting_state.clear_active_goal();
            return Ok(());
        }
        // Hold this through the read/start window so external set/clear cannot
        // change the goal after we read it but before the continuation launches.
        let _goal_state_permit = self.goal_state_permit().await?;

        if let Some(retry) = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal_overload_retry(self.thread_id())
            .await
            .map_err(|err| err.to_string())?
            && retry.due_at > Utc::now()
        {
            return Ok(());
        }

        if self
            .inner
            .state_dbs
            .thread_goals()
            .has_thread_goal_continuation_deferral(self.thread_id())
            .await
            .map_err(|err| err.to_string())?
        {
            return Ok(());
        }

        let Some(thread_manager) = self.inner.thread_manager.upgrade() else {
            tracing::debug!("skipping goal continuation because thread manager is unavailable");
            return Ok(());
        };
        let Ok(thread) = thread_manager.get_thread(self.inner.thread_id).await else {
            tracing::debug!("skipping goal continuation because live thread is unavailable");
            return Ok(());
        };

        let Some(goal) = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal(self.thread_id())
            .await
            .map_err(|err| err.to_string())?
        else {
            self.inner.accounting_state.clear_active_goal();
            return Ok(());
        };
        if goal.status != codex_state::ThreadGoalStatus::Active {
            self.inner.accounting_state.clear_active_goal();
            return Ok(());
        }
        let start_options = thread
            .thread_extension_data()
            .get::<TurnStartOptions>()
            .map(|options| options.as_ref().clone())
            .unwrap_or_default();
        let prompt_goal = self.goal_for_prompt(&goal).await?;
        let item =
            continuation_steering_item(&prompt_goal, thread.config().await.update_plan_enabled);

        match thread
            .start_turn_if_idle(
                TurnInputRequest::new(TurnInput::ResponseItem(item)).on_start(TurnStartOptions {
                    turn_trigger: Some("goal".to_string()),
                    ..start_options
                }),
            )
            .await
        {
            Ok(StartIfIdleSubmission::Started { turn_id }) => {
                // Turn-stop evaluation takes the same permit, so even a fast response
                // cannot finish before this host-admitted continuation is identified.
                self.inner.accounting_state.mark_goal_continuation(turn_id);
            }
            Ok(StartIfIdleSubmission::NotSubmitted { reason }) => {
                tracing::debug!(
                    ?reason,
                    "skipping goal continuation because automatic idle work was rejected"
                );
            }
            Err(error) => {
                tracing::debug!(
                    %error,
                    "skipping goal continuation because turn input submission failed"
                );
            }
        }

        let current_turn_is_goal_active = self
            .inner
            .accounting_state
            .current_turn_id()
            .is_some_and(|turn_id| {
                self.inner
                    .accounting_state
                    .current_active_goal_id_for_turn(turn_id.as_str())
                    .is_some()
            });
        if !current_turn_is_goal_active {
            self.inner
                .accounting_state
                .reset_idle_progress_baseline_and_clear_active_goal();
        }
        Ok(())
    }

    pub(crate) async fn inject_active_turn_steering(&self, item: ResponseItem) {
        let Some(thread_manager) = self.inner.thread_manager.upgrade() else {
            tracing::debug!("skipping goal steering because thread manager is unavailable");
            return;
        };
        let Ok(thread) = thread_manager.get_thread(self.inner.thread_id).await else {
            tracing::debug!("skipping goal steering because live thread is unavailable");
            return;
        };
        if thread.inject_if_running(vec![item]).await.is_err() {
            tracing::debug!("skipping goal steering because no turn is active");
        }
    }

    /// Validates a managed document without mutating the turn.  A Goal created
    /// through the legacy text API has no managed-document row and remains
    /// governed by its existing objective; once a managed row exists, any
    /// missing, drifted, or unverifiable bytes are a typed admission failure.
    pub(crate) async fn validate_managed_goal_document_for_turn(&self) -> Result<(), String> {
        let Ok(Some(goal)) = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal(self.thread_id())
            .await
        else {
            return Ok(());
        };
        if goal.status != codex_state::ThreadGoalStatus::Active {
            return Ok(());
        }
        let Ok(Some(_)) = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal_document(self.thread_id())
            .await
        else {
            if goal.objective.starts_with(MANAGED_GOAL_POINTER_PREFIX) {
                return Err("managed Goal document metadata is missing".to_string());
            }
            return Ok(());
        };
        self.goal_for_prompt(&goal).await.map(|_| ())
    }

    pub(crate) async fn inject_managed_goal_document_for_active_turn(&self) -> Result<(), String> {
        let Ok(Some(goal)) = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal(self.thread_id())
            .await
        else {
            return Ok(());
        };
        if goal.status != codex_state::ThreadGoalStatus::Active {
            return Ok(());
        }
        let Ok(Some(_)) = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal_document(self.thread_id())
            .await
        else {
            if goal.objective.starts_with(MANAGED_GOAL_POINTER_PREFIX) {
                return Err("managed Goal document metadata is missing".to_string());
            }
            return Ok(());
        };
        let goal = self.goal_for_prompt(&goal).await?;
        self.inject_active_turn_steering(objective_updated_steering_item(&goal))
            .await;
        Ok(())
    }

    pub(crate) async fn account_active_goal_progress(
        &self,
        turn_id: &str,
        event_id: &str,
        mode: codex_state::GoalAccountingMode,
        budget_limited_goal_disposition: BudgetLimitedGoalDisposition,
    ) -> Result<Option<AccountedGoalProgress>, String> {
        let accounting = self.accounting_state();
        let _accounting_permit = accounting
            .progress_accounting_permit()
            .await
            .map_err(|err| err.to_string())?;
        let Some(snapshot) = accounting.progress_snapshot(turn_id) else {
            return Ok(None);
        };
        let previous_status = self
            .current_goal_status_for_metrics(Some(snapshot.expected_goal_id.as_str()))
            .await?;
        let outcome = self
            .inner
            .state_dbs
            .thread_goals()
            .account_thread_goal_usage(
                self.thread_id(),
                snapshot.time_delta_seconds,
                snapshot.token_delta,
                mode,
                Some(snapshot.expected_goal_id.as_str()),
            )
            .await
            .map_err(|err| err.to_string())?;
        Ok(match outcome {
            codex_state::GoalAccountingOutcome::Updated(goal) => {
                let goal_id = goal.goal_id.clone();
                self.inner
                    .metrics
                    .record_terminal_if_status_changed(previous_status, &goal);
                self.inner
                    .analytics
                    .usage_accounted(&goal, GoalEventAttribution::Turn(turn_id));
                self.inner.analytics.status_changed(
                    &goal,
                    previous_status,
                    GoalEventAttribution::Turn(turn_id),
                );
                accounting.mark_progress_accounted_for_status(
                    turn_id,
                    &snapshot,
                    goal.status,
                    budget_limited_goal_disposition,
                );
                let goal = protocol_goal_from_state(goal);
                self.inner.event_emitter.thread_goal_updated(
                    event_id.to_string(),
                    Some(turn_id.to_string()),
                    goal_id.clone(),
                    goal.clone(),
                );
                Some(AccountedGoalProgress { goal, goal_id })
            }
            codex_state::GoalAccountingOutcome::Unchanged(_) => None,
        })
    }

    async fn account_idle_goal_progress(
        &self,
        event_id: &str,
        mode: codex_state::GoalAccountingMode,
        budget_limited_goal_disposition: BudgetLimitedGoalDisposition,
    ) -> Result<Option<AccountedGoalProgress>, String> {
        let accounting = self.accounting_state();
        let _accounting_permit = accounting
            .progress_accounting_permit()
            .await
            .map_err(|err| err.to_string())?;
        let Some(snapshot) = accounting.idle_progress_snapshot() else {
            return Ok(None);
        };
        let previous_status = self
            .current_goal_status_for_metrics(Some(snapshot.expected_goal_id.as_str()))
            .await?;
        let outcome = self
            .inner
            .state_dbs
            .thread_goals()
            .account_thread_goal_usage(
                self.thread_id(),
                snapshot.time_delta_seconds,
                snapshot.token_delta,
                mode,
                Some(snapshot.expected_goal_id.as_str()),
            )
            .await
            .map_err(|err| err.to_string())?;
        Ok(match outcome {
            codex_state::GoalAccountingOutcome::Updated(goal) => {
                let goal_id = goal.goal_id.clone();
                self.inner
                    .metrics
                    .record_terminal_if_status_changed(previous_status, &goal);
                self.inner
                    .analytics
                    .usage_accounted(&goal, GoalEventAttribution::NoTurn);
                self.inner.analytics.status_changed(
                    &goal,
                    previous_status,
                    GoalEventAttribution::NoTurn,
                );
                accounting.mark_idle_progress_accounted_for_status(
                    &snapshot,
                    goal.status,
                    budget_limited_goal_disposition,
                );
                let goal = protocol_goal_from_state(goal);
                self.inner.event_emitter.thread_goal_updated(
                    event_id.to_string(),
                    /*turn_id*/ None,
                    goal_id.clone(),
                    goal.clone(),
                );
                Some(AccountedGoalProgress { goal, goal_id })
            }
            codex_state::GoalAccountingOutcome::Unchanged(_) => {
                accounting.reset_idle_progress_baseline_and_clear_active_goal();
                None
            }
        })
    }

    async fn current_goal_status_for_metrics(
        &self,
        expected_goal_id: Option<&str>,
    ) -> Result<Option<codex_state::ThreadGoalStatus>, String> {
        let goal = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal(self.thread_id())
            .await
            .map_err(|err| err.to_string())?;
        Ok(goal.and_then(|goal| {
            expected_goal_id
                .is_none_or(|expected_goal_id| goal.goal_id == expected_goal_id)
                .then_some(goal.status)
        }))
    }

    async fn goal_for_prompt(&self, goal: &codex_state::ThreadGoal) -> Result<ThreadGoal, String> {
        let Some(document) = self
            .inner
            .state_dbs
            .thread_goals()
            .get_thread_goal_document(self.thread_id())
            .await
            .map_err(|err| err.to_string())?
        else {
            if goal.objective.starts_with(MANAGED_GOAL_POINTER_PREFIX) {
                return Err("managed Goal document metadata is missing".to_string());
            }
            return Ok(protocol_goal_from_state(goal.clone()));
        };
        if document.mission_revision != goal.mission_revision {
            return Err(
                "managed Goal document mission revision does not match the current Goal"
                    .to_string(),
            );
        }
        let relative_path = Path::new(document.path.as_str());
        if relative_path.is_absolute()
            || relative_path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err("managed Goal document path is outside the state directory".to_string());
        }
        let path = self.inner.state_dbs.sqlite().home().join(relative_path);
        let bytes = fs::read(path)
            .await
            .map_err(|err| format!("managed Goal document read failed: {err}"))?;
        if bytes.len() as i64 != document.byte_length
            || format!("{:x}", Sha256::digest(&bytes)) != document.sha256
        {
            return Err("managed Goal document digest or byte length mismatch".to_string());
        }
        let objective = String::from_utf8(bytes)
            .map_err(|_| "managed Goal document is not valid UTF-8".to_string())?;
        let mut prompt_goal = protocol_goal_from_state(goal.clone());
        prompt_goal.objective = objective;
        Ok(prompt_goal)
    }
}
