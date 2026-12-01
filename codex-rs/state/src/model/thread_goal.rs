use anyhow::Result;
use anyhow::anyhow;
use chrono::DateTime;
use chrono::Utc;
use codex_protocol::ThreadId;
use serde::Serialize;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use super::epoch_millis_to_datetime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadGoalStatus {
    Active,
    Paused,
    Blocked,
    UsageLimited,
    BudgetLimited,
    Complete,
}

impl ThreadGoalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::UsageLimited => "usage_limited",
            Self::BudgetLimited => "budget_limited",
            Self::Complete => "complete",
        }
    }

    pub fn is_active(self) -> bool {
        self == Self::Active
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::BudgetLimited | Self::Complete)
    }
}

impl TryFrom<&str> for ThreadGoalStatus {
    type Error = anyhow::Error;

    fn try_from(value: &str) -> Result<Self> {
        match value {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "blocked" => Ok(Self::Blocked),
            "usage_limited" => Ok(Self::UsageLimited),
            "budget_limited" => Ok(Self::BudgetLimited),
            "complete" => Ok(Self::Complete),
            other => Err(anyhow!("unknown thread goal status `{other}`")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadGoal {
    pub thread_id: ThreadId,
    pub goal_id: String,
    pub objective: String,
    pub status: ThreadGoalStatus,
    pub token_budget: Option<i64>,
    pub tokens_used: i64,
    pub time_used_seconds: i64,
    /// Stable mission identity revision. Objective and budget edits advance
    /// this value; status-only lifecycle progress does not.
    pub mission_revision: i64,
    /// Changes when lifecycle authorization changes. Usage accounting
    /// deliberately does not advance either revision.
    pub lifecycle_revision: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One bounded, durable ServerOverloaded retry for an exact active Goal and
/// failed turn. A status or mission transition invalidates this snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalOverloadRetry {
    pub thread_id: ThreadId,
    pub goal_id: String,
    pub mission_revision: i64,
    pub lifecycle_revision: i64,
    pub failed_turn_id: String,
    /// Number of retries scheduled for the failed turn (1 through 5).
    pub attempt_count: i64,
    pub due_at: DateTime<Utc>,
}

/// Metadata for the file-backed mission document associated with the current
/// managed Goal. The path is relative to the StateRuntime home so callers
/// cannot redirect the runtime to an arbitrary filesystem location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadGoalDocument {
    pub thread_id: ThreadId,
    pub mission_revision: i64,
    pub path: String,
    pub sha256: String,
    pub byte_length: i64,
    pub updated_at: DateTime<Utc>,
}

/// Durable receipt for a managed Goal identity transition.  The current
/// `thread_goals` row is intentionally replaceable, so a response-loss retry
/// must not depend on whichever Goal happens to be current later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadGoalCreationReceipt {
    pub creation_id: String,
    pub request_digest: String,
    /// `None` is the durable proof that this creation used the explicit
    /// no-Goal admission precondition.  It is not inferred from an unavailable
    /// or failed read.
    pub previous_goal: Option<ThreadGoal>,
    pub goal: ThreadGoal,
    pub document: ThreadGoalDocument,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadGoalDocumentCreateOutcome {
    Created(ThreadGoalCreationReceipt),
    Replayed(ThreadGoalCreationReceipt),
    Conflict(String),
}

pub(crate) struct ThreadGoalRow {
    pub thread_id: String,
    pub goal_id: String,
    pub objective: String,
    pub status: String,
    pub token_budget: Option<i64>,
    pub tokens_used: i64,
    pub time_used_seconds: i64,
    pub mission_revision: i64,
    pub lifecycle_revision: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl ThreadGoalRow {
    pub(crate) fn try_from_row(row: &SqliteRow) -> Result<Self> {
        Ok(Self {
            thread_id: row.try_get("thread_id")?,
            goal_id: row.try_get("goal_id")?,
            objective: row.try_get("objective")?,
            status: row.try_get("status")?,
            token_budget: row.try_get("token_budget")?,
            tokens_used: row.try_get("tokens_used")?,
            time_used_seconds: row.try_get("time_used_seconds")?,
            mission_revision: row.try_get("mission_revision")?,
            lifecycle_revision: row.try_get("lifecycle_revision")?,
            created_at_ms: row.try_get("created_at_ms")?,
            updated_at_ms: row.try_get("updated_at_ms")?,
        })
    }
}

impl TryFrom<ThreadGoalRow> for ThreadGoal {
    type Error = anyhow::Error;

    fn try_from(row: ThreadGoalRow) -> Result<Self> {
        Ok(Self {
            thread_id: ThreadId::try_from(row.thread_id)?,
            goal_id: row.goal_id,
            objective: row.objective,
            status: ThreadGoalStatus::try_from(row.status.as_str())?,
            token_budget: row.token_budget,
            tokens_used: row.tokens_used,
            time_used_seconds: row.time_used_seconds,
            mission_revision: row.mission_revision,
            lifecycle_revision: row.lifecycle_revision,
            created_at: epoch_millis_to_datetime(row.created_at_ms)?,
            updated_at: epoch_millis_to_datetime(row.updated_at_ms)?,
        })
    }
}
