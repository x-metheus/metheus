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
