//! A runtime home written by the previous fork runtime must open without a
//! reset, without re-dispatching its queue admissions, and with its Goal
//! revision counters intact.
//!
//! The previous runtime's schema is exactly: state migrations 0001-0055,
//! goals 0001-0008 and queue 0001-0004. The first 55 state migrations of this
//! tree are byte-identical to it, and the goals and queue files are carried
//! byte for byte (`carried_migrations_keep_their_recorded_checksums`).

use super::MIGRATION_BACKUP_DIR_NAME;
use crate::GoalAccountingMode;
use crate::GoalAccountingOutcome;
use crate::GoalUpdate;
use crate::SqliteConfig;
use crate::StateRuntime;
use crate::ThreadGoalStatus;
use crate::migrations::GOALS_MIGRATOR;
use crate::migrations::QUEUE_MIGRATOR;
use crate::migrations::STATE_MIGRATOR;
use codex_protocol::ThreadId;
use codex_utils_absolute_path::test_support::PathExt;
use pretty_assertions::assert_eq;
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use std::borrow::Cow;
use std::path::Path;
use std::path::PathBuf;

const PREVIOUS_STATE_VERSION: i64 = 55;
const PREVIOUS_GOALS_VERSION: i64 = 8;
const PREVIOUS_QUEUE_VERSION: i64 = 4;

fn migrator_through(base: &Migrator, version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            base.migrations
                .iter()
                .filter(|migration| migration.version <= version)
                .cloned()
                .collect(),
        ),
        ignore_missing: false,
        locking: base.locking,
        no_tx: base.no_tx,
        table_name: base.table_name.clone(),
        create_schemas: base.create_schemas.clone(),
    }
}

async fn open_pool(path: &Path) -> SqlitePool {
    let home = path.parent().expect("database directory");
    SqliteConfig::new_for_testing(home.abs())
        .open_read_write_pool(path)
        .await
        .expect("database opens")
}

async fn previous_runtime_pool(path: &Path, base: &Migrator, version: i64) -> SqlitePool {
    let pool = open_pool(path).await;
    migrator_through(base, version)
        .run(&pool)
        .await
        .expect("previous runtime migrations apply");
    pool
}

async fn applied_migrations(pool: &SqlitePool) -> Vec<(i64, Vec<u8>)> {
    sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .expect("migration history")
}

struct PreviousHome {
    _dir: scopeguard::ScopeGuard<PathBuf, fn(PathBuf)>,
    sqlite: SqliteConfig,
    thread_id: ThreadId,
    goal_id: String,
    pending_id: String,
    retained_ids: Vec<(String, &'static str)>,
    goals_history: Vec<(i64, Vec<u8>)>,
    queue_history: Vec<(i64, Vec<u8>)>,
}

/// Write a home with the previous runtime's schema and representative rows.
async fn previous_home() -> PreviousHome {
    let home = crate::runtime::test_support::unique_temp_dir();
    tokio::fs::create_dir_all(&home).await.expect("home");
    let dir: scopeguard::ScopeGuard<PathBuf, fn(PathBuf)> =
        scopeguard::guard(home.clone(), |home| {
            let _ = std::fs::remove_dir_all(home);
        });
    let sqlite = SqliteConfig::new_for_testing(home.as_path().abs());
    let thread_id = ThreadId::new();
    let thread = thread_id.to_string();
    let goal_id = "8f0b6f2e-4a51-4d0c-9a8e-2b8f4f1d9c11".to_string();

    let state = previous_runtime_pool(
        &sqlite.state_db_path(),
        &STATE_MIGRATOR,
        PREVIOUS_STATE_VERSION,
    )
    .await;
    sqlx::query(
        r#"
INSERT INTO threads (
    id, rollout_path, created_at, updated_at, source, model_provider, cwd,
    title, name, preview, sandbox_policy, approval_mode, first_user_message
) VALUES (?, '/tmp/rollout.jsonl', 1700000000, 1700000100, 'cli', 'openai', '/tmp',
    'existing work', 'existing name', 'existing preview', 'read-only', 'on-request', 'hello')
        "#,
    )
    .bind(&thread)
    .execute(&state)
    .await
    .expect("thread row");
    state.close().await;

    let goals = previous_runtime_pool(
        &sqlite.goals_db_path(),
        &GOALS_MIGRATOR,
        PREVIOUS_GOALS_VERSION,
    )
    .await;
    sqlx::query(
        r#"
INSERT INTO thread_goals (
    thread_id, goal_id, objective, status, token_budget, tokens_used, time_used_seconds,
    created_at_ms, updated_at_ms, lifecycle_revision, mission_revision
) VALUES (?, ?, 'keep the mission', 'active', 100000, 4200, 360, 1700000000000,
    1700000100000, 12, 7)
        "#,
    )
    .bind(&thread)
    .bind(&goal_id)
    .execute(&goals)
    .await
    .expect("goal row");
    sqlx::query(
        r#"
INSERT INTO thread_goal_documents (
    thread_id, mission_revision, path, sha256, byte_length, updated_at_ms
) VALUES (?, 7, 'goal-documents/mission.md', 'abc123', 42, 1700000100000)
        "#,
    )
    .bind(&thread)
    .execute(&goals)
    .await
    .expect("goal document row");
    sqlx::query(
        r#"
INSERT INTO thread_goal_creation_receipts (
    thread_id, creation_id, request_digest, goal_id, objective, status, token_budget,
    tokens_used, time_used_seconds, mission_revision, lifecycle_revision, created_at_ms,
    updated_at_ms, document_path, document_sha256, document_byte_length, document_updated_at_ms
) VALUES (?, 'creation-1', 'digest', ?, 'keep the mission', 'active', 100000, 0, 0, 1, 1,
    1700000000000, 1700000000000, 'goal-documents/mission.md', 'abc123', 42, 1700000000000)
        "#,
    )
    .bind(&thread)
    .bind(&goal_id)
    .execute(&goals)
    .await
    .expect("creation receipt row");
    sqlx::query(
        r#"
INSERT INTO thread_goal_overload_retries (
    thread_id, goal_id, mission_revision, lifecycle_revision, failed_turn_id,
    attempt_count, due_at_ms
) VALUES (?, ?, 7, 12, 'turn-9', 1, 1700000200000)
        "#,
    )
    .bind(&thread)
    .bind(&goal_id)
    .execute(&goals)
    .await
    .expect("overload retry row");
    let goals_history = applied_migrations(&goals).await;
    goals.close().await;

    let queue = previous_runtime_pool(
        &sqlite.queue_db_path(),
        &QUEUE_MIGRATOR,
        PREVIOUS_QUEUE_VERSION,
    )
    .await;
    let pending_id = "00000000-0000-7000-8000-000000000000".to_string();
    let rows = [
        (pending_id.as_str(), 0, None, "pending", "queue"),
        (
            "00000000-0000-7000-8000-000000000001",
            1,
            Some("a-1"),
            "dispatched",
            "queue",
        ),
        (
            "00000000-0000-7000-8000-000000000002",
            2,
            Some("a-2"),
            "blocked",
            "queue",
        ),
        (
            "00000000-0000-7000-8000-000000000003",
            3,
            Some("a-3"),
            "starting",
            "queue",
        ),
        (
            "00000000-0000-7000-8000-000000000004",
            4,
            Some("a-4"),
            "pending",
            "steer",
        ),
    ];
    for (id, order, admission_id, state, mode) in rows {
        sqlx::query(
            r#"
INSERT INTO queued_items (
    id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms,
    admission_id, admission_state, admission_dispatch_mode, dispatch_turn_id
) VALUES (?, ?, ?, ?, 1700000000000, 1700000000000, ?, ?, ?, ?)
            "#,
        )
        .bind(id)
        .bind(&thread)
        .bind(format!(r#"{{"UserInput":{{"client_id":"{id}"}}}}"#))
        .bind(order)
        .bind(admission_id)
        .bind(state)
        .bind(mode)
        .bind((state == "dispatched").then_some("turn-1"))
        .execute(&queue)
        .await
        .expect("queue row");
    }
    let retained_ids = rows[1..]
        .iter()
        .map(|(id, _, _, state, _)| ((*id).to_string(), *state))
        .collect();
    let queue_history = applied_migrations(&queue).await;
    queue.close().await;

    PreviousHome {
        _dir: dir,
        sqlite,
        thread_id,
        goal_id,
        pending_id,
        retained_ids,
        goals_history,
        queue_history,
    }
}

fn backup_dirs(home: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(home.join(MIGRATION_BACKUP_DIR_NAME)) else {
        return Vec::new();
    };
    let mut dirs: Vec<_> = entries.map(|entry| entry.expect("entry").path()).collect();
    dirs.sort();
    dirs
}

#[tokio::test]
async fn previous_runtime_home_opens_without_reset_or_redispatch() {
    let home = previous_home().await;
    let runtime = StateRuntime::init(home.sqlite.clone(), "openai".to_string())
        .await
        .expect("previous home opens");

    // Nothing reset: the thread, the Goal and its document rows survive, and
    // no corruption backup-and-rebuild happened.
    let thread = runtime
        .get_thread(home.thread_id)
        .await
        .expect("thread read")
        .expect("thread survives");
    assert_eq!(thread.name.as_deref(), Some("existing name"));
    assert!(!home.sqlite.home().join("db-backups").exists());

    let goal = runtime
        .thread_goals()
        .get_thread_goal(home.thread_id)
        .await
        .expect("goal read")
        .expect("goal survives");
    assert_eq!(goal.goal_id, home.goal_id);
    assert_eq!(goal.objective, "keep the mission");
    assert_eq!(goal.status, ThreadGoalStatus::Active);
    assert_eq!(goal.token_budget, Some(100_000));
    assert_eq!(goal.tokens_used, 4_200);
    assert_eq!(goal.time_used_seconds, 360);
    assert_eq!((goal.mission_revision, goal.lifecycle_revision), (7, 12));

    let goals = open_pool(&home.sqlite.goals_db_path()).await;
    for table in [
        "thread_goal_documents",
        "thread_goal_creation_receipts",
        "thread_goal_overload_retries",
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&goals)
                .await
                .expect("count");
        assert_eq!(count, 1, "{table}");
    }
    assert_eq!(applied_migrations(&goals).await, home.goals_history);

    // Nothing re-dispatched: only the pending queue-mode row is visible to
    // listing and to the dispatcher (which takes the first listed row).
    let queue = runtime.thread_queue();
    let listed = queue
        .list_page(home.thread_id, /*offset*/ 0, /*limit*/ 10)
        .await
        .expect("list");
    assert_eq!(
        listed.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec![home.pending_id.as_str()]
    );
    for (id, _) in &home.retained_ids {
        assert_eq!(
            queue
                .update(home.thread_id, id, r#"{"edited":true}"#)
                .await
                .expect("update"),
            None,
            "{id} must not be editable"
        );
    }
    let queue_pool = open_pool(&home.sqlite.queue_db_path()).await;
    let states: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, admission_state FROM queued_items WHERE id != ? ORDER BY queue_order",
    )
    .bind(&home.pending_id)
    .fetch_all(&queue_pool)
    .await
    .expect("retained rows");
    assert_eq!(
        states,
        home.retained_ids
            .iter()
            .map(|(id, state)| (id.clone(), (*state).to_string()))
            .collect::<Vec<_>>()
    );
    assert_eq!(applied_migrations(&queue_pool).await, home.queue_history);

    // Reordering the visible rows cannot collide with retained positions, and
    // new messages queue after every retained row.
    queue
        .reorder(home.thread_id, std::slice::from_ref(&home.pending_id))
        .await
        .expect("reorder around retained rows");
    let added = queue
        .enqueue(home.thread_id, r#"{"next":true}"#)
        .await
        .expect("enqueue");
    let listed = queue
        .list_page(home.thread_id, /*offset*/ 0, /*limit*/ 10)
        .await
        .expect("list");
    assert_eq!(
        listed.iter().map(|row| row.id.clone()).collect::<Vec<_>>(),
        vec![home.pending_id.clone(), added.id]
    );

    // The forward migration of the state database was preceded by a backup
    // holding the previous rows; goals and queue had nothing pending.
    let backups = backup_dirs(home.sqlite.home());
    assert_eq!(backups.len(), 1);
    let names: Vec<_> = std::fs::read_dir(&backups[0])
        .expect("backup dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("state_5.sqlite")]);
    let backup = open_pool(&backups[0].join("state_5.sqlite")).await;
    let (threads, version): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM threads), (SELECT MAX(version) FROM _sqlx_migrations)",
    )
    .fetch_one(&backup)
    .await
    .expect("backup contents");
    assert_eq!((threads, version), (1, PREVIOUS_STATE_VERSION));
    backup.close().await;
    goals.close().await;
    queue_pool.close().await;

    // A second open is current: no further backup.
    let reopened = StateRuntime::init(home.sqlite.clone(), "openai".to_string())
        .await
        .expect("reopen");
    assert_eq!(backup_dirs(home.sqlite.home()).len(), 1);
    reopened.close().await;
    runtime.close().await;
}

#[tokio::test]
async fn previous_runtime_goal_revisions_keep_advancing() {
    let home = previous_home().await;
    let runtime = StateRuntime::init(home.sqlite.clone(), "openai".to_string())
        .await
        .expect("previous home opens");
    let goals = runtime.thread_goals();
    let revisions = |goal: &crate::ThreadGoal| (goal.mission_revision, goal.lifecycle_revision);

    // Accounting changes neither revision.
    let GoalAccountingOutcome::Updated(accounted) = goals
        .account_thread_goal_usage(
            home.thread_id,
            /*time_delta_seconds*/ 5,
            /*token_delta*/ 10,
            GoalAccountingMode::ActiveStatusOnly,
            Some(home.goal_id.as_str()),
        )
        .await
        .expect("accounting")
    else {
        panic!("active goal accounts usage");
    };
    assert_eq!(revisions(&accounted), (7, 12));

    // A status change advances only the lifecycle revision.
    let paused = goals
        .update_thread_goal(
            home.thread_id,
            GoalUpdate {
                objective: None,
                status: Some(ThreadGoalStatus::Paused),
                token_budget: None,
                expected_goal_id: Some(home.goal_id.clone()),
            },
        )
        .await
        .expect("pause")
        .expect("goal");
    assert_eq!(revisions(&paused), (7, 13));

    // A stale compare-and-set is refused; a current one applies and an
    // objective edit advances both revisions.
    let stale = goals
        .update_thread_goal_cas(
            home.thread_id,
            GoalUpdate {
                objective: Some("stale edit".to_string()),
                status: None,
                token_budget: None,
                expected_goal_id: None,
            },
            &home.goal_id,
            ThreadGoalStatus::Paused,
            /*expected_mission_revision*/ 7,
            /*expected_lifecycle_revision*/ 12,
        )
        .await
        .expect("stale cas");
    assert_eq!(stale, None);
    let edited = goals
        .update_thread_goal_cas(
            home.thread_id,
            GoalUpdate {
                objective: Some("sharpen the mission".to_string()),
                status: Some(ThreadGoalStatus::Active),
                token_budget: None,
                expected_goal_id: None,
            },
            &home.goal_id,
            ThreadGoalStatus::Paused,
            /*expected_mission_revision*/ 7,
            /*expected_lifecycle_revision*/ 13,
        )
        .await
        .expect("cas")
        .expect("current snapshot applies");
    assert_eq!(edited.goal_id, home.goal_id);
    assert_eq!(edited.objective, "sharpen the mission");
    assert_eq!(edited.status, ThreadGoalStatus::Active);
    assert_eq!(revisions(&edited), (8, 14));

    // Interruption-driven pauses advance the lifecycle revision.
    let usage_limited = goals
        .usage_limit_active_thread_goal(home.thread_id)
        .await
        .expect("usage limit")
        .expect("goal");
    assert_eq!(revisions(&usage_limited), (8, 15));

    // A forked thread inherits the exact counters.
    let fork_id = ThreadId::new();
    let mut inherited = usage_limited.clone();
    inherited.thread_id = fork_id;
    goals
        .replace_thread_goal_snapshot(&inherited)
        .await
        .expect("snapshot");
    let fork_goal = goals
        .get_thread_goal(fork_id)
        .await
        .expect("fork read")
        .expect("fork goal");
    assert_eq!(revisions(&fork_goal), (8, 15));

    // A CAS delete with the full snapshot removes the Goal and its document.
    let deleted = goals
        .delete_thread_goal_cas(
            home.thread_id,
            &home.goal_id,
            ThreadGoalStatus::UsageLimited,
            /*expected_mission_revision*/ 8,
            /*expected_lifecycle_revision*/ 15,
        )
        .await
        .expect("cas delete")
        .expect("deleted");
    assert_eq!(revisions(&deleted), (8, 15));
    let goals_pool = open_pool(&home.sqlite.goals_db_path()).await;
    let documents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM thread_goal_documents")
        .fetch_one(&goals_pool)
        .await
        .expect("documents");
    assert_eq!(documents, 0);
    goals_pool.close().await;

    // A new Goal starts both counters at 1, as the previous runtime did.
    let fresh = goals
        .replace_thread_goal(
            home.thread_id,
            "next mission",
            ThreadGoalStatus::Active,
            /*token_budget*/ None,
        )
        .await
        .expect("replace");
    assert_eq!(revisions(&fresh), (1, 1));
    runtime.close().await;
}

/// Decision 9: the carried migrations keep the checksums the previous runtime
/// recorded. A future upstream goals or queue migration with one of these
/// numbers fails here; ours must then be renumbered with an old-home test.
#[test]
fn carried_migrations_keep_their_recorded_checksums() {
    let expected = [
        (
            &GOALS_MIGRATOR,
            3,
            "bc769965836ea4019a3e9c01009bbaf739656c80982647d7f41fd3a8a00a9a70f8eb935f8a35d2daa3ccdc1b4b7a0ca7",
        ),
        (
            &GOALS_MIGRATOR,
            4,
            "ab4ca313ce2f60f868133d89e26b8fb210a6c2629c4286983d72df27f2fb55b6fe21221847bc47de605277e5f702c106",
        ),
        (
            &GOALS_MIGRATOR,
            5,
            "cbeeffd8a4a7e5911afbee0d24971704f5658d8d8a1d2018e6dfbcd9a5ac4e14b48c739bf5cf55d5056cfa7d5ce801bf",
        ),
        (
            &GOALS_MIGRATOR,
            6,
            "6d06a13a371cf6c8bcd14454513dafe9d2e4e4ee089d9f5a289ef74de29d6575b6c93b84d5b1393a4395e2bf2de587c9",
        ),
        (
            &GOALS_MIGRATOR,
            7,
            "532bb1dd0b36b20856162ef36e27d826ac7f9fe7f158017c7f15f275489ce39aff5d106c60f2244aa1e389cb1b8df790",
        ),
        (
            &GOALS_MIGRATOR,
            8,
            "f98d205a5d96c8433959e764f58699d0b89bb2c4c31cfe34276c14ec5e885e72c32d6438ac15769ef9953901b8557e25",
        ),
        (
            &QUEUE_MIGRATOR,
            3,
            "20bbc3ac1576eddcbfc2c3704b02a6482d6c2cb82911ba3126663c942f4ffcd15d21eccc3df30bce84dfe71303748e68",
        ),
        (
            &QUEUE_MIGRATOR,
            4,
            "112ef9f992a0b0a82af3d2dfe6b50faf4ddf41abc746c95355a6992b0e7d7e583e6bdfa65de57acc07133381b50c735d",
        ),
    ];
    for (migrator, version, checksum) in expected {
        let migration = migrator
            .iter()
            .find(|migration| migration.version == version)
            .unwrap_or_else(|| panic!("migration {version} is carried"));
        let actual: String = migration
            .checksum
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(actual, checksum, "migration {version}");
    }
    assert_eq!(GOALS_MIGRATOR.iter().map(|m| m.version).max(), Some(8));
    assert_eq!(QUEUE_MIGRATOR.iter().map(|m| m.version).max(), Some(4));
}

#[tokio::test]
async fn new_database_and_current_database_take_no_backup() {
    let home = crate::runtime::test_support::unique_temp_dir();
    tokio::fs::create_dir_all(&home).await.expect("home");
    let _cleanup = scopeguard::guard(home.clone(), |home| {
        let _ = std::fs::remove_dir_all(home);
    });
    let sqlite = SqliteConfig::new_for_testing(home.as_path().abs());
    let runtime = StateRuntime::init(sqlite.clone(), "openai".to_string())
        .await
        .expect("fresh home");
    runtime.close().await;
    let runtime = StateRuntime::init(sqlite.clone(), "openai".to_string())
        .await
        .expect("current home");
    runtime.close().await;
    assert_eq!(backup_dirs(sqlite.home()), Vec::<PathBuf>::new());
}
