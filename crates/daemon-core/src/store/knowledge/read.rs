//! Bounded Library reads share the same admission and visibility rules as ranked hits.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use super::markdown::spreadsheet::{self, SheetRows};
use super::{BotLibrary, ChunkHit, Document, SELECT_DOCUMENT, assets, read_document};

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
    /// Read verified bytes under the owner's lease, parse off the store thread,
    /// then re-admit the same revision even when the caller omitted a revision.
    pub(super) async fn read_sheet(
        &self,
        id: Uuid,
        revision: Option<i64>,
        sheet: String,
        start: u32,
        limit: Option<u32>,
    ) -> Result<Option<(Document, SheetRows)>> {
        if !spreadsheet::valid_request(&sheet, start, limit) {
            return Ok(None);
        }
        let bot = self.bot;
        let permit = self.store.library_workers.clone().acquire_owned().await?;
        let Some((doc, bytes, mut deleted)) = self
            .store
            .with_verified_library(bot, Some(id), move |db, directory, deleted, linked| {
                let Some(doc) = readable_document(db, bot, id, revision)? else {
                    return Ok(None);
                };
                if doc.parser_version.as_deref() != Some(spreadsheet::VERSION) {
                    return Ok(None);
                }
                let bytes = match (
                    linked,
                    doc.asset_id,
                    doc.byte_size,
                    doc.content_hash.as_deref(),
                ) {
                    (Some(bytes), None, _, _) => bytes,
                    (None, Some(asset), Some(size), Some(hash)) => {
                        assets::read_original(directory()?, asset, size.try_into()?, hash)?
                    }
                    _ => return Ok(None),
                };
                Ok(Some((doc, bytes, deleted)))
            })
            .await?
        else {
            return Ok(None);
        };
        let media_type = doc.media_type.clone();
        let task = tokio::task::spawn_blocking(move || -> Result<_> {
            let _permit = permit;
            let sheets = spreadsheet::parse(media_type.as_deref(), &bytes)?;
            Ok(sheets.iter().find_map(|s| s.range(&sheet, start, limit)))
        });
        let Some(rows) = (tokio::select! {
            biased;
            _ = deleted.changed() => return Ok(None),
            result = task => result??,
        }) else {
            return Ok(None);
        };
        self.store
            .with_verified_library(bot, Some(id), move |db, _, _, _| {
                Ok(readable_document(db, bot, id, Some(doc.document_revision))?
                    .filter(|current| {
                        current.asset_id == doc.asset_id && current.content_hash == doc.content_hash
                    })
                    .map(|current| (current, rows)))
            })
            .await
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
        self.store.with_verified_library(bot, Some(id), move |db, _, _, _| {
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
