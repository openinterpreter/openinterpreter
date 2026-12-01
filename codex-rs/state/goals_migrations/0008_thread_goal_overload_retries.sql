-- A bounded, restart-durable retry belongs to one exact active Goal version.
-- Replacing a Goal cannot inherit an earlier failed turn's retry.
CREATE TABLE thread_goal_overload_retries (
    thread_id TEXT PRIMARY KEY NOT NULL,
    goal_id TEXT NOT NULL,
    mission_revision INTEGER NOT NULL,
    lifecycle_revision INTEGER NOT NULL,
    failed_turn_id TEXT NOT NULL CHECK(length(failed_turn_id) > 0),
    attempt_count INTEGER NOT NULL CHECK(attempt_count BETWEEN 1 AND 5),
    due_at_ms INTEGER NOT NULL
);
