//! Parse and tokenize outside the Store. Only the guarded job commit writes chunks.

use anyhow::{Context, Result};
use rusqlite::params;
use uuid::Uuid;

use super::markdown::{ChunkBudget, ExtractionMethod, Locator, MarkdownSection, parse_text};
use super::{BotLibrary, Document, IndexResult, JobProgress, PreparedIndex, Stage, clear_chunks};
use crate::lexical;

/// Queue text assets with this version and `ParseStatus::Pending`.
pub const TEXT_PARSER_VERSION: &str = "text-v1";

/// One current-Bot body match. Smaller rank values are better.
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
            tokio::task::spawn_blocking(move || prepare_text(&filename, &bytes)).await?
        })
        .await
    }
}

pub(super) fn prepare_text(filename: &str, bytes: &[u8]) -> Result<IndexResult> {
    prepare_markdown([parse_text(filename, bytes)?], ChunkBudget::default())
}

/// Prepare a complete replacement for the document claimed by `run_next`.
/// Run this on a blocking thread alongside the format parser. The document
/// retains the claim's parser version and the chunker records its own settings.
pub fn prepare_markdown(
    sections: impl IntoIterator<Item = MarkdownSection>,
    budget: ChunkBudget,
) -> Result<IndexResult> {
    Ok(IndexResult::Prepared(prepare_chunks(sections, budget)?))
}

pub(super) fn prepare_chunks(
    sections: impl IntoIterator<Item = MarkdownSection>,
    budget: ChunkBudget,
) -> Result<PreparedIndex> {
    let PreparedIndex(append) = prepare_append(sections, budget)?;
    Ok(PreparedIndex(Box::new(move |tx, id| {
        clear_chunks(tx, id)?;
        append(tx, id)
    })))
}

/// Keep already published chunks, their row IDs and model-tagged vectors intact.
pub(super) fn prepare_append(
    sections: impl IntoIterator<Item = MarkdownSection>,
    budget: ChunkBudget,
) -> Result<PreparedIndex> {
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
    Ok(PreparedIndex(Box::new(move |tx, id| {
        let offset: usize = tx.query_row(
            "SELECT coalesce(max(chunk_index) + 1, 0) FROM document_chunks WHERE document_id = ?1",
            [id.as_bytes()],
            |row| row.get(0),
        )?;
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
                    offset + position,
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
    })))
}
