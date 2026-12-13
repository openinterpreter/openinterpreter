use super::*;
use crate::model::ThreadGoalRow;
use crate::sqlite::SqlitePoolWriteExt;
use crate::sqlite::SqliteWriteQueryExt;
use uuid::Uuid;

#[derive(Clone)]
pub struct GoalStore {
    pool: Arc<SqlitePool>,
}

impl GoalStore {
    pub(crate) fn new(pool: Arc<SqlitePool>) -> Self {
        Self { pool }
    }

    pub(crate) async fn close(&self) {
        self.pool.close().await;
    }
}

pub struct GoalUpdate {
    pub objective: Option<String>,
    pub status: Option<crate::ThreadGoalStatus>,
    pub token_budget: Option<Option<i64>>,
    pub expected_goal_id: Option<String>,
}

pub enum GoalAccountingOutcome {
    Unchanged(Option<crate::ThreadGoal>),
    Updated(crate::ThreadGoal),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GoalAccountingMode {
    ActiveStatusOnly,
    ActiveOnly,
    ActiveOrComplete,
    ActiveOrStopped,
}

impl GoalStore {
    pub async fn get_thread_goal(
        &self,
        thread_id: ThreadId,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        let row = sqlx::query(
            r#"
SELECT
    thread_id,
    goal_id,
    objective,
    status,
    token_budget,
    tokens_used,
    time_used_seconds,
    mission_revision,
    lifecycle_revision,
    created_at_ms,
    updated_at_ms
FROM thread_goals
WHERE thread_id = ?
            "#,
        )
        .bind(thread_id.to_string())
        .fetch_optional(self.pool.as_ref())
        .await?;

        row.map(|row| thread_goal_from_row(&row)).transpose()
    }

    pub async fn get_thread_goal_document(
        &self,
        thread_id: ThreadId,
    ) -> anyhow::Result<Option<crate::ThreadGoalDocument>> {
        let row = sqlx::query(
            r#"
SELECT thread_id, mission_revision, path, sha256, byte_length, updated_at_ms
FROM thread_goal_documents
WHERE thread_id = ?
            "#,
        )
        .bind(thread_id.to_string())
        .fetch_optional(self.pool.as_ref())
        .await?;

        row.map(|row| {
            Ok(crate::ThreadGoalDocument {
                thread_id: ThreadId::try_from(row.try_get::<String, _>("thread_id")?)?,
                mission_revision: row.try_get("mission_revision")?,
                path: row.try_get("path")?,
                sha256: row.try_get("sha256")?,
                byte_length: row.try_get("byte_length")?,
                updated_at: epoch_millis_to_datetime(row.try_get("updated_at_ms")?)?,
            })
        })
        .transpose()
    }

    pub async fn clear_thread_goal_document(&self, thread_id: ThreadId) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM thread_goal_documents WHERE thread_id = ?")
            .bind(thread_id.to_string())
            .execute(self.pool.as_ref())
            .await?;
        Ok(())
    }

    /// Atomically starts a new managed Goal only after the caller's exact
    /// completed predecessor is still current.  `creation_id` is the durable
    /// idempotency key: a response-loss retry returns the recorded result, and
    /// a different request with the same key conflicts without replacing a
    /// Goal a second time.
    #[expect(
        clippy::too_many_arguments,
        reason = "durable creation requires the complete caller-supplied identity, predecessor CAS, and document metadata"
    )]
    pub async fn create_thread_goal_document(
        &self,
        thread_id: ThreadId,
        creation_id: &str,
        request_digest: &str,
        expected_goal_id: &str,
        expected_status: crate::ThreadGoalStatus,
        expected_mission_revision: i64,
        expected_lifecycle_revision: i64,
        objective: &str,
        status: crate::ThreadGoalStatus,
        token_budget: Option<i64>,
        path: &str,
        sha256: &str,
        byte_length: i64,
    ) -> anyhow::Result<crate::ThreadGoalDocumentCreateOutcome> {
        // Claim the SQLite write slot before reading the predecessor.  A
        // deferred transaction can read the same completed Goal concurrently,
        // then fail with SQLITE_BUSY when both callers promote their snapshots
        // to writers; BEGIN IMMEDIATE makes the loser re-read the durable
        // creation receipt instead of surfacing a response-loss retry as an
        // ambiguous database error.
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let receipt_row = sqlx::query(CREATION_RECEIPT_SELECT)
            .bind(thread_id.to_string())
            .bind(creation_id)
            .fetch_optional(&mut *transaction)
            .await?;
        if let Some(row) = receipt_row {
            let receipt = creation_receipt_from_row(&row)?;
            transaction.commit().await?;
            return Ok(if receipt.request_digest == request_digest {
                crate::ThreadGoalDocumentCreateOutcome::Replayed(receipt)
            } else {
                crate::ThreadGoalDocumentCreateOutcome::Conflict(
                    "goal_creation_conflict: creationId was already used for a different request"
                        .to_string(),
                )
            });
        }

        let previous_row = sqlx::query(
            r#"
SELECT
    thread_id, goal_id, objective, status, token_budget, tokens_used,
    time_used_seconds, mission_revision, lifecycle_revision, created_at_ms, updated_at_ms
FROM thread_goals
WHERE thread_id = ?
  AND goal_id = ?
  AND status = ?
  AND mission_revision = ?
  AND lifecycle_revision = ?
            "#,
        )
        .bind(thread_id.to_string())
        .bind(expected_goal_id)
        .bind(expected_status.as_str())
        .bind(expected_mission_revision)
        .bind(expected_lifecycle_revision)
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(previous_row) = previous_row else {
            transaction.rollback().await?;
            return Ok(crate::ThreadGoalDocumentCreateOutcome::Conflict(
                "goal_creation_conflict: expected completed Goal identity is no longer current"
                    .to_string(),
            ));
        };
        let previous_goal = thread_goal_from_row(&previous_row)?;
        let goal_id = Uuid::new_v4().to_string();
        let now_ms = datetime_to_epoch_millis(Utc::now());
        let status = status_after_budget_limit(status, /*tokens_used*/ 0, token_budget);

        let claimed = sqlx::query(
            r#"
INSERT INTO thread_goal_creation_receipts (
    thread_id, creation_id, request_digest,
    previous_goal_id, previous_objective, previous_status,
    previous_token_budget, previous_tokens_used, previous_time_used_seconds,
    previous_mission_revision, previous_lifecycle_revision,
    previous_created_at_ms, previous_updated_at_ms,
    goal_id, objective, status, token_budget, tokens_used, time_used_seconds,
    mission_revision, lifecycle_revision, created_at_ms, updated_at_ms,
    document_path, document_sha256, document_byte_length, document_updated_at_ms
) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, 1, 1, ?, ?, ?, ?, ?, ?)
ON CONFLICT(thread_id, creation_id) DO NOTHING
            "#,
        )
        .bind(thread_id.to_string())
        .bind(creation_id)
        .bind(request_digest)
        .bind(&previous_goal.goal_id)
        .bind(&previous_goal.objective)
        .bind(previous_goal.status.as_str())
        .bind(previous_goal.token_budget)
        .bind(previous_goal.tokens_used)
        .bind(previous_goal.time_used_seconds)
        .bind(previous_goal.mission_revision)
        .bind(previous_goal.lifecycle_revision)
        .bind(datetime_to_epoch_millis(previous_goal.created_at))
        .bind(datetime_to_epoch_millis(previous_goal.updated_at))
        .bind(&goal_id)
        .bind(objective)
        .bind(status.as_str())
        .bind(token_budget)
        .bind(now_ms)
        .bind(now_ms)
        .bind(path)
        .bind(sha256)
        .bind(byte_length)
        .bind(now_ms)
        .execute(&mut *transaction)
        .await?;
        if claimed.rows_affected() == 0 {
            let row = sqlx::query(CREATION_RECEIPT_SELECT)
                .bind(thread_id.to_string())
                .bind(creation_id)
                .fetch_one(&mut *transaction)
                .await?;
            let receipt = creation_receipt_from_row(&row)?;
            transaction.commit().await?;
            return Ok(if receipt.request_digest == request_digest {
                crate::ThreadGoalDocumentCreateOutcome::Replayed(receipt)
            } else {
                crate::ThreadGoalDocumentCreateOutcome::Conflict(
                    "goal_creation_conflict: creationId was already used for a different request"
                        .to_string(),
                )
            });
        }

        let row = sqlx::query(
            r#"
UPDATE thread_goals
SET goal_id = ?, objective = ?, status = ?, token_budget = ?,
    tokens_used = 0, time_used_seconds = 0,
    mission_revision = 1, lifecycle_revision = 1,
    created_at_ms = ?, updated_at_ms = ?
WHERE thread_id = ?
  AND goal_id = ?
  AND status = ?
  AND mission_revision = ?
  AND lifecycle_revision = ?
RETURNING
    thread_id, goal_id, objective, status, token_budget, tokens_used,
    time_used_seconds, mission_revision, lifecycle_revision, created_at_ms, updated_at_ms
            "#,
        )
        .bind(&goal_id)
        .bind(objective)
        .bind(status.as_str())
        .bind(token_budget)
        .bind(now_ms)
        .bind(now_ms)
        .bind(thread_id.to_string())
        .bind(expected_goal_id)
        .bind(expected_status.as_str())
        .bind(expected_mission_revision)
        .bind(expected_lifecycle_revision)
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(row) = row else {
            transaction.rollback().await?;
            return Ok(crate::ThreadGoalDocumentCreateOutcome::Conflict(
                "goal_creation_conflict: predecessor changed before the new Goal could be committed"
                    .to_string(),
            ));
        };
        sqlx::query(
            r#"
INSERT INTO thread_goal_documents (
    thread_id, mission_revision, path, sha256, byte_length, updated_at_ms
) VALUES (?, 1, ?, ?, ?, ?)
ON CONFLICT(thread_id) DO UPDATE SET
    mission_revision = excluded.mission_revision,
    path = excluded.path,
    sha256 = excluded.sha256,
    byte_length = excluded.byte_length,
    updated_at_ms = excluded.updated_at_ms
            "#,
        )
        .bind(thread_id.to_string())
        .bind(path)
        .bind(sha256)
        .bind(byte_length)
        .bind(now_ms)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        let goal = thread_goal_from_row(&row)?;
        let document = crate::ThreadGoalDocument {
            thread_id,
            mission_revision: 1,
            path: path.to_string(),
            sha256: sha256.to_string(),
            byte_length,
            updated_at: epoch_millis_to_datetime(now_ms)?,
        };
        Ok(crate::ThreadGoalDocumentCreateOutcome::Created(
            crate::ThreadGoalCreationReceipt {
                creation_id: creation_id.to_string(),
                request_digest: request_digest.to_string(),
                previous_goal: Some(previous_goal),
                goal,
                document,
            },
        ))
    }

    /// Atomically starts the first managed Goal for a thread whose caller has
    /// supplied the explicit `absent/noGoal` precondition.  The durable
    /// creation receipt records a null predecessor so a cold response-loss
    /// replay returns the original identity without treating an unavailable
    /// read as absence.
    #[expect(
        clippy::too_many_arguments,
        reason = "durable initial creation keeps the explicit idempotency key and document metadata at the storage boundary"
    )]
    pub async fn create_initial_thread_goal_document(
        &self,
        thread_id: ThreadId,
        creation_id: &str,
        request_digest: &str,
        objective: &str,
        status: crate::ThreadGoalStatus,
        token_budget: Option<i64>,
        path: &str,
        sha256: &str,
        byte_length: i64,
    ) -> anyhow::Result<crate::ThreadGoalDocumentCreateOutcome> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let receipt_row = sqlx::query(CREATION_RECEIPT_SELECT)
            .bind(thread_id.to_string())
            .bind(creation_id)
            .fetch_optional(&mut *transaction)
            .await?;
        if let Some(row) = receipt_row {
            let receipt = creation_receipt_from_row(&row)?;
            transaction.commit().await?;
            return Ok(if receipt.request_digest == request_digest {
                crate::ThreadGoalDocumentCreateOutcome::Replayed(receipt)
            } else {
                crate::ThreadGoalDocumentCreateOutcome::Conflict(
                    "goal_creation_conflict: creationId was already used for a different request"
                        .to_string(),
                )
            });
        }

        let existing =
            sqlx::query_scalar::<_, i64>("SELECT 1 FROM thread_goals WHERE thread_id = ? LIMIT 1")
                .bind(thread_id.to_string())
                .fetch_optional(&mut *transaction)
                .await?;
        if existing.is_some() {
            transaction.rollback().await?;
            return Ok(crate::ThreadGoalDocumentCreateOutcome::Conflict(
                "goal_creation_conflict: expected an authenticated absent/noGoal predecessor"
                    .to_string(),
            ));
        }

        let goal_id = Uuid::new_v4().to_string();
        let now_ms = datetime_to_epoch_millis(Utc::now());
        let status = status_after_budget_limit(status, /*tokens_used*/ 0, token_budget);
        let row = sqlx::query(
            r#"
INSERT INTO thread_goals (
    thread_id, goal_id, objective, status, token_budget, tokens_used,
    time_used_seconds, mission_revision, lifecycle_revision, created_at_ms, updated_at_ms
) VALUES (?, ?, ?, ?, ?, 0, 0, 1, 1, ?, ?)
RETURNING
    thread_id, goal_id, objective, status, token_budget, tokens_used,
    time_used_seconds, mission_revision, lifecycle_revision, created_at_ms, updated_at_ms
            "#,
        )
        .bind(thread_id.to_string())
        .bind(&goal_id)
        .bind(objective)
        .bind(status.as_str())
        .bind(token_budget)
        .bind(now_ms)
        .bind(now_ms)
        .fetch_one(&mut *transaction)
        .await?;

        sqlx::query(
            r#"
INSERT INTO thread_goal_documents (
    thread_id, mission_revision, path, sha256, byte_length, updated_at_ms
) VALUES (?, 1, ?, ?, ?, ?)
            "#,
        )
        .bind(thread_id.to_string())
        .bind(path)
        .bind(sha256)
        .bind(byte_length)
        .bind(now_ms)
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            r#"
INSERT INTO thread_goal_creation_receipts (
    thread_id, creation_id, request_digest,
    previous_goal_id, previous_objective, previous_status,
    previous_token_budget, previous_tokens_used, previous_time_used_seconds,
    previous_mission_revision, previous_lifecycle_revision,
    previous_created_at_ms, previous_updated_at_ms,
    goal_id, objective, status, token_budget, tokens_used, time_used_seconds,
    mission_revision, lifecycle_revision, created_at_ms, updated_at_ms,
    document_path, document_sha256, document_byte_length, document_updated_at_ms
) VALUES (?, ?, ?, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
          ?, ?, ?, ?, 0, 0, 1, 1, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(thread_id.to_string())
        .bind(creation_id)
        .bind(request_digest)
        .bind(&goal_id)
        .bind(objective)
        .bind(status.as_str())
        .bind(token_budget)
        .bind(now_ms)
        .bind(now_ms)
        .bind(path)
        .bind(sha256)
        .bind(byte_length)
        .bind(now_ms)
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;
        let goal = thread_goal_from_row(&row)?;
        let document = crate::ThreadGoalDocument {
            thread_id,
            mission_revision: 1,
            path: path.to_string(),
            sha256: sha256.to_string(),
            byte_length,
            updated_at: epoch_millis_to_datetime(now_ms)?,
        };
        Ok(crate::ThreadGoalDocumentCreateOutcome::Created(
            crate::ThreadGoalCreationReceipt {
                creation_id: creation_id.to_string(),
                request_digest: request_digest.to_string(),
                previous_goal: None,
                goal,
                document,
            },
        ))
    }

    /// Atomically updates a managed Goal pointer and its document metadata
    /// under the complete supervisor-owned identity/revision condition.
    #[expect(
        clippy::too_many_arguments,
        reason = "the supervisor's complete identity and revision CAS must remain explicit at this storage boundary"
    )]
    pub async fn update_thread_goal_document_cas(
        &self,
        thread_id: ThreadId,
        objective: &str,
        status: Option<crate::ThreadGoalStatus>,
        expected_goal_id: &str,
        expected_status: crate::ThreadGoalStatus,
        expected_mission_revision: i64,
        expected_lifecycle_revision: i64,
        path: &str,
        sha256: &str,
        byte_length: i64,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        let mut transaction = self.pool.begin().await?;
        let now_ms = datetime_to_epoch_millis(Utc::now());
        let row = sqlx::query(
            r#"
UPDATE thread_goals
SET objective = ?,
    status = CASE
        WHEN status = 'budget_limited' AND ? IN ('paused', 'blocked') THEN status
        WHEN ? = 'active' AND token_budget IS NOT NULL AND tokens_used >= token_budget
            THEN 'budget_limited'
        ELSE COALESCE(?, status)
    END,
    mission_revision = mission_revision + 1,
    lifecycle_revision = lifecycle_revision + 1,
    updated_at_ms = ?
WHERE thread_id = ?
  AND goal_id = ?
  AND status = ?
  AND mission_revision = ?
  AND lifecycle_revision = ?
RETURNING
    thread_id, goal_id, objective, status, token_budget, tokens_used,
    time_used_seconds, mission_revision, lifecycle_revision, created_at_ms, updated_at_ms
            "#,
        )
        .bind(objective)
        .bind(status.map(crate::ThreadGoalStatus::as_str))
        .bind(status.map(crate::ThreadGoalStatus::as_str))
        .bind(status.map(crate::ThreadGoalStatus::as_str))
        .bind(now_ms)
        .bind(thread_id.to_string())
        .bind(expected_goal_id)
        .bind(expected_status.as_str())
        .bind(expected_mission_revision)
        .bind(expected_lifecycle_revision)
        .fetch_optional(&mut *transaction)
        .await?;

        let Some(row) = row else {
            transaction.commit().await?;
            return Ok(None);
        };
        let mission_revision: i64 = row.try_get("mission_revision")?;
        sqlx::query(
            r#"
INSERT INTO thread_goal_documents (
    thread_id, mission_revision, path, sha256, byte_length, updated_at_ms
) VALUES (?, ?, ?, ?, ?, ?)
ON CONFLICT(thread_id) DO UPDATE SET
    mission_revision = excluded.mission_revision,
    path = excluded.path,
    sha256 = excluded.sha256,
    byte_length = excluded.byte_length,
    updated_at_ms = excluded.updated_at_ms
            "#,
        )
        .bind(thread_id.to_string())
        .bind(mission_revision)
        .bind(path)
        .bind(sha256)
        .bind(byte_length)
        .bind(now_ms)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        thread_goal_from_row(&row).map(Some)
    }

    pub async fn replace_thread_goal_snapshot(
        &self,
        goal: &crate::ThreadGoal,
    ) -> anyhow::Result<()> {
        let mut transaction = self.pool.begin_immediate().await?;
        sqlx::query(
            r#"
INSERT INTO thread_goals (
    thread_id,
    goal_id,
    objective,
    status,
    token_budget,
    tokens_used,
    time_used_seconds,
    mission_revision,
    lifecycle_revision,
    created_at_ms,
    updated_at_ms
) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
ON CONFLICT(thread_id) DO UPDATE SET
    goal_id = excluded.goal_id,
    objective = excluded.objective,
    status = excluded.status,
    token_budget = excluded.token_budget,
    tokens_used = excluded.tokens_used,
    time_used_seconds = excluded.time_used_seconds,
    mission_revision = excluded.mission_revision,
    lifecycle_revision = excluded.lifecycle_revision,
    created_at_ms = excluded.created_at_ms,
    updated_at_ms = excluded.updated_at_ms
            "#,
        )
        .bind(goal.thread_id.to_string())
        .bind(&goal.goal_id)
        .bind(&goal.objective)
        .bind(goal.status.as_str())
        .bind(goal.token_budget)
        .bind(goal.tokens_used)
        .bind(goal.time_used_seconds)
        .bind(goal.mission_revision)
        .bind(goal.lifecycle_revision)
        .bind(datetime_to_epoch_millis(goal.created_at))
        .bind(datetime_to_epoch_millis(goal.updated_at))
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            r#"
INSERT INTO thread_goal_continuation_deferrals (thread_id)
VALUES (?)
ON CONFLICT(thread_id) DO NOTHING
            "#,
        )
        .bind(goal.thread_id.to_string())
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;

        Ok(())
    }

    pub async fn has_thread_goal_continuation_deferral(
        &self,
        thread_id: ThreadId,
    ) -> anyhow::Result<bool> {
        sqlx::query_scalar(
            r#"
SELECT EXISTS(
    SELECT 1
    FROM thread_goal_continuation_deferrals
    WHERE thread_id = ?
)
            "#,
        )
        .bind(thread_id.to_string())
        .fetch_one(self.pool.as_ref())
        .await
        .map_err(Into::into)
    }

    pub async fn clear_thread_goal_continuation_deferral(
        &self,
        thread_id: ThreadId,
    ) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM thread_goal_continuation_deferrals WHERE thread_id = ?")
            .bind(thread_id.to_string())
            .execute_with_busy_retry(self.pool.as_ref())
            .await?;

        Ok(())
    }

    pub async fn replace_thread_goal(
        &self,
        thread_id: ThreadId,
        objective: &str,
        status: crate::ThreadGoalStatus,
        token_budget: Option<i64>,
    ) -> anyhow::Result<crate::ThreadGoal> {
        let goal_id = Uuid::new_v4().to_string();
        let now_ms = datetime_to_epoch_millis(Utc::now());
        let status = status_after_budget_limit(status, /*tokens_used*/ 0, token_budget);
        let row = sqlx::query(
            r#"
INSERT INTO thread_goals (
    thread_id,
    goal_id,
    objective,
    status,
    token_budget,
    tokens_used,
    time_used_seconds,
    mission_revision,
    lifecycle_revision,
    created_at_ms,
    updated_at_ms
) VALUES (?, ?, ?, ?, ?, 0, 0, 1, 1, ?, ?)
ON CONFLICT(thread_id) DO UPDATE SET
    goal_id = excluded.goal_id,
    objective = excluded.objective,
    status = excluded.status,
    token_budget = excluded.token_budget,
    tokens_used = 0,
    time_used_seconds = 0,
    mission_revision = 1,
    lifecycle_revision = 1,
    created_at_ms = excluded.created_at_ms,
    updated_at_ms = excluded.updated_at_ms
RETURNING
    thread_id,
    goal_id,
    objective,
    status,
    token_budget,
    tokens_used,
    time_used_seconds,
    mission_revision,
    lifecycle_revision,
    created_at_ms,
    updated_at_ms
            "#,
        )
        .bind(thread_id.to_string())
        .bind(goal_id)
        .bind(objective)
        .bind(status.as_str())
        .bind(token_budget)
        .bind(now_ms)
        .bind(now_ms)
        .fetch_one_write(self.pool.as_ref())
        .await?;

        thread_goal_from_row(&row)
    }

    pub async fn insert_thread_goal(
        &self,
        thread_id: ThreadId,
        objective: &str,
        status: crate::ThreadGoalStatus,
        token_budget: Option<i64>,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        let goal_id = Uuid::new_v4().to_string();
        let now_ms = datetime_to_epoch_millis(Utc::now());
        let status = status_after_budget_limit(status, /*tokens_used*/ 0, token_budget);
        let row = sqlx::query(
            r#"
INSERT INTO thread_goals (
    thread_id,
    goal_id,
    objective,
    status,
    token_budget,
    tokens_used,
    time_used_seconds,
    mission_revision,
    lifecycle_revision,
    created_at_ms,
    updated_at_ms
) VALUES (?, ?, ?, ?, ?, 0, 0, 1, 1, ?, ?)
ON CONFLICT(thread_id) DO UPDATE SET
    goal_id = excluded.goal_id,
    objective = excluded.objective,
    status = excluded.status,
    token_budget = excluded.token_budget,
    tokens_used = 0,
    time_used_seconds = 0,
    mission_revision = 1,
    lifecycle_revision = 1,
    created_at_ms = excluded.created_at_ms,
    updated_at_ms = excluded.updated_at_ms
WHERE thread_goals.status = 'complete'
RETURNING
    thread_id,
    goal_id,
    objective,
    status,
    token_budget,
    tokens_used,
    time_used_seconds,
    mission_revision,
    lifecycle_revision,
    created_at_ms,
    updated_at_ms
            "#,
        )
        .bind(thread_id.to_string())
        .bind(goal_id)
        .bind(objective)
        .bind(status.as_str())
        .bind(token_budget)
        .bind(now_ms)
        .bind(now_ms)
        .fetch_optional_write(self.pool.as_ref())
        .await?;

        row.map(|row| thread_goal_from_row(&row)).transpose()
    }

    pub async fn update_thread_goal(
        &self,
        thread_id: ThreadId,
        update: GoalUpdate,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        let GoalUpdate {
            objective,
            status,
            token_budget,
            expected_goal_id,
        } = update;
        let objective = objective.as_deref();
        let expected_goal_id = expected_goal_id.as_deref();
        let now_ms = datetime_to_epoch_millis(Utc::now());
        let result = match (status, token_budget) {
            (Some(status), Some(token_budget)) => {
                sqlx::query(
                    r#"
UPDATE thread_goals
SET
    objective = COALESCE(?, objective),
    mission_revision = CASE WHEN ? IS NOT NULL THEN mission_revision + 1 ELSE mission_revision END,
    lifecycle_revision = lifecycle_revision + 1,
    status = CASE
        WHEN status = ? AND ? IN (?, ?) THEN status
        WHEN ? = 'active' AND ? IS NOT NULL AND tokens_used >= ? THEN ?
        ELSE ?
    END,
    token_budget = ?,
    updated_at_ms = ?
WHERE thread_id = ?
  AND (? IS NULL OR goal_id = ?)
            "#,
                )
                .bind(objective)
                .bind(objective)
                .bind(crate::ThreadGoalStatus::BudgetLimited.as_str())
                .bind(status.as_str())
                .bind(crate::ThreadGoalStatus::Paused.as_str())
                .bind(crate::ThreadGoalStatus::Blocked.as_str())
                .bind(status.as_str())
                .bind(token_budget)
                .bind(token_budget)
                .bind(crate::ThreadGoalStatus::BudgetLimited.as_str())
                .bind(status.as_str())
                .bind(token_budget)
                .bind(now_ms)
                .bind(thread_id.to_string())
                .bind(expected_goal_id)
                .bind(expected_goal_id)
                .execute_with_busy_retry(self.pool.as_ref())
                .await?
            }
            (Some(status), None) => {
                sqlx::query(
                    r#"
UPDATE thread_goals
SET
    objective = COALESCE(?, objective),
    mission_revision = CASE WHEN ? IS NOT NULL THEN mission_revision + 1 ELSE mission_revision END,
    lifecycle_revision = lifecycle_revision + 1,
    status = CASE
        WHEN status = ? AND ? IN (?, ?) THEN status
        WHEN ? = 'active' AND token_budget IS NOT NULL AND tokens_used >= token_budget THEN ?
        ELSE ?
    END,
    updated_at_ms = ?
WHERE thread_id = ?
  AND (? IS NULL OR goal_id = ?)
            "#,
                )
                .bind(objective)
                .bind(objective)
                .bind(crate::ThreadGoalStatus::BudgetLimited.as_str())
                .bind(status.as_str())
                .bind(crate::ThreadGoalStatus::Paused.as_str())
                .bind(crate::ThreadGoalStatus::Blocked.as_str())
                .bind(status.as_str())
                .bind(crate::ThreadGoalStatus::BudgetLimited.as_str())
                .bind(status.as_str())
                .bind(now_ms)
                .bind(thread_id.to_string())
                .bind(expected_goal_id)
                .bind(expected_goal_id)
                .execute_with_busy_retry(self.pool.as_ref())
                .await?
            }
            (None, Some(token_budget)) => {
                sqlx::query(
                    r#"
UPDATE thread_goals
SET
    objective = COALESCE(?, objective),
    mission_revision = CASE WHEN ? IS NOT NULL THEN mission_revision + 1 ELSE mission_revision END,
    lifecycle_revision = lifecycle_revision + 1,
    token_budget = ?,
    status = CASE
        WHEN status = 'active' AND ? IS NOT NULL AND tokens_used >= ? THEN ?
        ELSE status
    END,
    updated_at_ms = ?
WHERE thread_id = ?
  AND (? IS NULL OR goal_id = ?)
            "#,
                )
                .bind(objective)
                .bind(objective)
                .bind(token_budget)
                .bind(token_budget)
                .bind(token_budget)
                .bind(crate::ThreadGoalStatus::BudgetLimited.as_str())
                .bind(now_ms)
                .bind(thread_id.to_string())
                .bind(expected_goal_id)
                .bind(expected_goal_id)
                .execute_with_busy_retry(self.pool.as_ref())
                .await?
            }
            (None, None) => {
                if let Some(objective) = objective {
                    sqlx::query(
                        r#"
                        UPDATE thread_goals
                        SET
                            objective = ?,
                            mission_revision = mission_revision + 1,
                            lifecycle_revision = lifecycle_revision + 1,
                            updated_at_ms = ?
WHERE thread_id = ?
  AND (? IS NULL OR goal_id = ?)
            "#,
                    )
                    .bind(objective)
                    .bind(now_ms)
                    .bind(thread_id.to_string())
                    .bind(expected_goal_id)
                    .bind(expected_goal_id)
                    .execute_with_busy_retry(self.pool.as_ref())
                    .await?
                } else {
                    let goal = self.get_thread_goal(thread_id).await?;
                    return Ok(match (goal, expected_goal_id) {
                        (Some(goal), Some(expected_goal_id))
                            if goal.goal_id != expected_goal_id =>
                        {
                            None
                        }
                        (goal, _) => goal,
                    });
                }
            }
        };

        if result.rows_affected() == 0 {
            return Ok(None);
        }

        self.get_thread_goal(thread_id).await
    }

    /// Applies an external Goal mutation with a complete identity/revision CAS.
    /// The conditional UPDATE is one SQLite statement, so objective, budget,
    /// status and both revisions cannot be split across a stale read/write.
    pub async fn update_thread_goal_cas(
        &self,
        thread_id: ThreadId,
        update: GoalUpdate,
        expected_goal_id: &str,
        expected_status: crate::ThreadGoalStatus,
        expected_mission_revision: i64,
        expected_lifecycle_revision: i64,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        let GoalUpdate {
            objective,
            status,
            token_budget,
            expected_goal_id: _,
        } = update;
        let objective_changed = objective.is_some();
        let token_budget_changed = token_budget.is_some();
        if !objective_changed && !token_budget_changed && status.is_none() {
            return Ok(self.get_thread_goal(thread_id).await?.filter(|goal| {
                goal.goal_id == expected_goal_id
                    && goal.status == expected_status
                    && goal.mission_revision == expected_mission_revision
                    && goal.lifecycle_revision == expected_lifecycle_revision
            }));
        }
        let new_token_budget = token_budget.flatten();
        let now_ms = datetime_to_epoch_millis(Utc::now());
        let result = sqlx::query(
            r#"
UPDATE thread_goals
SET
    objective = CASE WHEN ? THEN ? ELSE objective END,
    mission_revision = CASE WHEN ? THEN mission_revision + 1 ELSE mission_revision END,
    lifecycle_revision = lifecycle_revision + 1,
    status = CASE
        WHEN ? IS NOT NULL THEN
            CASE
                WHEN status = 'budget_limited' AND ? IN ('paused', 'blocked') THEN status
                WHEN ? = 'active'
                    AND (CASE WHEN ? THEN ? ELSE token_budget END) IS NOT NULL
                    AND tokens_used >= (CASE WHEN ? THEN ? ELSE token_budget END)
                    THEN 'budget_limited'
                ELSE ?
            END
        WHEN ? THEN
            CASE
                WHEN status = 'active' AND ? IS NOT NULL AND tokens_used >= ?
                    THEN 'budget_limited'
                ELSE status
            END
        ELSE status
    END,
    token_budget = CASE WHEN ? THEN ? ELSE token_budget END,
    updated_at_ms = ?
WHERE thread_id = ?
  AND goal_id = ?
  AND status = ?
  AND mission_revision = ?
  AND lifecycle_revision = ?
            "#,
        )
        .bind(objective_changed)
        .bind(objective)
        .bind(objective_changed)
        .bind(status.map(crate::ThreadGoalStatus::as_str))
        .bind(status.map(crate::ThreadGoalStatus::as_str))
        .bind(status.map(crate::ThreadGoalStatus::as_str))
        .bind(token_budget_changed)
        .bind(new_token_budget)
        .bind(token_budget_changed)
        .bind(new_token_budget)
        .bind(status.map(crate::ThreadGoalStatus::as_str))
        .bind(token_budget_changed)
        .bind(new_token_budget)
        .bind(new_token_budget)
        .bind(token_budget_changed)
        .bind(new_token_budget)
        .bind(now_ms)
        .bind(thread_id.to_string())
        .bind(expected_goal_id)
        .bind(expected_status.as_str())
        .bind(expected_mission_revision)
        .bind(expected_lifecycle_revision)
        .execute(self.pool.as_ref())
        .await?;
        if result.rows_affected() == 0 {
            return Ok(None);
        }
        self.get_thread_goal(thread_id).await
    }

    /// Deletes a Goal and its managed-document metadata in one conditional
    /// transaction. The caller must supply the complete identity snapshot.
    pub async fn delete_thread_goal_cas(
        &self,
        thread_id: ThreadId,
        expected_goal_id: &str,
        expected_status: crate::ThreadGoalStatus,
        expected_mission_revision: i64,
        expected_lifecycle_revision: i64,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        let mut transaction = self.pool.begin().await?;
        let row = sqlx::query(
            r#"
DELETE FROM thread_goals
WHERE thread_id = ?
  AND goal_id = ?
  AND status = ?
  AND mission_revision = ?
  AND lifecycle_revision = ?
RETURNING
    thread_id, goal_id, objective, status, token_budget, tokens_used,
    time_used_seconds, mission_revision, lifecycle_revision, created_at_ms, updated_at_ms
            "#,
        )
        .bind(thread_id.to_string())
        .bind(expected_goal_id)
        .bind(expected_status.as_str())
        .bind(expected_mission_revision)
        .bind(expected_lifecycle_revision)
        .fetch_optional(&mut *transaction)
        .await?;
        if row.is_some() {
            sqlx::query("DELETE FROM thread_goal_documents WHERE thread_id = ?")
                .bind(thread_id.to_string())
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        row.map(|row| thread_goal_from_row(&row)).transpose()
    }

    pub async fn pause_active_thread_goal(
        &self,
        thread_id: ThreadId,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        self.update_active_thread_goal_status(thread_id, crate::ThreadGoalStatus::Paused)
            .await
    }

    pub async fn usage_limit_active_thread_goal(
        &self,
        thread_id: ThreadId,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        self.update_active_thread_goal_status(thread_id, crate::ThreadGoalStatus::UsageLimited)
            .await
    }

    async fn update_active_thread_goal_status(
        &self,
        thread_id: ThreadId,
        status: crate::ThreadGoalStatus,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        let now_ms = datetime_to_epoch_millis(Utc::now());
        let result = sqlx::query(
            r#"
UPDATE thread_goals
SET
    status = ?,
    lifecycle_revision = lifecycle_revision + 1,
    updated_at_ms = ?
WHERE thread_id = ?
  AND (
      status = 'active'
      OR (
          ? = 'usage_limited'
          AND status = 'budget_limited'
      )
  )
            "#,
        )
        .bind(status.as_str())
        .bind(now_ms)
        .bind(thread_id.to_string())
        .bind(status.as_str())
        .execute_with_busy_retry(self.pool.as_ref())
        .await?;

        if result.rows_affected() == 0 {
            return Ok(None);
        }

        self.get_thread_goal(thread_id).await
    }

    pub async fn delete_thread_goal(
        &self,
        thread_id: ThreadId,
    ) -> anyhow::Result<Option<crate::ThreadGoal>> {
        let mut transaction = self.pool.begin().await?;
        let row = sqlx::query(
            r#"
DELETE FROM thread_goals
WHERE thread_id = ?
RETURNING
    thread_id,
    goal_id,
    objective,
    status,
    token_budget,
    tokens_used,
    time_used_seconds,
    mission_revision,
    lifecycle_revision,
    created_at_ms,
    updated_at_ms
            "#,
        )
        .bind(thread_id.to_string())
        .fetch_optional(&mut *transaction)
        .await?;

        if row.is_some() {
            sqlx::query("DELETE FROM thread_goal_documents WHERE thread_id = ?")
                .bind(thread_id.to_string())
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;

        row.map(|row| thread_goal_from_row(&row)).transpose()
    }

    pub async fn account_thread_goal_usage(
        &self,
        thread_id: ThreadId,
        time_delta_seconds: i64,
        token_delta: i64,
        mode: GoalAccountingMode,
        expected_goal_id: Option<&str>,
    ) -> anyhow::Result<GoalAccountingOutcome> {
        let time_delta_seconds = time_delta_seconds.max(0);
        let token_delta = token_delta.max(0);
        if time_delta_seconds == 0 && token_delta == 0 {
            return Ok(GoalAccountingOutcome::Unchanged(
                self.get_thread_goal(thread_id).await?,
            ));
        }

        let now_ms = datetime_to_epoch_millis(Utc::now());
        let active_or_stopped_status_filter =
            "status IN ('active', 'paused', 'blocked', 'usage_limited', 'budget_limited')";
        let status_filter = match mode {
            GoalAccountingMode::ActiveStatusOnly => "status = 'active'",
            GoalAccountingMode::ActiveOnly => "status IN ('active', 'budget_limited')",
            GoalAccountingMode::ActiveOrComplete => {
                "status IN ('active', 'budget_limited', 'complete')"
            }
            GoalAccountingMode::ActiveOrStopped => active_or_stopped_status_filter,
        };
        let budget_limit_status_filter = match mode {
            GoalAccountingMode::ActiveStatusOnly
            | GoalAccountingMode::ActiveOnly
            | GoalAccountingMode::ActiveOrComplete => "status = 'active'",
            GoalAccountingMode::ActiveOrStopped => active_or_stopped_status_filter,
        };
        let mut builder = QueryBuilder::<Sqlite>::new(
            r#"
UPDATE thread_goals
SET
    time_used_seconds = time_used_seconds +
            "#,
        );
        builder.push_bind(time_delta_seconds);
        builder.push(
            r#",
    tokens_used = tokens_used +
            "#,
        );
        builder.push_bind(token_delta);
        builder.push(
            r#",
    status = CASE
        WHEN
            "#,
        );
        builder.push(budget_limit_status_filter);
        builder.push(
            r#"
            AND token_budget IS NOT NULL
            AND tokens_used +
            "#,
        );
        builder.push_bind(token_delta);
        builder.push(
            r#"
                >= token_budget
            THEN
            "#,
        );
        builder.push_bind(crate::ThreadGoalStatus::BudgetLimited.as_str());
        builder.push(
            r#"
        ELSE status
    END,
    updated_at_ms =
            "#,
        );
        builder.push_bind(now_ms);
        builder.push(
            r#"
WHERE thread_id =
            "#,
        );
        builder.push_bind(thread_id.to_string());
        builder.push(" AND ");
        builder.push(status_filter);
        if let Some(expected_goal_id) = expected_goal_id {
            builder.push(" AND goal_id = ").push_bind(expected_goal_id);
        }
        builder.push(
            r#"
RETURNING
    thread_id,
    goal_id,
    objective,
    status,
    token_budget,
    tokens_used,
    time_used_seconds,
    mission_revision,
    lifecycle_revision,
    created_at_ms,
    updated_at_ms
            "#,
        );

        let row = builder
            .build()
            .fetch_optional_write(self.pool.as_ref())
            .await?;

        let Some(row) = row else {
            return Ok(GoalAccountingOutcome::Unchanged(
                self.get_thread_goal(thread_id).await?,
            ));
        };

        let updated = thread_goal_from_row(&row)?;
        Ok(GoalAccountingOutcome::Updated(updated))
    }
}

const CREATION_RECEIPT_SELECT: &str = r#"
SELECT
    thread_id AS previous_thread_id,
    previous_goal_id AS previous_goal_id,
    previous_objective AS previous_objective,
    previous_status AS previous_status,
    previous_token_budget AS previous_token_budget,
    previous_tokens_used AS previous_tokens_used,
    previous_time_used_seconds AS previous_time_used_seconds,
    previous_mission_revision AS previous_mission_revision,
    previous_lifecycle_revision AS previous_lifecycle_revision,
    previous_created_at_ms AS previous_created_at_ms,
    previous_updated_at_ms AS previous_updated_at_ms,
    thread_id AS goal_thread_id,
    goal_id AS goal_goal_id,
    objective AS goal_objective,
    status AS goal_status,
    token_budget AS goal_token_budget,
    tokens_used AS goal_tokens_used,
    time_used_seconds AS goal_time_used_seconds,
    mission_revision AS goal_mission_revision,
    lifecycle_revision AS goal_lifecycle_revision,
    created_at_ms AS goal_created_at_ms,
    updated_at_ms AS goal_updated_at_ms,
    thread_id AS document_thread_id,
    mission_revision AS document_mission_revision,
    document_path AS document_path,
    document_sha256 AS document_sha256,
    document_byte_length AS document_byte_length,
    document_updated_at_ms AS document_updated_at_ms,
    creation_id,
    request_digest
FROM thread_goal_creation_receipts
WHERE thread_id = ?
  AND creation_id = ?
"#;

fn creation_receipt_from_row(
    row: &sqlx::sqlite::SqliteRow,
) -> anyhow::Result<crate::ThreadGoalCreationReceipt> {
    let previous_goal = thread_goal_from_creation_row_optional(row, "previous")?;
    let goal = thread_goal_from_creation_row_optional(row, "goal")?.ok_or_else(|| {
        anyhow::anyhow!("managed Goal creation receipt is missing its resulting Goal")
    })?;
    let document = crate::ThreadGoalDocument {
        thread_id: ThreadId::try_from(row.try_get::<String, _>("document_thread_id")?)?,
        mission_revision: row.try_get("document_mission_revision")?,
        path: row.try_get("document_path")?,
        sha256: row.try_get("document_sha256")?,
        byte_length: row.try_get("document_byte_length")?,
        updated_at: epoch_millis_to_datetime(row.try_get("document_updated_at_ms")?)?,
    };
    Ok(crate::ThreadGoalCreationReceipt {
        creation_id: row.try_get("creation_id")?,
        request_digest: row.try_get("request_digest")?,
        previous_goal,
        goal,
        document,
    })
}

fn thread_goal_from_creation_row_optional(
    row: &sqlx::sqlite::SqliteRow,
    prefix: &str,
) -> anyhow::Result<Option<crate::ThreadGoal>> {
    let column = |name: &str| format!("{prefix}_{name}");
    let goal_id: Option<String> = row.try_get(column("goal_id").as_str())?;
    let Some(goal_id) = goal_id else {
        return Ok(None);
    };
    Ok(Some(crate::ThreadGoal::try_from(ThreadGoalRow {
        thread_id: row.try_get(column("thread_id").as_str())?,
        goal_id,
        objective: row.try_get(column("objective").as_str())?,
        status: row.try_get(column("status").as_str())?,
        token_budget: row.try_get(column("token_budget").as_str())?,
        tokens_used: row.try_get(column("tokens_used").as_str())?,
        time_used_seconds: row.try_get(column("time_used_seconds").as_str())?,
        mission_revision: row.try_get(column("mission_revision").as_str())?,
        lifecycle_revision: row.try_get(column("lifecycle_revision").as_str())?,
        created_at_ms: row.try_get(column("created_at_ms").as_str())?,
        updated_at_ms: row.try_get(column("updated_at_ms").as_str())?,
    })?))
}

fn thread_goal_from_row(row: &sqlx::sqlite::SqliteRow) -> anyhow::Result<crate::ThreadGoal> {
    ThreadGoalRow::try_from_row(row).and_then(crate::ThreadGoal::try_from)
}

fn status_after_budget_limit(
    status: crate::ThreadGoalStatus,
    tokens_used: i64,
    token_budget: Option<i64>,
) -> crate::ThreadGoalStatus {
    if status == crate::ThreadGoalStatus::Active
        && token_budget.is_some_and(|budget| tokens_used >= budget)
    {
        crate::ThreadGoalStatus::BudgetLimited
    } else {
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::test_thread_metadata;
    use crate::runtime::test_support::unique_temp_dir;
    use codex_utils_absolute_path::test_support::PathExt;
    use pretty_assertions::assert_eq;

    async fn test_runtime() -> std::sync::Arc<StateRuntime> {
        StateRuntime::init(
            crate::SqliteConfig::new_for_testing(unique_temp_dir().as_path().abs()),
            "test-provider".to_string(),
        )
        .await
        .expect("state db should initialize")
    }

    fn test_thread_id() -> ThreadId {
        ThreadId::from_string("00000000-0000-0000-0000-000000000123").expect("valid thread id")
    }

    async fn upsert_test_thread(runtime: &StateRuntime, thread_id: ThreadId) {
        let sqlite_home = runtime.sqlite().home();
        let metadata = test_thread_metadata(sqlite_home, thread_id, sqlite_home.join("workspace"));
        runtime
            .upsert_thread(&metadata)
            .await
            .expect("test thread should be upserted");
    }

    #[tokio::test]
    async fn replacing_goal_identity_detaches_only_the_live_document() -> anyhow::Result<()> {
        use crate::ThreadGoalDocumentCreateOutcome;
        use crate::ThreadGoalStatus;

        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        let store = runtime.thread_goals();
        let create = || {
            store.create_initial_thread_goal_document(
                thread_id,
                "initial",
                "digest",
                "managed",
                ThreadGoalStatus::Active,
                None,
                "mission.md",
                "sha",
                10,
            )
        };
        let ThreadGoalDocumentCreateOutcome::Created(receipt) = create().await? else {
            panic!("expected initial managed Goal");
        };
        let replace =
            || store.insert_thread_goal(thread_id, "ordinary", ThreadGoalStatus::Active, None);
        assert!(replace().await?.is_none());
        let mut completed = receipt.goal.clone();
        completed.status = ThreadGoalStatus::Complete;
        store.replace_thread_goal_snapshot(&completed).await?;
        assert_eq!(
            store.get_thread_goal_document(thread_id).await?.as_ref(),
            Some(&receipt.document)
        );
        let next = replace().await?.expect("completed Goal can be replaced");
        assert_ne!(next.goal_id, receipt.goal.goal_id);
        assert_eq!(next.mission_revision, receipt.document.mission_revision);
        assert_eq!(store.get_thread_goal_document(thread_id).await?, None);
        let ThreadGoalDocumentCreateOutcome::Replayed(replayed) = create().await? else {
            panic!("replacement must retain the original creation receipt");
        };
        assert_eq!(replayed.goal.goal_id, receipt.goal.goal_id);
        assert_eq!(replayed.document, receipt.document);
        assert_eq!(store.get_thread_goal(thread_id).await?, Some(next));
        assert_eq!(store.get_thread_goal_document(thread_id).await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn budget_updates_preserve_the_attached_mission() -> anyhow::Result<()> {
        use crate::ThreadGoalDocumentCreateOutcome;
        use crate::ThreadGoalStatus;

        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        let store = runtime.thread_goals();
        let ThreadGoalDocumentCreateOutcome::Created(receipt) = store
            .create_initial_thread_goal_document(
                thread_id,
                "initial",
                "digest",
                "managed",
                ThreadGoalStatus::Active,
                None,
                "mission.md",
                "sha",
                10,
            )
            .await?
        else {
            panic!("expected initial managed Goal");
        };
        let mut previous = receipt.goal;
        for (status, budget) in [(None, Some(100)), (Some(ThreadGoalStatus::Paused), None)] {
            let updated = store
                .update_thread_goal(
                    thread_id,
                    GoalUpdate {
                        objective: None,
                        status,
                        token_budget: Some(budget),
                        expected_goal_id: Some(previous.goal_id.clone()),
                    },
                )
                .await?
                .expect("budget update");
            assert_eq!(updated.goal_id, previous.goal_id);
            assert_eq!(updated.token_budget, budget);
            assert_eq!(updated.lifecycle_revision, previous.lifecycle_revision + 1);
            assert_eq!(updated.mission_revision, receipt.document.mission_revision);
            assert_eq!(
                store.get_thread_goal_document(thread_id).await?.as_ref(),
                Some(&receipt.document)
            );
            previous = updated;
        }
        Ok(())
    }

    #[tokio::test]
    async fn document_cas_respects_exhausted_budget() -> anyhow::Result<()> {
        use crate::ThreadGoalStatus;

        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        let store = runtime.thread_goals();
        store
            .replace_thread_goal(thread_id, "managed", ThreadGoalStatus::Active, Some(20))
            .await?;
        let GoalAccountingOutcome::Updated(mut previous) = store
            .account_thread_goal_usage(thread_id, 1, 20, GoalAccountingMode::ActiveOnly, None)
            .await?
        else {
            panic!("expected usage accounting");
        };
        for status in [
            ThreadGoalStatus::Active,
            ThreadGoalStatus::Paused,
            ThreadGoalStatus::Blocked,
            ThreadGoalStatus::Complete,
        ] {
            assert_eq!(previous.status, ThreadGoalStatus::BudgetLimited);
            let updated = store
                .update_thread_goal_document_cas(
                    thread_id,
                    "updated",
                    Some(status),
                    &previous.goal_id,
                    previous.status,
                    previous.mission_revision,
                    previous.lifecycle_revision,
                    "mission.md",
                    "sha",
                    10,
                )
                .await?
                .expect("exact predecessor should update");
            let expected = if status == ThreadGoalStatus::Complete {
                ThreadGoalStatus::Complete
            } else {
                ThreadGoalStatus::BudgetLimited
            };
            assert_eq!(updated.status, expected);
            assert_eq!(updated.tokens_used, 20);
            assert_eq!(updated.token_budget, Some(20));
            assert_eq!(updated.lifecycle_revision, previous.lifecycle_revision + 1);
            assert_eq!(updated.mission_revision, previous.mission_revision + 1);
            previous = updated;
        }
        Ok(())
    }

    #[tokio::test]
    async fn replace_update_and_get_thread_goal() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        let goal = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "optimize the benchmark",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(100_000),
            )
            .await
            .expect("goal replacement should succeed");
        assert_eq!(
            Some(goal.clone()),
            runtime
                .thread_goals()
                .get_thread_goal(thread_id)
                .await
                .unwrap()
        );
        let metadata = runtime
            .get_thread(thread_id)
            .await
            .expect("thread metadata should load")
            .expect("thread should exist");
        assert_eq!(metadata.preview.as_deref(), Some("hello"));

        let updated = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Paused),
                    token_budget: Some(Some(200_000)),
                    expected_goal_id: None,
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("goal should exist");
        let expected = crate::ThreadGoal {
            status: crate::ThreadGoalStatus::Paused,
            token_budget: Some(200_000),
            lifecycle_revision: goal.lifecycle_revision + 1,
            updated_at: updated.updated_at,
            ..goal.clone()
        };
        assert_eq!(expected, updated);

        let replaced = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "ship the new result",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ None,
            )
            .await
            .expect("goal replacement should succeed");
        assert_eq!("ship the new result", replaced.objective);
        assert_eq!(crate::ThreadGoalStatus::Active, replaced.status);
        assert_eq!(None, replaced.token_budget);
        assert_eq!(0, replaced.tokens_used);
        assert_eq!(0, replaced.time_used_seconds);

        assert_eq!(
            Some(replaced),
            runtime
                .thread_goals()
                .delete_thread_goal(thread_id)
                .await
                .unwrap()
        );
        assert_eq!(
            None,
            runtime
                .thread_goals()
                .get_thread_goal(thread_id)
                .await
                .unwrap()
        );
        assert_eq!(
            None,
            runtime
                .thread_goals()
                .delete_thread_goal(thread_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn replace_thread_goal_applies_budget_limit_immediately() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        let replaced = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stay within budget",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(0),
            )
            .await
            .expect("goal replacement should succeed");

        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, replaced.status);
        assert_eq!(Some(0), replaced.token_budget);
        assert_eq!(0, replaced.tokens_used);
        assert_eq!(0, replaced.time_used_seconds);
    }

    #[tokio::test]
    async fn lifecycle_revision_ignores_accounting_but_advances_on_mission_change() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        let goal = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stable mission",
                crate::ThreadGoalStatus::Active,
                None,
            )
            .await
            .unwrap();
        assert_eq!(1, goal.lifecycle_revision);

        let accounted = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                7,
                11,
                GoalAccountingMode::ActiveStatusOnly,
                Some(goal.goal_id.as_str()),
            )
            .await
            .unwrap();
        let accounted = match accounted {
            GoalAccountingOutcome::Updated(goal) => goal,
            GoalAccountingOutcome::Unchanged(_) => panic!("usage should update"),
        };
        assert_eq!(goal.goal_id, accounted.goal_id);
        assert_eq!(goal.lifecycle_revision, accounted.lifecycle_revision);
        assert_eq!(11, accounted.tokens_used);
        assert_eq!(7, accounted.time_used_seconds);

        let edited = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: Some("edited mission".to_string()),
                    status: None,
                    token_budget: None,
                    expected_goal_id: Some(goal.goal_id.clone()),
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(goal.goal_id, edited.goal_id);
        assert_eq!(goal.lifecycle_revision + 1, edited.lifecycle_revision);
    }

    #[tokio::test]
    async fn mission_identity_survives_same_mission_completion() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        let goal = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "complete the admitted task",
                crate::ThreadGoalStatus::Active,
                None,
            )
            .await
            .unwrap();

        let completed = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Complete),
                    token_budget: None,
                    expected_goal_id: Some(goal.goal_id.clone()),
                },
            )
            .await
            .unwrap()
            .unwrap();

        assert_eq!(goal.goal_id, completed.goal_id);
        assert_eq!(goal.objective, completed.objective);
        assert_eq!(goal.mission_revision, completed.mission_revision);
        assert_eq!(goal.lifecycle_revision + 1, completed.lifecycle_revision);
        assert_eq!(crate::ThreadGoalStatus::Complete, completed.status);
    }

    #[tokio::test]
    async fn insert_thread_goal_does_not_replace_existing_goal() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        let inserted = runtime
            .thread_goals()
            .insert_thread_goal(
                thread_id,
                "optimize the benchmark",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(100_000),
            )
            .await
            .expect("goal insertion should succeed")
            .expect("goal should be inserted");

        let duplicate = runtime
            .thread_goals()
            .insert_thread_goal(
                thread_id,
                "replace the benchmark",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(200_000),
            )
            .await
            .expect("duplicate insert should not fail");

        assert_eq!(None, duplicate);
        assert_eq!(
            Some(inserted),
            runtime
                .thread_goals()
                .get_thread_goal(thread_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn insert_thread_goal_applies_budget_limit_immediately() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        let inserted = runtime
            .thread_goals()
            .insert_thread_goal(
                thread_id,
                "stay within budget",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(0),
            )
            .await
            .expect("goal insertion should succeed")
            .expect("goal should be inserted");

        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, inserted.status);
        assert_eq!(Some(0), inserted.token_budget);
        assert_eq!(0, inserted.tokens_used);
        assert_eq!(0, inserted.time_used_seconds);
    }

    #[tokio::test]
    async fn update_thread_goal_ignores_replaced_goal_version() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        let original = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "old objective",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(100),
            )
            .await
            .expect("goal replacement should succeed");
        let replacement = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "new objective",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(10),
            )
            .await
            .expect("goal replacement should succeed");

        let stale_update = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Complete),
                    token_budget: None,
                    expected_goal_id: Some(original.goal_id),
                },
            )
            .await
            .expect("goal update should succeed");

        assert_eq!(None, stale_update);
        assert_eq!(
            Some(replacement.clone()),
            runtime
                .thread_goals()
                .get_thread_goal(thread_id)
                .await
                .expect("goal read should succeed")
        );

        let fresh_update = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Complete),
                    token_budget: None,
                    expected_goal_id: Some(replacement.goal_id),
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("fresh update should match the replacement goal");
        assert_eq!(crate::ThreadGoalStatus::Complete, fresh_update.status);
    }

    #[tokio::test]
    async fn usage_accounting_ignores_replaced_goal_version() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        let original = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "old objective",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(100),
            )
            .await
            .expect("goal replacement should succeed");
        let replacement = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "new objective",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(10),
            )
            .await
            .expect("goal replacement should succeed");

        let outcome = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 5,
                /*token_delta*/ 5,
                GoalAccountingMode::ActiveOnly,
                Some(original.goal_id.as_str()),
            )
            .await
            .expect("usage accounting should succeed");

        let GoalAccountingOutcome::Unchanged(Some(goal)) = outcome else {
            panic!("stale goal version should not be updated");
        };
        assert_ne!(replacement.goal_id, original.goal_id);
        assert_eq!(replacement.created_at, goal.created_at);
        assert_eq!("new objective", goal.objective);
        assert_eq!(0, goal.tokens_used);
        assert_eq!(0, goal.time_used_seconds);
    }

    #[tokio::test]
    async fn update_thread_goal_objective_preserves_usage_and_created_at() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;

        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "draft the report",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(100),
            )
            .await
            .expect("goal replacement should succeed");
        let outcome = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 12,
                /*token_delta*/ 30,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Updated(accounted) = outcome else {
            panic!("active goal should account usage");
        };

        let updated = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: Some("draft the report clearly".to_string()),
                    status: Some(crate::ThreadGoalStatus::Paused),
                    token_budget: Some(Some(200)),
                    expected_goal_id: Some(accounted.goal_id.clone()),
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("goal should exist");
        let expected = crate::ThreadGoal {
            objective: "draft the report clearly".to_string(),
            status: crate::ThreadGoalStatus::Paused,
            token_budget: Some(200),
            mission_revision: accounted.mission_revision + 1,
            lifecycle_revision: accounted.lifecycle_revision + 1,
            updated_at: updated.updated_at,
            ..accounted
        };
        assert_eq!(expected, updated);
    }

    #[tokio::test]
    async fn concurrent_partial_updates_preserve_independent_fields() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "optimize the benchmark",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(100_000),
            )
            .await
            .expect("goal replacement should succeed");

        let status_update = runtime.thread_goals().update_thread_goal(
            thread_id,
            GoalUpdate {
                objective: None,
                status: Some(crate::ThreadGoalStatus::Paused),
                token_budget: None,
                expected_goal_id: None,
            },
        );
        let budget_update = runtime.thread_goals().update_thread_goal(
            thread_id,
            GoalUpdate {
                objective: None,
                status: None,
                token_budget: Some(Some(200_000)),
                expected_goal_id: None,
            },
        );
        let (status_update, budget_update) = tokio::join!(status_update, budget_update);
        status_update.expect("status update should succeed");
        budget_update.expect("budget update should succeed");

        let goal = runtime
            .thread_goals()
            .get_thread_goal(thread_id)
            .await
            .expect("goal read should succeed")
            .expect("goal should exist");
        assert_eq!(crate::ThreadGoalStatus::Paused, goal.status);
        assert_eq!(Some(200_000), goal.token_budget);
    }

    #[tokio::test]
    async fn pause_active_thread_goal_does_not_clobber_terminal_status() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        let goal = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "optimize the benchmark",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(100_000),
            )
            .await
            .expect("goal replacement should succeed");

        let paused = runtime
            .thread_goals()
            .pause_active_thread_goal(thread_id)
            .await
            .expect("active pause should succeed")
            .expect("active goal should be paused");
        let expected = crate::ThreadGoal {
            status: crate::ThreadGoalStatus::Paused,
            lifecycle_revision: goal.lifecycle_revision + 1,
            updated_at: paused.updated_at,
            ..goal
        };
        assert_eq!(expected, paused);

        let complete = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Complete),
                    token_budget: None,
                    expected_goal_id: None,
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("goal should exist");
        let pause_result = runtime
            .thread_goals()
            .pause_active_thread_goal(thread_id)
            .await
            .expect("terminal pause attempt should succeed");
        assert_eq!(None, pause_result);
        assert_eq!(
            Some(complete),
            runtime
                .thread_goals()
                .get_thread_goal(thread_id)
                .await
                .expect("goal read should succeed")
        );
    }

    #[tokio::test]
    async fn usage_limit_active_thread_goal_updates_active_or_budget_limited_goals() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        let goal = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "optimize the benchmark",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ None,
            )
            .await
            .expect("goal replacement should succeed");

        let usage_limited = runtime
            .thread_goals()
            .usage_limit_active_thread_goal(thread_id)
            .await
            .expect("usage limiting should succeed")
            .expect("active goal should become usage limited");
        let expected = crate::ThreadGoal {
            status: crate::ThreadGoalStatus::UsageLimited,
            lifecycle_revision: goal.lifecycle_revision + 1,
            updated_at: usage_limited.updated_at,
            ..goal
        };
        assert_eq!(expected, usage_limited);

        let second_update = runtime
            .thread_goals()
            .usage_limit_active_thread_goal(thread_id)
            .await
            .expect("repeated usage limiting should succeed");
        assert_eq!(None, second_update);

        let budget_limited = runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "keep the usage failure visible",
                crate::ThreadGoalStatus::BudgetLimited,
                /*token_budget*/ Some(1),
            )
            .await
            .expect("goal replacement should succeed");
        let usage_limited = runtime
            .thread_goals()
            .usage_limit_active_thread_goal(thread_id)
            .await
            .expect("usage limiting should succeed")
            .expect("budget-limited goal should become usage limited");
        let expected = crate::ThreadGoal {
            status: crate::ThreadGoalStatus::UsageLimited,
            lifecycle_revision: budget_limited.lifecycle_revision + 1,
            updated_at: usage_limited.updated_at,
            ..budget_limited
        };
        assert_eq!(expected, usage_limited);
    }

    #[tokio::test]
    async fn usage_accounting_updates_active_goals_and_accounts_budget_limited_in_flight_usage() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stay within budget",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(20),
            )
            .await
            .expect("goal replacement should succeed");

        let outcome = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 7,
                /*token_delta*/ 5,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Updated(goal) = outcome else {
            panic!("active goal should be updated");
        };
        assert_eq!(crate::ThreadGoalStatus::Active, goal.status);
        assert_eq!(5, goal.tokens_used);
        assert_eq!(7, goal.time_used_seconds);

        let outcome = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 3,
                /*token_delta*/ 15,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Updated(goal) = outcome else {
            panic!("budget crossing should update the goal");
        };
        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, goal.status);
        assert_eq!(20, goal.tokens_used);
        assert_eq!(10, goal.time_used_seconds);

        let outcome = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 5,
                /*token_delta*/ 5,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Updated(goal) = outcome else {
            panic!("budget-limited goal should still account in-flight active usage");
        };
        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, goal.status);
        assert_eq!(25, goal.tokens_used);
        assert_eq!(15, goal.time_used_seconds);
    }

    #[tokio::test]
    async fn active_status_only_usage_accounting_does_not_update_budget_limited_goals() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stay stopped",
                crate::ThreadGoalStatus::BudgetLimited,
                /*token_budget*/ Some(20),
            )
            .await
            .expect("goal replacement should succeed");

        let outcome = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 5,
                /*token_delta*/ 5,
                GoalAccountingMode::ActiveStatusOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Unchanged(Some(goal)) = outcome else {
            panic!("budget-limited goal should not be updated");
        };
        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, goal.status);
        assert_eq!(0, goal.tokens_used);
        assert_eq!(0, goal.time_used_seconds);
    }

    #[tokio::test]
    async fn stopped_usage_accounting_promotes_paused_goal_over_budget() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stop before overrun",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(20),
            )
            .await
            .expect("goal replacement should succeed");
        runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                crate::GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Paused),
                    token_budget: None,
                    expected_goal_id: None,
                },
            )
            .await
            .expect("goal update should succeed");

        let outcome = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 3,
                /*token_delta*/ 25,
                GoalAccountingMode::ActiveOrStopped,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Updated(goal) = outcome else {
            panic!("stopped goal should account final usage");
        };
        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, goal.status);
        assert_eq!(25, goal.tokens_used);
        assert_eq!(3, goal.time_used_seconds);
    }

    #[tokio::test]
    async fn budget_updates_immediately_stop_active_goals_already_over_budget() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stay within budget",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(100),
            )
            .await
            .expect("goal replacement should succeed");
        runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 1,
                /*token_delta*/ 50,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");

        let lowered = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: None,
                    token_budget: Some(Some(40)),
                    expected_goal_id: None,
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("goal should exist");

        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, lowered.status);
        assert_eq!(Some(40), lowered.token_budget);
        assert_eq!(50, lowered.tokens_used);
    }

    #[tokio::test]
    async fn activating_goal_already_over_budget_keeps_it_budget_limited() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stay within budget",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(40),
            )
            .await
            .expect("goal replacement should succeed");
        runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 1,
                /*token_delta*/ 50,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");

        let reactivated = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: Some("stay within budget, with clearer wording".to_string()),
                    status: Some(crate::ThreadGoalStatus::Active),
                    token_budget: None,
                    expected_goal_id: None,
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("goal should exist");

        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, reactivated.status);
        assert_eq!(
            "stay within budget, with clearer wording",
            reactivated.objective
        );
        assert_eq!(Some(40), reactivated.token_budget);
        assert_eq!(50, reactivated.tokens_used);
    }

    #[tokio::test]
    async fn pausing_budget_limited_goal_preserves_terminal_status() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stay within budget",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(40),
            )
            .await
            .expect("goal replacement should succeed");
        runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 1,
                /*token_delta*/ 50,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");

        let paused = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Paused),
                    token_budget: None,
                    expected_goal_id: None,
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("goal should exist");

        assert_eq!(crate::ThreadGoalStatus::BudgetLimited, paused.status);
        assert_eq!(Some(40), paused.token_budget);
        assert_eq!(50, paused.tokens_used);
    }

    #[tokio::test]
    async fn blocking_budget_limited_goal_preserves_terminal_status() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "stay within budget",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(40),
            )
            .await
            .expect("goal replacement should succeed");
        let outcome = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 1,
                /*token_delta*/ 50,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Updated(budget_limited) = outcome else {
            panic!("budget crossing should update the goal");
        };

        let blocked = runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Blocked),
                    token_budget: None,
                    expected_goal_id: None,
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("goal should exist");

        let expected = crate::ThreadGoal {
            lifecycle_revision: budget_limited.lifecycle_revision + 1,
            updated_at: blocked.updated_at,
            ..budget_limited
        };
        assert_eq!(expected, blocked);
    }

    #[tokio::test]
    async fn usage_accounting_can_finalize_completed_goal_for_completing_turn() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "finish the report",
                crate::ThreadGoalStatus::Complete,
                /*token_budget*/ Some(1_000),
            )
            .await
            .expect("goal replacement should succeed");

        let active_only = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 30,
                /*token_delta*/ 200,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Unchanged(Some(goal)) = active_only else {
            panic!("completed goal should not be updated by active-only accounting");
        };
        assert_eq!(crate::ThreadGoalStatus::Complete, goal.status);
        assert_eq!(0, goal.tokens_used);
        assert_eq!(0, goal.time_used_seconds);

        let completing_turn = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 30,
                /*token_delta*/ 200,
                GoalAccountingMode::ActiveOrComplete,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Updated(goal) = completing_turn else {
            panic!("completed goal should be updated for final accounting");
        };
        assert_eq!(crate::ThreadGoalStatus::Complete, goal.status);
        assert_eq!(200, goal.tokens_used);
        assert_eq!(30, goal.time_used_seconds);
    }

    #[tokio::test]
    async fn usage_accounting_can_finalize_stopped_goal_for_in_flight_turn() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "finish the report",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(1_000),
            )
            .await
            .expect("goal replacement should succeed");
        runtime
            .thread_goals()
            .update_thread_goal(
                thread_id,
                GoalUpdate {
                    objective: None,
                    status: Some(crate::ThreadGoalStatus::Paused),
                    token_budget: None,
                    expected_goal_id: None,
                },
            )
            .await
            .expect("goal update should succeed")
            .expect("goal should exist");

        let active_only = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 30,
                /*token_delta*/ 200,
                GoalAccountingMode::ActiveOnly,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Unchanged(Some(goal)) = active_only else {
            panic!("paused goal should not be updated by active-only accounting");
        };
        assert_eq!(crate::ThreadGoalStatus::Paused, goal.status);
        assert_eq!(0, goal.tokens_used);
        assert_eq!(0, goal.time_used_seconds);

        let in_flight_turn = runtime
            .thread_goals()
            .account_thread_goal_usage(
                thread_id,
                /*time_delta_seconds*/ 30,
                /*token_delta*/ 200,
                GoalAccountingMode::ActiveOrStopped,
                /*expected_goal_id*/ None,
            )
            .await
            .expect("usage accounting should succeed");
        let GoalAccountingOutcome::Updated(goal) = in_flight_turn else {
            panic!("stopped goal should be updated for in-flight accounting");
        };
        assert_eq!(crate::ThreadGoalStatus::Paused, goal.status);
        assert_eq!(200, goal.tokens_used);
        assert_eq!(30, goal.time_used_seconds);
    }

    #[tokio::test]
    async fn usage_accounting_adds_concurrent_token_deltas() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "count every token",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ Some(1_000),
            )
            .await
            .expect("goal replacement should succeed");

        let first = runtime.thread_goals().account_thread_goal_usage(
            thread_id,
            /*time_delta_seconds*/ 4,
            /*token_delta*/ 40,
            GoalAccountingMode::ActiveOnly,
            /*expected_goal_id*/ None,
        );
        let second = runtime.thread_goals().account_thread_goal_usage(
            thread_id,
            /*time_delta_seconds*/ 6,
            /*token_delta*/ 60,
            GoalAccountingMode::ActiveOnly,
            /*expected_goal_id*/ None,
        );
        let (first, second) = tokio::join!(first, second);
        first.expect("first usage accounting should succeed");
        second.expect("second usage accounting should succeed");

        let goal = runtime
            .thread_goals()
            .get_thread_goal(thread_id)
            .await
            .expect("goal read should succeed")
            .expect("goal should exist");
        assert_eq!(100, goal.tokens_used);
        assert_eq!(10, goal.time_used_seconds);
    }

    #[tokio::test]
    async fn deleting_thread_deletes_goal() {
        let runtime = test_runtime().await;
        let thread_id = test_thread_id();
        upsert_test_thread(&runtime, thread_id).await;
        runtime
            .thread_goals()
            .replace_thread_goal(
                thread_id,
                "clean up with the thread",
                crate::ThreadGoalStatus::Active,
                /*token_budget*/ None,
            )
            .await
            .expect("goal replacement should succeed");

        runtime
            .delete_thread(thread_id)
            .await
            .expect("thread deletion should succeed");

        assert_eq!(
            None,
            runtime
                .thread_goals()
                .get_thread_goal(thread_id)
                .await
                .expect("goal read should succeed")
        );
    }
}
