-- Structured evidence is stored only when a parser supplied physical cells.
-- Each row binds one cell to an exact document revision and published chunk.
ALTER TABLE document_chunks ADD COLUMN evidence_kind TEXT NOT NULL DEFAULT 'plain'
    CHECK (evidence_kind IN ('plain', 'unverifiable', 'trusted_cells'));
-- Chunks written before physical-cell evidence existed have no admissible identity.
UPDATE document_chunks SET evidence_kind = 'unverifiable';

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
