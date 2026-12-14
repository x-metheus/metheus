-- Role 2 reserves an ordered inbox ID for a question answer. Only the original
-- card owns a timeline position. Preserve request IDs, work and model history.
CREATE TABLE messages_v18 (
    id INTEGER PRIMARY KEY,
    bot_id BLOB NOT NULL REFERENCES bots(id),
    role INTEGER NOT NULL CHECK (role IN (0, 1, 2)),
    text TEXT NOT NULL CHECK (role != 2 OR text = '')
);
INSERT INTO messages_v18 (id, bot_id, role, text)
SELECT m.id, m.bot_id, CASE WHEN q.response_id IS NULL THEN m.role ELSE 2 END, m.text
FROM messages m LEFT JOIN card_requests q ON q.response_id = m.id AND q.group_id = '';
DROP VIEW conversation_messages;
DROP TABLE messages;
ALTER TABLE messages_v18 RENAME TO messages;
CREATE INDEX messages_by_bot ON messages(bot_id, id);
CREATE TRIGGER advance_message_order AFTER INSERT ON messages BEGIN
    UPDATE message_order SET high_water = max(high_water, NEW.id) WHERE one = 1;
END;
CREATE VIEW conversation_messages AS
SELECT m.id, m.bot_id, m.role, m.text FROM messages m
WHERE m.role != 2 AND NOT EXISTS (SELECT 1 FROM memory_reports r WHERE r.message_id = m.id);

DELETE FROM conversation_timeline WHERE message_id IN (SELECT id FROM messages WHERE role = 2);
DELETE FROM conversation_events
WHERE name IN ('message', 'item') AND json_valid(data)
  AND CASE name WHEN 'message' THEN data ->> 'id' ELSE data ->> '$.message.id' END
      IN (SELECT id FROM messages WHERE role = 2);
UPDATE conversation_timeline SET settled = 0 WHERE message_id IN (
    SELECT q.message_id FROM card_requests q JOIN conversation_work w ON w.message_id = q.response_id
    WHERE q.group_id = '' AND w.status IN ('queued', 'running', 'waiting', 'interrupted')
);
