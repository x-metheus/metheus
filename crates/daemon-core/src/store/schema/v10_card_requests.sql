-- Open requests belong to committed replies. Only the response message owns the answer.
CREATE TABLE card_requests (
    message_id INTEGER NOT NULL REFERENCES message_cards(message_id) ON DELETE CASCADE,
    card_id BLOB NOT NULL,
    blocking INTEGER NOT NULL CHECK (blocking IN (0, 1)),
    skipped INTEGER NOT NULL DEFAULT 0 CHECK (skipped IN (0, 1)),
    response_id INTEGER UNIQUE REFERENCES card_responses(message_id) ON DELETE CASCADE,
    PRIMARY KEY (message_id, card_id),
    CHECK (skipped = 0 OR response_id IS NULL)
);

CREATE INDEX open_card_requests ON card_requests(message_id)
    WHERE skipped = 0 AND response_id IS NULL;
