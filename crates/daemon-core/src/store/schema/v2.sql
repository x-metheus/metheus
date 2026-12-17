-- Conversation evidence survives Library changes. Opening a citation requires
-- current authorization for the exact document revision.
CREATE TABLE message_citations (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    citations TEXT NOT NULL CHECK (json_valid(citations))
) STRICT;
