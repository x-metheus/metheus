//! Parse and tokenize outside the Store. Only the guarded job commit writes chunks.

use anyhow::{Context, Result, ensure};
use rusqlite::params;
use uuid::Uuid;

use super::markdown::{
    ChunkBudget, ExtractionMethod, Locator, MarkdownSection, PhysicalCell, StructuredEvidence,
    parse_text,
};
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
    pub(in crate::store) evidence_kind: EvidenceKind,
    pub(in crate::store) cells: Vec<PhysicalCell>,
    pub rank: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::store) enum EvidenceKind {
    Plain,
    Unverifiable,
    TrustedCells,
}

impl EvidenceKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Unverifiable => "unverifiable",
            Self::TrustedCells => "trusted_cells",
        }
    }
}

impl rusqlite::types::FromSql for EvidenceKind {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        match value.as_str()? {
            "plain" => Ok(Self::Plain),
            "unverifiable" => Ok(Self::Unverifiable),
            "trusted_cells" => Ok(Self::TrustedCells),
            _ => Err(rusqlite::types::FromSqlError::InvalidType),
        }
    }
}

impl ChunkBudget {
    pub(super) fn version(self) -> String {
        format!("markdown-v1:{}:{}", self.max_tokens, self.overlap)
    }
}

impl BotLibrary {
    pub(super) fn chunk_budget(&self) -> ChunkBudget {
        let mut budget = ChunkBudget::default();
        if let Some(provider) = &self.store.library_provider {
            let ceiling = provider.max_tokens();
            if ceiling > 0 {
                budget.max_tokens = budget.max_tokens.min(ceiling);
                budget.overlap = budget.overlap.min(budget.max_tokens / 4);
            }
        }
        budget
    }

    /// Claim one pending text document. The caller resolves the claimed asset
    /// or authorized Workspace Link, retaining ownership of source access.
    pub async fn parse_next_text<F, Fut>(&self, read: F) -> Result<JobProgress>
    where
        F: FnOnce(Document) -> Fut + Send,
        Fut: Future<Output = Result<Vec<u8>>> + Send,
    {
        self.run_job(
            Stage::Parse,
            Some(TEXT_PARSER_VERSION.to_owned()),
            |document, permit| async move {
                let filename = document
                    .filename
                    .clone()
                    .context("missing source filename")?;
                let bytes = read(document).await?;
                let budget = self.chunk_budget();
                tokio::task::spawn_blocking(move || {
                    let _slot = permit;
                    prepare_text(&filename, &bytes, budget)
                })
                .await?
            },
        )
        .await
    }
}

pub(super) fn prepare_text(
    filename: &str,
    bytes: &[u8],
    budget: ChunkBudget,
) -> Result<IndexResult> {
    prepare_markdown([parse_text(filename, bytes)?], budget)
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
    Ok(prepare_insert(budget.split(sections)?, budget))
}

/// Split already extracted sections without re-running OCR or invalidating
/// the page ledger. Their heading paths have already been resolved.
pub(super) fn repartition(chunks: Vec<ChunkHit>, budget: ChunkBudget) -> Result<IndexResult> {
    let mut sections = Vec::new();
    for chunk in chunks {
        let locator = match (
            chunk.page_number,
            chunk.sheet,
            chunk.row_start,
            chunk.row_end,
        ) {
            (Some(n), _, _, _) => Locator::Page(n), // slides share the physical page column
            (_, Some(name), Some(row_start), Some(row_end)) => Locator::Sheet {
                name,
                row_start,
                row_end,
            },
            _ => Locator::Document,
        };
        let structured_evidence = match chunk.evidence_kind {
            EvidenceKind::TrustedCells => StructuredEvidence::TrustedCells(chunk.cells),
            EvidenceKind::Unverifiable => StructuredEvidence::Unverifiable,
            EvidenceKind::Plain => StructuredEvidence::Plain,
        };
        let section = MarkdownSection {
            markdown: chunk.text,
            locator,
            section_path: chunk.section_path,
            extraction_method: chunk.extraction_method,
            structured_evidence,
        };
        sections.extend(budget.split([section])?);
    }
    let PreparedIndex(insert) = prepare_insert(sections, budget);
    Ok(IndexResult::Rechunked(PreparedIndex(Box::new(
        move |tx, id| {
            tx.execute(
                "DELETE FROM document_chunks WHERE document_id = ?1",
                [id.as_bytes()],
            )?;
            insert(tx, id)
        },
    ))))
}

fn prepare_insert(sections: Vec<MarkdownSection>, budget: ChunkBudget) -> PreparedIndex {
    let version = budget.version();
    let chunks = sections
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
    PreparedIndex(Box::new(move |tx, id| {
        let offset: usize = tx.query_row(
            "SELECT coalesce(max(chunk_index) + 1, 0) FROM document_chunks WHERE document_id = ?1",
            [id.as_bytes()],
            |row| row.get(0),
        )?;
        // An OCR or VLM append cannot certify the budget of preceding chunks.
        if offset == 0 {
            tx.execute(
                "UPDATE documents SET chunker_version = ?2 WHERE document_id = ?1",
                params![id.as_bytes(), version],
            )?;
        }
        let revision: i64 = tx.query_row(
            "SELECT document_revision FROM documents WHERE document_id = ?1",
            [id.as_bytes()],
            |row| row.get(0),
        )?;
        let mut insert = tx.prepare(
            "INSERT INTO document_chunks(document_id, chunk_index, text, section_path, page_number,
                     sheet, row_start, row_end, extraction_method, evidence_kind)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) RETURNING chunk_id",
        )?;
        let mut index =
            tx.prepare("INSERT INTO document_chunks_fts(rowid, tokens) VALUES (?1, ?2)")?;
        let mut cells_insert = tx.prepare(
            "INSERT INTO document_cells(document_id, document_revision, chunk_id, sheet,
                section_path, physical_row, physical_column, value, source_span_start,
                source_span_end) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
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
            let structured_evidence = section.structured_evidence;
            let evidence_kind = match &structured_evidence {
                StructuredEvidence::Plain => EvidenceKind::Plain,
                StructuredEvidence::Unverifiable => EvidenceKind::Unverifiable,
                StructuredEvidence::TrustedCells(_) => EvidenceKind::TrustedCells,
            };
            let markdown = section.markdown;
            let section_path = section.section_path;
            let row_id: i64 = insert.query_row(
                params![
                    id.as_bytes(),
                    offset + position,
                    markdown,
                    section_path,
                    page,
                    sheet,
                    start,
                    end,
                    section.extraction_method.as_str(),
                    evidence_kind.as_str()
                ],
                |row| row.get(0),
            )?;
            index.execute(params![row_id, tokens])?;
            if let StructuredEvidence::TrustedCells(cells) = structured_evidence {
                for cell in cells {
                    ensure!(
                        cell.source_span.end <= markdown.len(),
                        "cell span exceeds chunk"
                    );
                    cells_insert.execute(params![
                        id.as_bytes(),
                        revision,
                        row_id,
                        cell.sheet,
                        cell.section_path,
                        cell.row,
                        cell.column,
                        cell.value,
                        i64::try_from(cell.source_span.start)?,
                        i64::try_from(cell.source_span.end)?,
                    ])?;
                }
            }
        }
        Ok(())
    }))
}
