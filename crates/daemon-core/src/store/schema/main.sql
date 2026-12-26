-- Bots, Message History, and attachments
CREATE TABLE spaces (
    position INTEGER PRIMARY KEY,
    id BLOB NOT NULL UNIQUE,
    name TEXT NOT NULL
);

CREATE TABLE bots (
    id BLOB PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    duties TEXT,
    avatar TEXT,
    position INTEGER NOT NULL DEFAULT 0,
    pin_position INTEGER,
    space BLOB REFERENCES spaces(id)
);

CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    bot_id BLOB NOT NULL REFERENCES bots(id),
    role INTEGER NOT NULL CHECK (role IN (0, 1, 2)),
    text TEXT NOT NULL CHECK (role != 2 OR text = ''),
    created_at INTEGER NOT NULL -- Unix milliseconds
);

CREATE UNIQUE INDEX messages_by_bot ON messages(bot_id, id);

-- The marker must survive the Bot until its Library and private files are gone.
CREATE TABLE pending_library_deletions (
    bot_id BLOB PRIMARY KEY NOT NULL CHECK (length(bot_id) = 16)
) STRICT;

-- Written with the message, cleared after projection into knowledge.db.
CREATE TABLE pending_library_submissions (
    message_id INTEGER NOT NULL,
    bot_id BLOB NOT NULL,
    asset_id BLOB NOT NULL CHECK (length(asset_id) = 16),
    PRIMARY KEY (message_id, asset_id),
    FOREIGN KEY (bot_id, message_id) REFERENCES messages(bot_id, id) ON DELETE CASCADE
) STRICT;

CREATE TABLE message_order (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    high_water INTEGER NOT NULL
);
INSERT INTO message_order (one, high_water) VALUES (1, 0);

CREATE TRIGGER advance_message_order AFTER INSERT ON messages BEGIN
    UPDATE message_order SET high_water = max(high_water, NEW.id) WHERE one = 1;
END;

CREATE TABLE message_requests (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    request_id BLOB NOT NULL,
    UNIQUE (bot_id, request_id)
);

CREATE TABLE message_cards (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    cards TEXT NOT NULL
);

CREATE VIRTUAL TABLE recall_fts USING fts5(
    tokens,
    tokenize = 'unicode61 remove_diacritics 2 tokenchars ''_'''
);

CREATE TABLE recall_vectors (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    revision TEXT NOT NULL,
    embedding BLOB NOT NULL
);

CREATE TABLE attachments (
    id BLOB PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    media_type TEXT NOT NULL
);

CREATE TABLE message_attachments (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    attachment_id BLOB NOT NULL REFERENCES attachments(id),
    PRIMARY KEY (message_id, position)
);

CREATE INDEX message_attachments_by_attachment
    ON message_attachments(attachment_id);

CREATE TRIGGER remove_unreferenced_attachment
AFTER DELETE ON message_attachments
WHEN NOT EXISTS (
    SELECT 1 FROM message_attachments WHERE attachment_id = OLD.attachment_id
)
BEGIN
    DELETE FROM attachments WHERE id = OLD.attachment_id;
END;

-- Conversation events, work, and Timeline
CREATE TABLE conversation_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    data TEXT NOT NULL
);

CREATE INDEX conversation_events_by_bot ON conversation_events(bot_id, id);

CREATE INDEX conversation_live_events ON conversation_events(id)
WHERE name IN ('device_notification', 'credential_request', 'bot');

-- Conversation evidence survives Library changes. Opening a citation requires
-- current authorization for the exact document revision.
CREATE TABLE message_citations (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    citations TEXT NOT NULL CHECK (json_valid(citations))
) STRICT;

-- Keep the cap and cancellation even if a recipient is later deleted.
CREATE TABLE collaboration_groups (
    action INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    targets INTEGER NOT NULL CHECK (targets BETWEEN 1 AND 3),
    closed INTEGER NOT NULL DEFAULT 0 CHECK (closed IN (0, 1))
) STRICT;

-- One target per originating user action. The immutable scope and lifecycle
-- stay private to the Conversation store, outside messages and Recall.
CREATE TABLE collaboration_requests (
    id BLOB PRIMARY KEY CHECK (length(id) = 16),
    sender BLOB NOT NULL,
    action INTEGER NOT NULL,
    recipient BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    scope TEXT NOT NULL CHECK (json_valid(scope)),
    progress TEXT NOT NULL CHECK (json_valid(progress)),
    version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
    UNIQUE (action, recipient),
    FOREIGN KEY (sender, action) REFERENCES messages(bot_id, id) ON DELETE CASCADE,
    CHECK (sender <> recipient)
) STRICT;
CREATE INDEX collaboration_by_state ON collaboration_requests(json_extract(progress, '$.state.kind'));
CREATE INDEX collaboration_by_recipient ON collaboration_requests(recipient);
CREATE INDEX collaboration_by_sender ON collaboration_requests(sender, action);

-- A lost paired reply can be retried against the original displayed version.
CREATE TABLE collaboration_actions (
    request BLOB NOT NULL REFERENCES collaboration_requests(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    bot BLOB NOT NULL,
    decision TEXT NOT NULL,
    PRIMARY KEY (request, version)
) STRICT;

CREATE TABLE conversation_work (
    work_id INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id INTEGER UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    kind TEXT NOT NULL DEFAULT 'message' CHECK (kind IN ('message', 'answer', 'report')),
    request_id BLOB REFERENCES collaboration_requests(id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN (
        'queued', 'running', 'waiting', 'completed', 'failed', 'interrupted'
    )),
    problem TEXT,
    turn_id BLOB,
    retry_leader INTEGER,
    awaiting_first_dispatch INTEGER NOT NULL DEFAULT 0 CHECK (awaiting_first_dispatch IN (0, 1)),
    UNIQUE (request_id, kind),
    CHECK ((kind = 'message' AND message_id IS NOT NULL AND request_id IS NULL)
        OR (kind <> 'message' AND message_id IS NULL AND request_id IS NOT NULL
            AND turn_id IS NULL AND retry_leader IS NULL AND awaiting_first_dispatch = 0))
);
CREATE INDEX conversation_work_by_turn ON conversation_work(turn_id);
CREATE INDEX conversation_work_by_retry_leader ON conversation_work(retry_leader) WHERE retry_leader IS NOT NULL;
CREATE INDEX conversation_work_pending_dispatch ON conversation_work(message_id) WHERE awaiting_first_dispatch = 1;
CREATE INDEX conversation_work_active ON conversation_work(work_id) WHERE status IN ('queued', 'running');

CREATE TABLE desktop_work (
    message_id INTEGER PRIMARY KEY REFERENCES conversation_work(message_id) ON DELETE CASCADE,
    sender BLOB NOT NULL
);

CREATE TABLE conversation_delegations (
    id INTEGER PRIMARY KEY,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    agent TEXT NOT NULL,
    request TEXT NOT NULL,
    message_id INTEGER NOT NULL REFERENCES conversation_work(message_id) ON DELETE CASCADE,
    UNIQUE (bot_id, request)
);

CREATE INDEX conversation_delegations_by_work
    ON conversation_delegations(message_id);

-- AUTOINCREMENT preserves the daemon-wide position after deletion.
CREATE TABLE conversation_timeline (
    position INTEGER PRIMARY KEY AUTOINCREMENT,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('message', 'approval', 'credential_request', 'collaboration')),
    message_id INTEGER UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    item_id TEXT,
    data TEXT,
    settled INTEGER NOT NULL CHECK (settled IN (0, 1)),
    UNIQUE (bot_id, kind, item_id),
    CHECK ((kind = 'message' AND message_id IS NOT NULL AND item_id IS NULL AND data IS NULL)
        OR (kind != 'message' AND message_id IS NULL AND item_id IS NOT NULL AND data IS NOT NULL))
);

CREATE INDEX conversation_timeline_by_bot ON conversation_timeline(bot_id, position);

CREATE INDEX conversation_timeline_unsettled ON conversation_timeline(bot_id, position) WHERE settled = 0;

-- Cards
CREATE TABLE card_responses (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    request_id BLOB NOT NULL,
    response TEXT NOT NULL,
    displayed_revision INTEGER,
    request_fingerprint BLOB,
    UNIQUE (bot_id, request_id)
);

CREATE TABLE card_requests (
    message_id INTEGER NOT NULL REFERENCES message_cards(message_id) ON DELETE CASCADE,
    card_id BLOB NOT NULL,
    -- A Bot Question's card ID already identifies its one decision.
    group_id TEXT NOT NULL,
    -- Empty for a whole-group decision. Stable row keys are always nonempty.
    item_key TEXT NOT NULL,
    blocking INTEGER NOT NULL CHECK (blocking IN (0, 1)),
    repeatable INTEGER NOT NULL CHECK (repeatable IN (0, 1)),
    skipped INTEGER NOT NULL DEFAULT 0 CHECK (skipped IN (0, 1)),
    -- For repeatable actions this points to the latest feedback. All receipts remain in history.
    response_id INTEGER UNIQUE REFERENCES card_responses(message_id) ON DELETE CASCADE,
    PRIMARY KEY (message_id, card_id, group_id, item_key),
    CHECK (repeatable = 0 OR (blocking = 0 AND group_id <> '')),
    CHECK (skipped = 0 OR response_id IS NULL OR repeatable = 1)
);

CREATE INDEX open_card_requests ON card_requests(message_id)
    WHERE skipped = 0 AND response_id IS NULL;

CREATE TABLE bot_card_sources (
    card_id TEXT PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES message_cards(message_id) ON DELETE CASCADE,
    reread_required INTEGER NOT NULL DEFAULT 0 CHECK (reread_required IN (0, 1))
);

CREATE INDEX bot_card_sources_by_message ON bot_card_sources(message_id);

CREATE TRIGGER index_bot_cards AFTER INSERT ON message_cards BEGIN
    INSERT INTO bot_card_sources (card_id, message_id)
    SELECT value ->> 'id', NEW.message_id FROM json_each(NEW.cards)
    WHERE value ->> 'kind' = 'bot_card';
END;

CREATE VIEW bot_card_actions AS
SELECT message_id, lower(hex(card_id)) AS card_key,
       json_group_array(json_object(
           'group_id', group_id, 'item_key', NULLIF(item_key, ''),
           'blocking', blocking, 'repeatable', repeatable,
           'skipped', skipped, 'response_id', response_id
       ) ORDER BY rowid) AS actions
FROM card_requests GROUP BY message_id, card_id;

CREATE TABLE bot_card_revisions (
    card_id TEXT NOT NULL REFERENCES bot_card_sources(card_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    card TEXT NOT NULL,
    actions TEXT NOT NULL,
    PRIMARY KEY (card_id, revision)
);

CREATE TRIGGER archive_bot_cards BEFORE UPDATE OF cards ON message_cards BEGIN
    INSERT INTO bot_card_revisions
    SELECT c.value ->> 'id', c.value ->> 'revision', c.value, coalesce((
        SELECT actions FROM bot_card_actions WHERE message_id = OLD.message_id AND card_key = replace(c.value ->> 'id', '-', '')
    ), '[]')
    FROM json_each(OLD.cards) c
    WHERE c.value ->> 'kind' = 'bot_card' AND NOT EXISTS (
        SELECT 1 FROM json_each(NEW.cards) n WHERE n.value ->> 'id' = c.value ->> 'id'
            AND n.value ->> 'revision' = c.value ->> 'revision'
    );
END;

-- Approvals and device pairing
CREATE TABLE bot_approval_settings (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL,
    settings TEXT NOT NULL
);

CREATE TABLE pending_bot_approvals (
    id BLOB PRIMARY KEY NOT NULL,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    event TEXT NOT NULL
);

CREATE TABLE pending_credential_requests (
    id BLOB PRIMARY KEY NOT NULL,
    bot_id BLOB NOT NULL UNIQUE REFERENCES bots(id) ON DELETE CASCADE,
    request TEXT NOT NULL
);

CREATE TABLE device_pairing_codes (
    digest BLOB PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);

CREATE TABLE paired_devices (
    id BLOB PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    digest BLOB UNIQUE NOT NULL,
    created_at INTEGER NOT NULL,
    revoked_at INTEGER
);

CREATE TABLE paired_device_native_credentials (
    device BLOB PRIMARY KEY NOT NULL REFERENCES paired_devices(id) ON DELETE CASCADE,
    digest BLOB NOT NULL
);

-- Observational Memory and UserMemory
CREATE TABLE memory_observations (
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    after_id INTEGER NOT NULL,
    through_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    text TEXT NOT NULL,
    active INTEGER NOT NULL CHECK(active IN (0, 1)),
    PRIMARY KEY (bot_id, through_id),
    CHECK(after_id < through_id)
);

CREATE TABLE memory_staged_reflections (
    bot_id BLOB PRIMARY KEY NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    through_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    sources TEXT NOT NULL,
    text TEXT NOT NULL
);

CREATE TABLE memory_reports (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    sender TEXT NOT NULL,
    request TEXT NOT NULL
);

CREATE TABLE memory_superseded_reports (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE
);

CREATE TABLE user_memory (
    key TEXT PRIMARY KEY NOT NULL,
    -- Eviction clears the value but keeps its order to reject delayed writes.
    value TEXT,
    source_bot_id BLOB NOT NULL,
    source_message_id INTEGER NOT NULL,
    source_order INTEGER NOT NULL,
    evidence_start INTEGER NOT NULL,
    evidence_end INTEGER NOT NULL
);

CREATE TABLE user_memory_forgotten (
    key TEXT PRIMARY KEY NOT NULL,
    source_order INTEGER NOT NULL
);

CREATE VIEW conversation_messages AS
SELECT m.id, m.bot_id, m.role, m.text, m.created_at FROM messages m
WHERE m.role != 2 AND NOT EXISTS (SELECT 1 FROM memory_reports r WHERE r.message_id = m.id);

-- Provider settings, Web Search, MCP Connections, and Credential Vault
CREATE TABLE provider_credentials (
    provider TEXT PRIMARY KEY NOT NULL CHECK (provider IN ('openai', 'anthropic')),
    api_key TEXT NOT NULL
);

CREATE TABLE model_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    provider TEXT NOT NULL REFERENCES provider_credentials(provider),
    model TEXT NOT NULL
);

CREATE TABLE provider_configurations (
    id BLOB PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    model TEXT NOT NULL,
    api_key TEXT,
    revision INTEGER NOT NULL DEFAULT 0,
    context_window INTEGER,
    max_input_tokens INTEGER,
    max_output_tokens INTEGER
);

CREATE TABLE current_provider_configuration (
    slot INTEGER PRIMARY KEY CHECK (slot = 1),
    configuration_id BLOB NOT NULL REFERENCES provider_configurations(id)
);

CREATE TABLE web_search_settings (
    slot INTEGER PRIMARY KEY CHECK (slot = 1),
    default_provider TEXT NOT NULL,
    brave_api_key TEXT,
    tavily_api_key TEXT,
    CHECK ((default_provider = 'brave' AND brave_api_key IS NOT NULL) OR
           (default_provider = 'tavily' AND tavily_api_key IS NOT NULL))
);

CREATE TABLE mcp_connections (
    id BLOB PRIMARY KEY NOT NULL,
    revision INTEGER NOT NULL,
    connection_revision INTEGER NOT NULL,
    configuration TEXT NOT NULL,
    metadata TEXT NOT NULL,
    credential TEXT
);

CREATE TABLE mcp_directory (
    id BLOB PRIMARY KEY NOT NULL REFERENCES mcp_connections(id) ON DELETE CASCADE,
    summary TEXT NOT NULL,
    has_credential INTEGER NOT NULL,
    authorization BLOB NOT NULL DEFAULT (randomblob(16)),
    tools TEXT
);

CREATE TABLE vault_credentials (
    handle TEXT PRIMARY KEY NOT NULL,
    revision INTEGER NOT NULL,
    metadata TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_used_at TEXT
);

CREATE TABLE vault_fields (
    handle TEXT NOT NULL REFERENCES vault_credentials(handle) ON DELETE CASCADE,
    name TEXT NOT NULL,
    label TEXT,
    secret INTEGER NOT NULL,
    public_value TEXT,
    secret_ciphertext BLOB,
    PRIMARY KEY (handle, name),
    CHECK ((secret = 0 AND secret_ciphertext IS NULL) OR (secret = 1 AND public_value IS NULL)),
    CHECK (secret_ciphertext IS NULL OR typeof(secret_ciphertext) = 'blob')
);

-- Autonomous and Scheduled Tasks
CREATE TABLE bot_autonomous_tasks_disabled (
    bot_id BLOB PRIMARY KEY NOT NULL REFERENCES bots(id) ON DELETE CASCADE
);

CREATE TABLE bot_duty_revisions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    evidence TEXT NOT NULL,
    planning_state INTEGER NOT NULL DEFAULT 0 CHECK (planning_state IN (0, 1, 2))
);

CREATE INDEX bot_duty_revisions_by_bot
    ON bot_duty_revisions(bot_id, id DESC);

CREATE TABLE bot_autonomous_model_budget (
    bot_id BLOB PRIMARY KEY NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    day TEXT NOT NULL,
    reserved INTEGER NOT NULL CHECK (reserved >= 0)
);

CREATE TABLE scheduled_tasks (
    id BLOB PRIMARY KEY NOT NULL,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    instructions TEXT NOT NULL,
    time_zone TEXT NOT NULL,
    deadline INTEGER NOT NULL,
    recurrence TEXT,
    anchor INTEGER,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    active_run BLOB,
    active_run_input TEXT,
    read_only INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
    request_message_id INTEGER,
    duty_revision_id INTEGER REFERENCES bot_duty_revisions(id) ON DELETE CASCADE
        CHECK (duty_revision_id IS NULL OR request_message_id IS NULL),
    event_trigger TEXT,
    event_revision BLOB,
    CHECK ((active_run IS NULL) = (active_run_input IS NULL)),
    CHECK (active_run IS NULL OR (enabled = 1 AND length(active_run) = 16 AND json_valid(active_run_input)))
);

CREATE INDEX scheduled_tasks_by_bot ON scheduled_tasks(bot_id, deadline, id);

CREATE UNIQUE INDEX scheduled_tasks_by_active_run ON scheduled_tasks(active_run)
    WHERE active_run IS NOT NULL;

CREATE TABLE scheduled_task_new_findings_mode (
    task_id BLOB PRIMARY KEY NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE
);

CREATE TABLE scheduled_task_reported_findings (
    task_id BLOB NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
    finding_key TEXT NOT NULL,
    PRIMARY KEY (task_id, finding_key)
);

CREATE TABLE scheduled_autonomous_reported_findings (
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    task_id BLOB NOT NULL,
    finding_key TEXT NOT NULL,
    PRIMARY KEY (bot_id, task_id, finding_key)
);

CREATE TABLE scheduled_pending_triggers (
    id INTEGER PRIMARY KEY,
    task_id BLOB NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
    input TEXT NOT NULL
);

CREATE INDEX scheduled_pending_triggers_by_task
    ON scheduled_pending_triggers(task_id, id);

CREATE TABLE scheduled_task_webhooks (
    task_id BLOB PRIMARY KEY NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
    scope BLOB NOT NULL
);

CREATE TABLE scheduled_prechecks (
    task_id BLOB PRIMARY KEY NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
    revision BLOB NOT NULL,
    definition TEXT NOT NULL,
    observed TEXT
);

CREATE TABLE scheduled_precheck_runs (
    id BLOB PRIMARY KEY NOT NULL,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    task_id BLOB NOT NULL UNIQUE REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
    input TEXT NOT NULL,
    stage TEXT NOT NULL CHECK (stage IN ('precheck', 'action'))
);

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

-- Recovery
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
    receipt_turn_id BLOB,
    PRIMARY KEY (bot_id, call_id)
);

CREATE INDEX external_effect_guards_by_effect ON external_effect_guards(effect_key);

CREATE INDEX external_effect_guards_by_receipt_turn ON external_effect_guards(bot_id, receipt_turn_id);

CREATE TABLE completed_effect_receipts (
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('turn', 'scheduled_run')),
    owner_id BLOB NOT NULL,
    effect_key TEXT NOT NULL,
    completed_at INTEGER NOT NULL,
    requires_confirmation INTEGER NOT NULL DEFAULT 0
    CHECK (requires_confirmation IN (0, 1)),
    PRIMARY KEY (bot_id, owner_kind, owner_id, effect_key)
);
