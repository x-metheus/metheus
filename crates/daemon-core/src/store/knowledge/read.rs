//! Bounded Library reads share the same admission and visibility rules as ranked hits.

use anyhow::Result;
use metheus_protocol::library::LibraryLocator;
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use super::{BotLibrary, ChunkHit, Document, SELECT_DOCUMENT, read_document};

pub(super) const READABLE: &str =
    "AND d.source_status = 'available' AND d.authorization_revoked = 0";
pub(super) const CHUNK_COLUMNS: &str =
    "chunk_index, text, section_path, page_number, sheet, row_start, row_end, extraction_method";

pub(super) fn read_chunk(
    row: &Row<'_>,
    document_id: Uuid,
    rank: f64,
) -> rusqlite::Result<ChunkHit> {
    Ok(ChunkHit {
        document_id,
        chunk_index: row.get(0)?,
        text: row.get(1)?,
        section_path: row.get(2)?,
        page_number: row.get(3)?,
        sheet: row.get(4)?,
        row_start: row.get(5)?,
        row_end: row.get(6)?,
        extraction_method: row.get(7)?,
        rank,
    })
}

/// A short document, a chunk with its immediate neighbors, or an exact section.
#[derive(Clone)]
pub enum ReadTarget {
    Start,
    Chunk(u32),
    Section(String),
}

pub struct ReadPage {
    pub document: Document,
    pub chunks: Vec<ChunkHit>,
    pub more: bool,
}

pub(super) fn readable_document(
    db: &Connection,
    bot: Uuid,
    id: Uuid,
    revision: Option<i64>,
) -> Result<Option<Document>> {
    let mut statement = db.prepare_cached(&format!(
        "{SELECT_DOCUMENT} WHERE d.bot_id = ?1 AND d.document_id = ?2 AND d.removed_from_library = 0
         AND (?3 IS NULL OR d.document_revision = ?3) {READABLE}"
    ))?;
    Ok(statement
        .query_row(
            params![bot.as_bytes(), id.as_bytes(), revision],
            read_document,
        )
        .optional()?)
}

impl BotLibrary {
    /// Preview only the cited passage, or the beginning of a document opened from the drawer.
    /// An exact locator must never silently degrade to nearby text.
    pub async fn preview_text(
        &self,
        id: Uuid,
        revision: i64,
        locator: Option<LibraryLocator>,
    ) -> Result<Option<String>> {
        let target = match &locator {
            None => ReadTarget::Start,
            Some(location) => {
                if location.cell_range.is_some() {
                    return Ok(None);
                }
                if let Some(index) = location.chunk_index {
                    ReadTarget::Chunk(index)
                } else if let Some(section) = &location.section_path {
                    ReadTarget::Section(section.clone())
                } else {
                    return Ok(None);
                }
            }
        };
        let Some(page) = self.read_chunks(id, Some(revision), target).await? else {
            return Ok(None);
        };
        let slides = page.document.media_type.as_deref() == Some(super::assets::PPTX);
        let passages = page
            .chunks
            .iter()
            .filter(|chunk| {
                locator.as_ref().is_none_or(|at| {
                    at.chunk_index
                        .is_none_or(|index| chunk.chunk_index == index)
                        && at
                            .section_path
                            .as_ref()
                            .is_none_or(|path| chunk.section_path.as_ref() == Some(path))
                        && at
                            .slide_number
                            .is_none_or(|slide| slides && chunk.page_number == Some(slide))
                        && at
                            .page_number
                            .is_none_or(|page| !slides && chunk.page_number == Some(page))
                        && at.sheet == chunk.sheet
                        && at.row_start == chunk.row_start
                        && at.row_end == chunk.row_end
                })
            })
            .map(|chunk| chunk.text.as_str())
            .collect::<Vec<_>>();
        Ok((!passages.is_empty()).then(|| passages.join("\n\n")))
    }

    /// Read at most three indexed chunks in a single admitted snapshot. A missing
    /// or stale target never falls back to the start of a different revision.
    pub async fn read_chunks(
        &self,
        id: Uuid,
        revision: Option<i64>,
        target: ReadTarget,
    ) -> Result<Option<ReadPage>> {
        let bot = self.bot;
        self.store.with_library(bot, move |db, _, _| {
            let Some(document) = readable_document(db, bot, id, revision)? else {
                return Ok(None);
            };
            let (start, section, limit) = match &target {
                ReadTarget::Start => (0, None, 3),
                ReadTarget::Chunk(0) => (0, None, 2),
                ReadTarget::Chunk(index) => (index - 1, None, 3),
                ReadTarget::Section(path) => (0, Some(path), 3),
            };
            let mut statement = db.prepare_cached(&format!(
                "SELECT {CHUNK_COLUMNS} FROM document_chunks WHERE document_id = ?1
                 AND chunk_index >= ?2 AND (?3 IS NULL OR section_path = ?3)
                 ORDER BY chunk_index LIMIT ?4"
            ))?;
            let mut chunks = statement.query_map(params![id.as_bytes(), start, section, limit + 1],
                |row| read_chunk(row, id, 0.0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let more = chunks.len() > limit;
            chunks.truncate(limit);
            if chunks.is_empty() || matches!(target, ReadTarget::Chunk(i) if !chunks.iter().any(|c| c.chunk_index == i)) {
                return Ok(None);
            }
            Ok(Some(ReadPage { document, chunks, more }))
        }).await
    }
}
