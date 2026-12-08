-- Retire complete notifications targeting deleted tools. Keep the IDs of surviving frames.
DELETE FROM conversation_events
WHERE name = 'tool'
   OR (name = 'item' AND json_extract(data, '$.kind') = 'tool')
   OR (name = 'device_notification' AND json_type(data, '$.tool_id') IS NOT NULL);

-- Keep the SQLite sequence even when the highest position was already deleted in v3.
CREATE TABLE conversation_timeline_v4 (
    position INTEGER PRIMARY KEY AUTOINCREMENT,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('message', 'approval', 'credential_request')),
    message_id INTEGER UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    item_id TEXT,
    data TEXT,
    settled INTEGER NOT NULL CHECK (settled IN (0, 1)),
    UNIQUE (bot_id, kind, item_id),
    CHECK ((kind = 'message' AND message_id IS NOT NULL AND item_id IS NULL AND data IS NULL)
        OR (kind != 'message' AND message_id IS NULL AND item_id IS NOT NULL AND data IS NOT NULL))
);

INSERT INTO conversation_timeline_v4 (position, bot_id, kind, message_id, item_id, data, settled)
SELECT position, bot_id, kind, message_id, item_id, data, settled
FROM conversation_timeline WHERE kind != 'tool';

DELETE FROM sqlite_sequence WHERE name = 'conversation_timeline_v4';
UPDATE sqlite_sequence SET name = 'conversation_timeline_v4' WHERE name = 'conversation_timeline';
DROP TABLE tool_retry_inputs;
DROP TABLE conversation_timeline;
ALTER TABLE conversation_timeline_v4 RENAME TO conversation_timeline;

CREATE INDEX conversation_timeline_by_bot ON conversation_timeline(bot_id, position);
CREATE INDEX conversation_timeline_unsettled ON conversation_timeline(bot_id, position)
    WHERE settled = 0;
