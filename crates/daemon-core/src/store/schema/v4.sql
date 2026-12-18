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

-- Work order no longer requires a fabricated message. Existing message-based
-- consumers and child foreign keys see only work with a real message_id.
CREATE TABLE work_v4 (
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
INSERT INTO work_v4(work_id, message_id, status, problem, turn_id, retry_leader, awaiting_first_dispatch)
SELECT message_id, message_id, status, problem, turn_id, retry_leader, awaiting_first_dispatch
FROM conversation_work;
DROP TABLE conversation_work;
ALTER TABLE work_v4 RENAME TO conversation_work;
CREATE INDEX conversation_work_by_turn ON conversation_work(turn_id);
CREATE INDEX conversation_work_by_retry_leader ON conversation_work(retry_leader) WHERE retry_leader IS NOT NULL;
CREATE INDEX conversation_work_pending_dispatch ON conversation_work(message_id) WHERE awaiting_first_dispatch = 1;
CREATE INDEX conversation_work_active ON conversation_work(work_id) WHERE status IN ('queued', 'running');

CREATE TABLE timeline_v4 (
    position INTEGER PRIMARY KEY AUTOINCREMENT,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('message', 'approval', 'credential_request', 'computer_help', 'collaboration')),
    message_id INTEGER UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    item_id TEXT,
    data TEXT,
    settled INTEGER NOT NULL CHECK (settled IN (0, 1)),
    UNIQUE (bot_id, kind, item_id),
    CHECK ((kind = 'message' AND message_id IS NOT NULL AND item_id IS NULL AND data IS NULL)
        OR (kind != 'message' AND message_id IS NULL AND item_id IS NOT NULL AND data IS NOT NULL))
);
INSERT INTO timeline_v4 SELECT * FROM conversation_timeline;
-- Deleted tail items still own their positions, even for an empty Timeline.
UPDATE sqlite_sequence SET seq = max(seq, coalesce(
    (SELECT seq FROM sqlite_sequence WHERE name = 'conversation_timeline'), 0))
WHERE name = 'timeline_v4';
DROP TABLE conversation_timeline;
ALTER TABLE timeline_v4 RENAME TO conversation_timeline;
CREATE INDEX conversation_timeline_by_bot ON conversation_timeline(bot_id, position);
CREATE INDEX conversation_timeline_unsettled ON conversation_timeline(bot_id, position) WHERE settled = 0;
