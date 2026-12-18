-- Reserve before sending. A NULL result may already have cost money. There is
-- deliberately no startup worker or lease expiry that retries such a page.
CREATE TABLE vlm_pages (
    bot_id BLOB NOT NULL REFERENCES library_revisions(bot_id) ON DELETE CASCADE,
    content_hash BLOB NOT NULL,
    model_id TEXT NOT NULL,
    prompt_version INTEGER NOT NULL,
    page INTEGER NOT NULL CHECK(page > 0),
    attempt BLOB NOT NULL CHECK(length(attempt) = 16),
    title TEXT,
    markdown TEXT,
    CHECK ((title IS NULL) = (markdown IS NULL)),
    PRIMARY KEY (bot_id, content_hash, model_id, prompt_version, page)
) STRICT;

-- Document limits span approvals, retries, re-extractions and model changes.
CREATE TABLE vlm_usage (
    document_id BLOB NOT NULL REFERENCES documents(document_id) ON DELETE CASCADE,
    page INTEGER NOT NULL CHECK(page > 0),
    tokens INTEGER NOT NULL CHECK(tokens >= 0),
    published_attempt BLOB,
    PRIMARY KEY (document_id, page)
) STRICT;
