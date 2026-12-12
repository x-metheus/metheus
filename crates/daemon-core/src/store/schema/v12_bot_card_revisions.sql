-- The current surface stays in Message History. Index its source without copying the tree.
CREATE TABLE bot_card_sources (
    card_id TEXT PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES message_cards(message_id) ON DELETE CASCADE,
    reread_required INTEGER NOT NULL DEFAULT 0 CHECK (reread_required IN (0, 1))
);
CREATE INDEX bot_card_sources_by_message ON bot_card_sources(message_id);

INSERT INTO bot_card_sources (card_id, message_id)
SELECT c.value ->> 'id', m.message_id FROM message_cards m, json_each(m.cards) c
WHERE json_valid(m.cards) AND c.value ->> 'kind' = 'bot_card';

CREATE TRIGGER index_bot_cards AFTER INSERT ON message_cards BEGIN
    INSERT INTO bot_card_sources (card_id, message_id)
    SELECT value ->> 'id', NEW.message_id FROM json_each(NEW.cards)
    WHERE value ->> 'kind' = 'bot_card';
END;

-- Keep references to accepted answers. Only card_responses owns their contents.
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

-- Replace the committed surface before changing its requests in the same transaction.
-- Editing another card in the reply leaves this revision live.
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
