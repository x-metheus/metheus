-- One row per physical PDF page, including scans with no searchable text.
-- NULL means needs_ocr. A completed page records the method used for its chunks.
CREATE TABLE pdf_pages (
    document_id BLOB NOT NULL REFERENCES documents(document_id) ON DELETE CASCADE,
    page_number INTEGER NOT NULL CHECK (page_number > 0),
    extraction_method TEXT CHECK (extraction_method IN ('parser', 'os_ocr', 'vlm')),
    PRIMARY KEY (document_id, page_number)
) STRICT;
