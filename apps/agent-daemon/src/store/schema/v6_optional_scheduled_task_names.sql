-- Databases that already ran v4 still have a NOT NULL constraint on the name.
CREATE TABLE scheduled_run_failures_with_optional_name (
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    task_id BLOB NOT NULL,
    run_id BLOB NOT NULL,
    task_name TEXT,
    problem TEXT NOT NULL,
    failed_at INTEGER NOT NULL,
    deleted_one_time_plan INTEGER NOT NULL CHECK (deleted_one_time_plan IN (0, 1)),
    settings_shortcut TEXT CHECK (settings_shortcut IN ('providers', 'credentials', 'mcp')),
    PRIMARY KEY (bot_id, task_id, run_id),
    UNIQUE (bot_id, run_id)
);
INSERT INTO scheduled_run_failures_with_optional_name
    (rowid, bot_id, task_id, run_id, task_name, problem, failed_at, deleted_one_time_plan, settings_shortcut)
SELECT rowid, bot_id, task_id, run_id, task_name, problem, failed_at, deleted_one_time_plan, settings_shortcut
FROM scheduled_run_failures;
DROP TABLE scheduled_run_failures;
ALTER TABLE scheduled_run_failures_with_optional_name RENAME TO scheduled_run_failures;
CREATE INDEX scheduled_run_failures_by_time ON scheduled_run_failures(bot_id, failed_at DESC);
