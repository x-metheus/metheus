-- Versioned Card authorization is separate from the legacy response receipt.
-- Existing card_responses without a matching context are rejected by the reader.
CREATE TABLE card_authorization_contexts (
    message_id INTEGER PRIMARY KEY REFERENCES card_responses(message_id) ON DELETE CASCADE,
    schema_version INTEGER NOT NULL CHECK (schema_version = 1),
    context TEXT NOT NULL
);

CREATE TRIGGER card_authorization_context_immutable
BEFORE UPDATE OF message_id, schema_version, context ON card_authorization_contexts
BEGIN
    SELECT RAISE(ABORT, 'Card authorization context is immutable');
END;

CREATE TABLE card_authorization_operations (
    response_message_id INTEGER NOT NULL REFERENCES card_authorization_contexts(message_id) ON DELETE CASCADE,
    operation TEXT NOT NULL,
    resource TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL CHECK (state IN ('pending', 'executed')),
    PRIMARY KEY (response_message_id, operation, resource)
);
