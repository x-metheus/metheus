-- The database keeps its own fingerprint key so matching survives restarts and backup restore.
CREATE TABLE recovery_fingerprint_key (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    key BLOB NOT NULL CHECK (length(key) = 32)
);

CREATE TABLE external_effect_guards (
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    call_id BLOB NOT NULL,
    effect_key TEXT NOT NULL,
    source_message_id INTEGER,
    state TEXT NOT NULL CHECK (state IN ('in_flight', 'outcome_unknown')),
    PRIMARY KEY (bot_id, call_id)
);
CREATE INDEX external_effect_guards_by_effect ON external_effect_guards(effect_key);

CREATE TABLE completed_effect_receipts (
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('turn', 'scheduled_run')),
    owner_id BLOB NOT NULL,
    effect_key TEXT NOT NULL,
    completed_at INTEGER NOT NULL,
    PRIMARY KEY (bot_id, owner_kind, owner_id, effect_key)
);

-- A terminal failure is independent of the plan. One-time plans are deleted at settlement.
CREATE TABLE scheduled_run_failures (
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    task_id BLOB NOT NULL,
    run_id BLOB NOT NULL,
    task_name TEXT NOT NULL,
    problem TEXT NOT NULL,
    failed_at INTEGER NOT NULL,
    deleted_one_time_plan INTEGER NOT NULL CHECK (deleted_one_time_plan IN (0, 1)),
    settings_shortcut TEXT CHECK (settings_shortcut IN ('providers', 'credentials', 'mcp')),
    PRIMARY KEY (bot_id, task_id, run_id),
    UNIQUE (bot_id, run_id)
);
CREATE INDEX scheduled_run_failures_by_time ON scheduled_run_failures(bot_id, failed_at DESC);
