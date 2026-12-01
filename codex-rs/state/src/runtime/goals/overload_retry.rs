use super::*;

const MAX_OVERLOAD_RETRY_ATTEMPTS: i64 = 5;

fn retry_from_row(row: &sqlx::sqlite::SqliteRow) -> anyhow::Result<crate::GoalOverloadRetry> {
    Ok(crate::GoalOverloadRetry {
        thread_id: ThreadId::try_from(row.try_get::<String, _>("thread_id")?)?,
        goal_id: row.try_get("goal_id")?,
        mission_revision: row.try_get("mission_revision")?,
        lifecycle_revision: row.try_get("lifecycle_revision")?,
        failed_turn_id: row.try_get("failed_turn_id")?,
        attempt_count: row.try_get("attempt_count")?,
        due_at: epoch_millis_to_datetime(row.try_get("due_at_ms")?)?,
    })
}

const RETRY_SELECT: &str = r#"
SELECT thread_id, goal_id, mission_revision, lifecycle_revision,
       failed_turn_id, attempt_count, due_at_ms
FROM thread_goal_overload_retries WHERE thread_id = ?
"#;

impl GoalStore {
    /// Returns only a retry still authorized by the current active Goal. A
    /// stale row is retained until the next conditional schedule replaces it.
    pub async fn get_thread_goal_overload_retry(
        &self,
        thread_id: ThreadId,
    ) -> anyhow::Result<Option<crate::GoalOverloadRetry>> {
        let row = sqlx::query(
            r#"
SELECT r.thread_id, r.goal_id, r.mission_revision, r.lifecycle_revision,
       r.failed_turn_id, r.attempt_count, r.due_at_ms
FROM thread_goal_overload_retries AS r
JOIN thread_goals AS g ON g.thread_id = r.thread_id
    AND g.goal_id = r.goal_id
    AND g.mission_revision = r.mission_revision
    AND g.lifecycle_revision = r.lifecycle_revision
    AND g.status = 'active'
WHERE r.thread_id = ?
            "#,
        )
        .bind(thread_id.to_string())
        .fetch_optional(self.pool.as_ref())
        .await?;
        row.map(|row| retry_from_row(&row)).transpose()
    }

    /// Atomically schedules or advances an exact retry, conditional on its
    /// active Goal version and the expected previous retry. Replaying the
    /// identical request is harmless; an old snapshot cannot rearm a changed
    /// Goal or replace a retry advanced by a different writer.
    pub async fn schedule_thread_goal_overload_retry(
        &self,
        retry: &crate::GoalOverloadRetry,
        expected_previous: Option<&crate::GoalOverloadRetry>,
    ) -> anyhow::Result<bool> {
        // SQLite stores milliseconds. Normalize before comparing with a
        // previously committed request so a response-loss replay with the
        // caller's original sub-millisecond timestamp remains idempotent.
        let retry = crate::GoalOverloadRetry {
            due_at: epoch_millis_to_datetime(datetime_to_epoch_millis(retry.due_at))?,
            ..retry.clone()
        };
        let retry = &retry;
        if !(1..=MAX_OVERLOAD_RETRY_ATTEMPTS).contains(&retry.attempt_count)
            || retry.failed_turn_id.is_empty()
            || retry.goal_id.is_empty()
            || expected_previous.is_some_and(|previous| {
                previous.thread_id != retry.thread_id
                    || previous.goal_id != retry.goal_id
                    || previous.mission_revision != retry.mission_revision
                    || previous.lifecycle_revision != retry.lifecycle_revision
                    || previous.failed_turn_id == retry.failed_turn_id
                    || previous.attempt_count + 1 != retry.attempt_count
            })
            || (expected_previous.is_none() && retry.attempt_count != 1)
        {
            return Ok(false);
        }

        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let current_goal: bool = sqlx::query_scalar(
            r#"
SELECT EXISTS(SELECT 1 FROM thread_goals
 WHERE thread_id = ? AND goal_id = ?
   AND mission_revision = ? AND lifecycle_revision = ?
   AND status = 'active')
            "#,
        )
        .bind(retry.thread_id.to_string())
        .bind(&retry.goal_id)
        .bind(retry.mission_revision)
        .bind(retry.lifecycle_revision)
        .fetch_one(&mut *transaction)
        .await?;
        if !current_goal {
            transaction.rollback().await?;
            return Ok(false);
        }

        let stored = sqlx::query(RETRY_SELECT)
            .bind(retry.thread_id.to_string())
            .fetch_optional(&mut *transaction)
            .await?
            .map(|row| retry_from_row(&row))
            .transpose()?;
        if stored.as_ref() == Some(retry) {
            transaction.commit().await?;
            return Ok(true);
        }
        let stale = stored.as_ref().is_some_and(|previous| {
            previous.goal_id != retry.goal_id
                || previous.mission_revision != retry.mission_revision
                || previous.lifecycle_revision != retry.lifecycle_revision
        });
        if (stale && expected_previous.is_some())
            || (!stale && stored.as_ref() != expected_previous)
        {
            transaction.rollback().await?;
            return Ok(false);
        }
        sqlx::query(
            r#"
INSERT INTO thread_goal_overload_retries (
 thread_id, goal_id, mission_revision, lifecycle_revision,
 failed_turn_id, attempt_count, due_at_ms
) VALUES (?, ?, ?, ?, ?, ?, ?)
ON CONFLICT(thread_id) DO UPDATE SET
 goal_id = excluded.goal_id,
 mission_revision = excluded.mission_revision,
 lifecycle_revision = excluded.lifecycle_revision,
 failed_turn_id = excluded.failed_turn_id,
 attempt_count = excluded.attempt_count,
 due_at_ms = excluded.due_at_ms
            "#,
        )
        .bind(retry.thread_id.to_string())
        .bind(&retry.goal_id)
        .bind(retry.mission_revision)
        .bind(retry.lifecycle_revision)
        .bind(&retry.failed_turn_id)
        .bind(retry.attempt_count)
        .bind(datetime_to_epoch_millis(retry.due_at))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(true)
    }

    /// Clears only the exact retry observed by the caller. A late failure
    /// callback cannot erase another failed turn's or Goal's retry.
    pub async fn clear_thread_goal_overload_retry(
        &self,
        retry: &crate::GoalOverloadRetry,
    ) -> anyhow::Result<bool> {
        let result = sqlx::query(
            r#"
DELETE FROM thread_goal_overload_retries
WHERE thread_id = ? AND goal_id = ?
  AND mission_revision = ? AND lifecycle_revision = ?
  AND failed_turn_id = ? AND attempt_count = ? AND due_at_ms = ?
            "#,
        )
        .bind(retry.thread_id.to_string())
        .bind(&retry.goal_id)
        .bind(retry.mission_revision)
        .bind(retry.lifecycle_revision)
        .bind(&retry.failed_turn_id)
        .bind(retry.attempt_count)
        .bind(datetime_to_epoch_millis(retry.due_at))
        .execute(self.pool.as_ref())
        .await?;
        Ok(result.rows_affected() == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqliteConfig;
    use crate::runtime::test_support::test_thread_metadata;
    use crate::runtime::test_support::unique_temp_dir;
    use codex_utils_absolute_path::test_support::PathExt;

    #[tokio::test]
    async fn overload_retry_survives_reopen_and_rejects_stale_and_unbounded_writes() {
        let result: anyhow::Result<()> = async {
            let home = unique_temp_dir();
            let thread_id = ThreadId::from_string("00000000-0000-0000-0000-000000000127")?;
            let runtime = StateRuntime::init(
                SqliteConfig::new_for_testing(home.as_path().abs()),
                "test-provider".to_string(),
            )
            .await?;
            runtime
                .upsert_thread(&test_thread_metadata(
                    runtime.sqlite().home(),
                    thread_id,
                    home.join("workspace"),
                ))
                .await?;
            let goal = runtime
                .thread_goals()
                .replace_thread_goal(thread_id, "finish", crate::ThreadGoalStatus::Active, None)
                .await?;
            let first = crate::GoalOverloadRetry {
                thread_id,
                goal_id: goal.goal_id,
                mission_revision: goal.mission_revision,
                lifecycle_revision: goal.lifecycle_revision,
                failed_turn_id: "failed-turn-one".to_string(),
                attempt_count: 1,
                due_at: Utc::now(),
            };
            // Persisted SQLite precision is milliseconds.
            let first = crate::GoalOverloadRetry {
                due_at: epoch_millis_to_datetime(datetime_to_epoch_millis(first.due_at))?,
                ..first
            };
            let store = runtime.thread_goals();
            assert!(
                !store
                    .schedule_thread_goal_overload_retry(
                        &crate::GoalOverloadRetry {
                            attempt_count: 2,
                            ..first.clone()
                        },
                        None,
                    )
                    .await?
            );
            assert!(
                store
                    .schedule_thread_goal_overload_retry(&first, None)
                    .await?
            );
            assert!(
                store
                    .schedule_thread_goal_overload_retry(&first, None)
                    .await?
            );
            assert_eq!(
                store.get_thread_goal_overload_retry(thread_id).await?,
                Some(first.clone())
            );

            runtime.close().await;
            drop(runtime);
            let runtime = StateRuntime::init(
                SqliteConfig::new_for_testing(home.as_path().abs()),
                "test-provider".to_string(),
            )
            .await?;
            let store = runtime.thread_goals();
            assert_eq!(
                store.get_thread_goal_overload_retry(thread_id).await?,
                Some(first.clone())
            );
            let second = crate::GoalOverloadRetry {
                failed_turn_id: "failed-turn-two".to_string(),
                attempt_count: 2,
                due_at: first.due_at + chrono::Duration::seconds(5),
                ..first.clone()
            };
            assert!(
                store
                    .schedule_thread_goal_overload_retry(&second, Some(&first))
                    .await?
            );
            assert!(!store.clear_thread_goal_overload_retry(&first).await?);
            assert!(
                !store
                    .schedule_thread_goal_overload_retry(&first, None)
                    .await?
            );
            let duplicate_failure = crate::GoalOverloadRetry {
                attempt_count: 3,
                ..second.clone()
            };
            assert!(
                !store
                    .schedule_thread_goal_overload_retry(&duplicate_failure, Some(&second))
                    .await?
            );
            let excessive = crate::GoalOverloadRetry {
                attempt_count: 6,
                ..second.clone()
            };
            assert!(
                !store
                    .schedule_thread_goal_overload_retry(&excessive, Some(&second))
                    .await?
            );

            store.pause_active_thread_goal(thread_id).await?;
            assert_eq!(store.get_thread_goal_overload_retry(thread_id).await?, None);
            assert!(
                !store
                    .schedule_thread_goal_overload_retry(&second, Some(&first))
                    .await?
            );

            let replacement = store
                .replace_thread_goal(
                    thread_id,
                    "different",
                    crate::ThreadGoalStatus::Active,
                    None,
                )
                .await?;
            assert_eq!(store.get_thread_goal_overload_retry(thread_id).await?, None);
            assert!(
                !store
                    .schedule_thread_goal_overload_retry(&second, Some(&first))
                    .await?
            );
            let next = crate::GoalOverloadRetry {
                goal_id: replacement.goal_id,
                mission_revision: replacement.mission_revision,
                lifecycle_revision: replacement.lifecycle_revision,
                failed_turn_id: "failed-turn-three".to_string(),
                attempt_count: 1,
                ..second.clone()
            };
            assert!(
                store
                    .schedule_thread_goal_overload_retry(&next, None)
                    .await?
            );
            assert!(
                !store
                    .schedule_thread_goal_overload_retry(
                        &crate::GoalOverloadRetry {
                            attempt_count: 2,
                            ..next.clone()
                        },
                        None,
                    )
                    .await?
            );
            assert!(!store.clear_thread_goal_overload_retry(&second).await?);
            assert_eq!(
                store.get_thread_goal_overload_retry(thread_id).await?,
                Some(next.clone())
            );
            assert!(store.clear_thread_goal_overload_retry(&next).await?);
            assert_eq!(store.get_thread_goal_overload_retry(thread_id).await?, None);
            Ok(())
        }
        .await;
        result.expect("durable overload retry test should succeed");
    }
}
