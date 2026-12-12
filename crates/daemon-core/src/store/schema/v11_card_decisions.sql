-- The migration runner rejects populated development request tables before this step.
DROP TABLE card_requests;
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
