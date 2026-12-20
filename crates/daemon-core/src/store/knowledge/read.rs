//! Bounded Library reads share the same admission and visibility rules as ranked hits.

use anyhow::Result;
use metheus_protocol::library::LibraryLocator;
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use super::markdown::spreadsheet::SheetRows;
use super::markdown::{PhysicalCell, spreadsheet};
use super::{BotLibrary, ChunkHit, Document, SELECT_DOCUMENT, assets, read_document};

pub(super) const READABLE: &str =
    "AND d.source_status = 'available' AND d.authorization_revoked = 0";
pub(super) const CHUNK_COLUMNS: &str = "c.chunk_index, c.text, c.section_path, c.page_number,
    c.sheet, c.row_start, c.row_end, c.extraction_method, c.evidence_kind,
    coalesce((SELECT json_group_array(json_object(
        'sheet', cell.sheet, 'section_path', cell.section_path, 'row', cell.physical_row,
        'column', cell.physical_column, 'value', cell.value,
        'source_span', json_object('start', cell.source_span_start, 'end', cell.source_span_end)
    ) ORDER BY cell.source_span_start, cell.source_span_end,
        cell.physical_row, cell.physical_column
    ) FROM document_cells cell WHERE cell.chunk_id = c.chunk_id), '[]')";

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
        evidence_kind: row.get(8)?,
        cells: serde_json::from_str::<Vec<PhysicalCell>>(&row.get::<_, String>(9)?).map_err(
            |error| {
                rusqlite::Error::FromSqlConversionFailure(
                    9,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            },
        )?,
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
                "SELECT {CHUNK_COLUMNS} FROM document_chunks c WHERE c.document_id = ?1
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
            Some(LibraryLocator {
                sheet: Some(sheet),
                row_start: Some(start),
                row_end: Some(end),
                cell_range: Some(range),
                chunk_index: None,
                section_path: None,
                page_number: None,
                slide_number: None,
            }) => {
                let Some(limit) = end.checked_sub(*start).and_then(|n| n.checked_add(1)) else {
                    return Ok(None);
                };
                let rows = self
                    .read_sheet(id, Some(revision), sheet.clone(), *start, Some(limit))
                    .await?;
                return Ok(rows
                    .filter(|(_, rows)| rows.cell_range == *range)
                    .map(|(_, rows)| rows.preview()));
            }
            Some(LibraryLocator {
                chunk_index: Some(index),
                ..
            }) => ReadTarget::Chunk(*index),
            Some(LibraryLocator {
                section_path: Some(section),
                ..
            }) => ReadTarget::Section(section.clone()),
            Some(_) => return Ok(None),
        };
        let Some(page) = self.read_chunks(id, Some(revision), target).await? else {
            return Ok(None);
        };
        let passages = page
            .chunks
            .iter()
            .filter(|chunk| match &locator {
                None => true,
                Some(at) if at.chunk_index.is_some() => chunk.locator(&page.document) == *at,
                Some(at) => {
                    *at == LibraryLocator {
                        section_path: chunk.section_path.clone(),
                        ..Default::default()
                    }
                }
            })
            .map(|chunk| chunk.text.as_str())
            .collect::<Vec<_>>();
        // Only a paired preview of this exact revision receives the full URL.
        // Never return provenance alone for a stale or mismatched locator.
        Ok((!passages.is_empty()).then(|| {
            let mut text = page
                .document
                .web_capture()
                .map(|capture| capture.header())
                .unwrap_or_default();
            text.push_str(&passages.join("\n\n"));
            text
        }))
    }
}
