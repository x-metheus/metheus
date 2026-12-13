-- Extend the closed activity vocabulary without reusing deleted timeline positions.
CREATE TABLE conversation_timeline_v15 (
    position INTEGER PRIMARY KEY AUTOINCREMENT,
    bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('message', 'approval', 'credential_request', 'computer_help')),
    message_id INTEGER UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    item_id TEXT,
    data TEXT,
    settled INTEGER NOT NULL CHECK (settled IN (0, 1)),
    UNIQUE (bot_id, kind, item_id),
    CHECK ((kind = 'message' AND message_id IS NOT NULL AND item_id IS NULL AND data IS NULL)
        OR (kind != 'message' AND message_id IS NULL AND item_id IS NOT NULL AND data IS NOT NULL))
);
INSERT INTO conversation_timeline_v15 SELECT * FROM conversation_timeline;
DELETE FROM sqlite_sequence WHERE name = 'conversation_timeline_v15';
UPDATE sqlite_sequence SET name = 'conversation_timeline_v15' WHERE name = 'conversation_timeline';
DROP TABLE conversation_timeline;
ALTER TABLE conversation_timeline_v15 RENAME TO conversation_timeline;
CREATE INDEX conversation_timeline_by_bot ON conversation_timeline(bot_id, position);
CREATE INDEX conversation_timeline_unsettled ON conversation_timeline(bot_id, position) WHERE settled = 0;
