-- UUIDs are 16-byte blobs, timestamps are Unix milliseconds. Asset bytes and
-- thumbnails live under the owning Bot's private directory, never in SQLite.
CREATE TABLE library_revisions (
    bot_id BLOB PRIMARY KEY NOT NULL CHECK (length(bot_id) = 16),
    library_revision INTEGER NOT NULL DEFAULT 0 CHECK (library_revision >= 0)
) STRICT;

-- A staged upload has an identity before its message or document exists.
CREATE TABLE library_assets (
    asset_id BLOB PRIMARY KEY NOT NULL CHECK (length(asset_id) = 16),
    bot_id BLOB NOT NULL CHECK (length(bot_id) = 16),
    filename TEXT NOT NULL,
    media_type TEXT NOT NULL,
    byte_size INTEGER NOT NULL CHECK (byte_size >= 0),
    content_hash BLOB NOT NULL,
    upload_key TEXT,
    created_at INTEGER NOT NULL,
    UNIQUE (bot_id, upload_key),
    UNIQUE (bot_id, asset_id)
) STRICT;

CREATE TABLE documents (
    id INTEGER PRIMARY KEY, -- stable FTS rowid
    document_id BLOB NOT NULL UNIQUE CHECK (length(document_id) = 16),
    bot_id BLOB NOT NULL CHECK (length(bot_id) = 16),
    origin TEXT NOT NULL CHECK (origin IN (
        'chat_upload', 'library_upload', 'bot_reply', 'workspace_snapshot', 'workspace_link', 'web_snapshot'
    )),
    storage_mode TEXT NOT NULL CHECK (storage_mode IN ('private_asset', 'workspace_link')),
    asset_id BLOB UNIQUE,
    title TEXT NOT NULL,
    kind TEXT NOT NULL,
    caption TEXT,
    source_uri TEXT,
    content_hash BLOB,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    removed_from_library INTEGER NOT NULL DEFAULT 0 CHECK (removed_from_library IN (0, 1)),
    document_revision INTEGER NOT NULL DEFAULT 1 CHECK (document_revision > 0),
    source_status TEXT NOT NULL DEFAULT 'available' CHECK (source_status IN ('available', 'disconnected')),
    parse_status TEXT NOT NULL DEFAULT 'pending',
    ocr_status TEXT NOT NULL DEFAULT 'not_requested',
    embed_status TEXT NOT NULL DEFAULT 'pending',
    parser_version TEXT,
    chunker_version TEXT,
    workspace_root_id TEXT,
    workspace_relative_path TEXT,
    authorized_at INTEGER,
    authorization_revoked INTEGER NOT NULL DEFAULT 0 CHECK (authorization_revoked IN (0, 1)),
    -- Only the title exposed at upload is eligible.
    upload_title TEXT,
    FOREIGN KEY (bot_id, asset_id) REFERENCES library_assets(bot_id, asset_id),
    CHECK ((origin = 'workspace_link') = (storage_mode = 'workspace_link')),
    CHECK (
        (storage_mode = 'private_asset' AND (asset_id IS NOT NULL OR removed_from_library = 1)
            AND workspace_root_id IS NULL AND workspace_relative_path IS NULL
            AND authorized_at IS NULL AND authorization_revoked = 0)
        OR (storage_mode = 'workspace_link' AND asset_id IS NULL
            AND workspace_root_id IS NOT NULL AND workspace_root_id <> ''
            AND workspace_relative_path IS NOT NULL AND workspace_relative_path <> ''
            AND authorized_at IS NOT NULL)
    )
) STRICT;
CREATE INDEX documents_by_bot ON documents(bot_id, removed_from_library, created_at, id);

CREATE TABLE document_messages (
    document_id BLOB NOT NULL REFERENCES documents(document_id) ON DELETE CASCADE,
    message_id INTEGER NOT NULL,
    attached_at INTEGER NOT NULL,
    PRIMARY KEY (document_id, message_id)
) STRICT;
CREATE INDEX documents_by_message ON document_messages(message_id);

CREATE TABLE document_chunks (
    chunk_id INTEGER PRIMARY KEY,
    document_id BLOB NOT NULL REFERENCES documents(document_id) ON DELETE CASCADE,
    chunk_index INTEGER NOT NULL CHECK (chunk_index >= 0),
    text TEXT NOT NULL,
    section_path TEXT,
    page_number INTEGER,
    sheet TEXT,
    row_start INTEGER,
    row_end INTEGER,
    extraction_method TEXT NOT NULL,
    evidence_kind TEXT NOT NULL DEFAULT 'plain'
        CHECK (evidence_kind IN ('plain', 'unverifiable', 'trusted_cells')),
    UNIQUE (document_id, chunk_index)
) STRICT;

CREATE TABLE chunk_embeddings (
    chunk_id INTEGER NOT NULL REFERENCES document_chunks(chunk_id) ON DELETE CASCADE,
    model_id TEXT NOT NULL CHECK (model_id <> ''),
    embedding BLOB NOT NULL,
    PRIMARY KEY (chunk_id, model_id)
) STRICT;

-- Same pre-tokenized input as recall_fts. Use the parent integer key as rowid
-- so a cascade can also remove index content before the deletion worker rebuilds.
CREATE VIRTUAL TABLE documents_fts USING fts5(
    tokens,
    tokenize = 'unicode61 remove_diacritics 2 tokenchars ''_'''
);
CREATE VIRTUAL TABLE document_chunks_fts USING fts5(
    tokens,
    tokenize = 'unicode61 remove_diacritics 2 tokenchars ''_'''
);
CREATE TRIGGER remove_document_tokens AFTER DELETE ON documents BEGIN
    DELETE FROM documents_fts WHERE rowid = OLD.id;
END;
CREATE TRIGGER remove_chunk_tokens AFTER DELETE ON document_chunks BEGIN
    DELETE FROM document_chunks_fts WHERE rowid = OLD.chunk_id;
END;

-- One row per physical PDF page, including scans with no searchable text.
-- NULL means needs_ocr. A completed page records the method used for its chunks.
CREATE TABLE pdf_pages (
    document_id BLOB NOT NULL REFERENCES documents(document_id) ON DELETE CASCADE,
    page_number INTEGER NOT NULL CHECK (page_number > 0),
    extraction_method TEXT CHECK (extraction_method IN ('parser', 'os_ocr', 'vlm')),
    PRIMARY KEY (document_id, page_number)
) STRICT;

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

-- Structured evidence is stored only when a parser supplied physical cells.
-- Each row binds one cell to an exact document revision and published chunk.
CREATE TABLE document_cells (
    cell_id INTEGER PRIMARY KEY,
    document_id BLOB NOT NULL REFERENCES documents(document_id) ON DELETE CASCADE,
    document_revision INTEGER NOT NULL CHECK (document_revision > 0),
    chunk_id INTEGER NOT NULL REFERENCES document_chunks(chunk_id) ON DELETE CASCADE,
    sheet TEXT,
    section_path TEXT,
    physical_row INTEGER NOT NULL CHECK (physical_row > 0),
    physical_column INTEGER NOT NULL CHECK (physical_column > 0),
    value TEXT NOT NULL CHECK (value <> ''),
    source_span_start INTEGER NOT NULL CHECK (source_span_start >= 0),
    source_span_end INTEGER NOT NULL CHECK (source_span_end > source_span_start),
    UNIQUE (chunk_id, physical_row, physical_column)
) STRICT;
CREATE INDEX document_cells_by_chunk ON document_cells(chunk_id);
CREATE INDEX document_cells_by_revision
    ON document_cells(document_id, document_revision, sheet, section_path, physical_column, physical_row);
