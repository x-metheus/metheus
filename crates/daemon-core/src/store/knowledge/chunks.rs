//! Parse and tokenize outside the Store. Only the guarded job commit writes chunks.

use anyhow::{Context, Result};
use rusqlite::params;
use uuid::Uuid;

use super::markdown::{ChunkBudget, ExtractionMethod, Locator, MarkdownSection, parse_text};
use super::{BotLibrary, Document, IndexResult, JobProgress, PreparedIndex, Stage, clear_chunks};
use crate::lexical;

/// Queue text assets with this version and `ParseStatus::Pending`.
pub const TEXT_PARSER_VERSION: &str = "text-v1";

/// One current-Bot body match in ascending SQLite BM25 order.
#[derive(Debug)]
pub struct ChunkHit {
    pub document_id: Uuid,
    pub chunk_index: u32,
    pub text: String,
    pub section_path: Option<String>,
    /// One-based physical page, or slide for a presentation.
    pub page_number: Option<u32>,
    pub sheet: Option<String>,
    pub row_start: Option<u32>,
    pub row_end: Option<u32>,
    pub extraction_method: ExtractionMethod,
    pub rank: f64,
}

impl BotLibrary {
    /// Claim one pending text document. The caller resolves the claimed asset
    /// or authorized Workspace Link, retaining ownership of source access.
    pub async fn parse_next_text<F, Fut>(&self, read: F) -> Result<JobProgress>
    where
        F: FnOnce(Document) -> Fut + Send,
        Fut: Future<Output = Result<Vec<u8>>> + Send,
    {
        self.run_next(Stage::Parse, TEXT_PARSER_VERSION, |document| async move {
            let filename = document
                .filename
                .clone()
                .context("missing source filename")?;
            let bytes = read(document).await?;
            tokio::task::spawn_blocking(move || {
                prepare_markdown([parse_text(&filename, &bytes)?], ChunkBudget::default())
            })
            .await?
        })
        .await
    }

    /// Rank published body chunks. Metadata lookup and browsing stay independent.
    pub async fn search_chunks(&self, query: &str, limit: u32) -> Result<Vec<ChunkHit>> {
        let bot = self.bot;
        let fts = lexical::build_fts_query(query);
        self.store
            .with_library(bot, move |db, _, _| {
                let Some(fts) = fts else {
                    return Ok(Vec::new());
                };
                let mut statement = db.prepare_cached(
                    "SELECT c.document_id, c.chunk_index, c.text, c.section_path, c.page_number,
                            c.sheet, c.row_start, c.row_end, c.extraction_method, rank
                     FROM document_chunks_fts
                     JOIN document_chunks c ON c.chunk_id = document_chunks_fts.rowid
                     JOIN documents d ON d.document_id = c.document_id
                     WHERE d.bot_id = ?1 AND d.removed_from_library = 0
                       AND d.source_status = 'available' AND d.authorization_revoked = 0
                       AND document_chunks_fts MATCH ?2
                     ORDER BY rank, c.chunk_id LIMIT ?3",
                )?;
                Ok(statement
                    .query_map(params![bot.as_bytes(), fts, limit], |row| {
                        Ok(ChunkHit {
                            document_id: Uuid::from_bytes(row.get(0)?),
                            chunk_index: row.get(1)?,
                            text: row.get(2)?,
                            section_path: row.get(3)?,
                            page_number: row.get(4)?,
                            sheet: row.get(5)?,
                            row_start: row.get(6)?,
                            row_end: row.get(7)?,
                            extraction_method: row.get(8)?,
                            rank: row.get(9)?,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }
}

/// Prepare a complete replacement for the document claimed by `run_next`.
/// Run this on a blocking thread alongside the format parser. The document
/// retains the claim's parser version and the chunker records its own settings.
pub fn prepare_markdown(
    sections: impl IntoIterator<Item = MarkdownSection>,
    budget: ChunkBudget,
) -> Result<IndexResult> {
    let version = format!("markdown-v1:{}:{}", budget.max_tokens, budget.overlap);
    let chunks = budget
        .split(sections)?
        .into_iter()
        .map(|section| {
            let mut tokens = lexical::tokenize_for_fts(&section.markdown);
            if let Some(path) = &section.section_path {
                tokens.push(' ');
                tokens.push_str(&lexical::tokenize_for_fts(path));
            }
            (section, tokens)
        })
        .collect::<Vec<_>>();
    Ok(IndexResult::Prepared(PreparedIndex(Box::new(
        move |tx, id| {
            clear_chunks(tx, id)?;
            tx.execute(
                "UPDATE documents SET chunker_version = ?2 WHERE document_id = ?1",
                params![id.as_bytes(), version],
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO document_chunks(document_id, chunk_index, text, section_path, page_number,
                     sheet, row_start, row_end, extraction_method)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING chunk_id",
            )?;
            let mut index =
                tx.prepare("INSERT INTO document_chunks_fts(rowid, tokens) VALUES (?1, ?2)")?;
            for (position, (section, tokens)) in chunks.into_iter().enumerate() {
                let (page, sheet, start, end) = match section.locator {
                    Locator::Document => (None, None, None, None),
                    Locator::Page(n) | Locator::Slide(n) => (Some(n), None, None, None),
                    Locator::Sheet {
                        name,
                        row_start,
                        row_end,
                    } => (None, Some(name), Some(row_start), Some(row_end)),
                };
                let row_id: i64 = insert.query_row(
                    params![
                        id.as_bytes(),
                        position,
                        section.markdown,
                        section.section_path,
                        page,
                        sheet,
                        start,
                        end,
                        section.extraction_method.as_str()
                    ],
                    |row| row.get(0),
                )?;
                index.execute(params![row_id, tokens])?;
            }
            Ok(())
        },
    ))))
}
