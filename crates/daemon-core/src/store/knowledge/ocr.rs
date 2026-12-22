//! Local recognition runs only for images and physical PDF pages without text.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use rusqlite::params;

use super::jobs::WorkerPermit;
use super::markdown::{ExtractionMethod, Locator, MarkdownSection, StructuredEvidence};
use super::{BotLibrary, Document, IndexResult, PreparedIndex, chunks::prepare_append, pdf};
use crate::attachments::image_format;

/// Synchronous, on-device recognition of one verified image or rendered PNG.
/// The scheduler owns concurrency, cancellation, page selection and publication.
pub(in crate::store) type HostOcr = Arc<dyn Fn(&[u8]) -> Result<String> + Send + Sync>;

#[cfg(target_os = "macos")]
mod vision;
#[cfg(any(windows, test))]
pub(super) mod winrt;

pub(in crate::store) fn detect() -> Option<HostOcr> {
    #[cfg(target_os = "macos")]
    if vision::available() {
        return Some(Arc::new(vision::recognize));
    }
    #[cfg(windows)]
    if let Some(recognize) = winrt::detect() {
        return Some(recognize);
    }
    None
}

impl BotLibrary {
    pub(super) async fn prepare_ocr(
        &self,
        doc: Document,
        permit: WorkerPermit,
    ) -> Result<IndexResult> {
        let Some(recognize) = &self.store.library_ocr else {
            return Ok(IndexResult::OcrUnavailable);
        };
        let revision = doc.document_revision;
        let pages = if doc.parser_version.as_deref() == Some(pdf::VERSION) {
            self.pdf_pages(doc.id, revision)
                .await?
                .into_iter()
                .filter(|page| page.extraction_method.is_none())
                .map(|page| Some(page.page_number))
                .collect::<Vec<_>>()
        } else {
            ensure!(
                doc.media_type.as_deref().and_then(image_format).is_some(),
                "expected image"
            );
            vec![None]
        };
        let mut sections = Vec::with_capacity(pages.len());
        let mut recognized_pages = Vec::new();
        let mut remaining = pdf::MAX_TEXT;
        for &page in &pages {
            let bytes = match page {
                Some(number) => self
                    .render_pdf_page_with_worker(doc.id, revision, number, Some(permit.clone()))
                    .await?
                    .context("PDF page no longer available")?,
                None => self.document_bytes(&doc, Some(permit.clone())).await?,
            };
            let recognize = recognize.clone();
            let slot = permit.clone();
            let markdown = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                recognize(&bytes)
            })
            .await??;
            ensure!(
                markdown.len() <= pdf::MAX_PAGE_TEXT.min(remaining),
                "OCR text exceeds limit"
            );
            remaining -= markdown.len();
            // A blank back in a duplex scan contributes no evidence or page marker.
            if markdown.trim().is_empty() {
                continue;
            }
            recognized_pages.extend(page);
            sections.push(MarkdownSection {
                markdown,
                section_path: None,
                locator: page.map_or(Locator::Document, Locator::Page),
                extraction_method: ExtractionMethod::OsOcr,
                structured_evidence: StructuredEvidence::Plain,
            });
        }
        ensure!(!sections.is_empty(), "OCR returned no text");
        let partial = sections.len() < pages.len();
        let budget = self.chunk_budget();
        let PreparedIndex(append) = tokio::task::spawn_blocking(move || {
            let _slot = permit;
            prepare_append(sections, budget)
        })
        .await??;
        let prepared = PreparedIndex(Box::new(move |tx, id| {
            for page in recognized_pages {
                let changed = tx.execute(
                    "UPDATE pdf_pages SET extraction_method = 'os_ocr'
                     WHERE document_id = ?1 AND page_number = ?2 AND extraction_method IS NULL",
                    params![id.as_bytes(), page],
                )?;
                ensure!(changed == 1, "PDF page changed during OCR");
            }
            append(tx, id)
        }));
        Ok(if partial {
            IndexResult::PreparedNeedsOcr(prepared)
        } else {
            IndexResult::Prepared(prepared)
        })
    }
}
