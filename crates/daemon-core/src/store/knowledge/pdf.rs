//! Physical PDF pages are one-based everywhere outside the engine.

use std::time::Duration;

use anyhow::{Result, ensure};
use metheus_protocol::library::{MAX_DOCUMENT_BYTES, MAX_IMAGE_BYTES};
use pdf_oxide::{
    PdfDocument,
    rendering::{RenderOptions, render_page_fit},
};
use rusqlite::params;
use tokio::sync::{Semaphore, oneshot};
use uuid::Uuid;

use super::jobs::WorkerPermit;
use super::markdown::{
    ChunkBudget, ExtractionMethod, Locator, MarkdownSection, StructuredEvidence,
};
use super::{BotLibrary, IndexResult, PreparedIndex, chunks::prepare_chunks, clear_chunks};

pub(super) const VERSION: &str = "pdf-v1";
const MAX_PAGES: usize = 512;
const MAX_PAGE_CONTENT: usize = 4 * 1024 * 1024;
const MAX_CONTENT: usize = 64 * 1024 * 1024;
pub(super) const MAX_PAGE_TEXT: usize = 128 * 1024;
pub(super) const MAX_TEXT: usize = 2 * 1024 * 1024;
const MAX_SOURCE_PIXELS: u64 = 16_000_000;
const THUMBNAIL_BYTES: usize = 64 * 1024;
const THUMBNAIL_EDGE: u32 = 256;
const PAGE_EDGE: u32 = 1600;

// Keep the permit on the blocking thread even if the caller goes away. A
// synchronous engine call can only observe cancellation between operations.
static PDF_WORKERS: Semaphore = Semaphore::const_new(super::WORKER_LIMIT);

async fn process<T: Send + 'static>(
    bytes: Vec<u8>,
    worker: Option<WorkerPermit>,
    work: impl FnOnce(&PdfDocument, usize, oneshot::Sender<()>) -> Result<T> + Send + 'static,
) -> Result<T> {
    ensure!(bytes.len() <= MAX_DOCUMENT_BYTES, "PDF exceeds input limit");
    let (cancel, _lifetime) = oneshot::channel();
    tokio::time::timeout(Duration::from_secs(30), async move {
        let permit = PDF_WORKERS.acquire().await?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _slot = worker;
            ensure!(!cancel.is_closed(), "PDF processing cancelled");
            let pdf = PdfDocument::from_bytes(bytes)?;
            let count = pdf.page_count()?;
            ensure!((1..=MAX_PAGES).contains(&count), "invalid PDF page count");
            work(&pdf, count, cancel)
        })
        .await?
    })
    .await?
}

// Check the decoded stream before interpreting operators. pdf_oxide caches
// each page's stream, so extraction also budgets their combined size.
fn content_size(pdf: &PdfDocument, index: usize) -> Result<usize> {
    let size = pdf.get_page_content_data(index)?.len();
    ensure!(size <= MAX_PAGE_CONTENT, "PDF page stream exceeds limit");
    Ok(size)
}

#[derive(Debug)]
pub struct PdfPage {
    pub page_number: u32,
    /// None means this page needs OCR and has no published text.
    pub extraction_method: Option<ExtractionMethod>,
}

impl BotLibrary {
    /// Render a single one-based page as a PNG up to 1600 px per edge. A
    /// missing, removed, disconnected, or superseded PDF supplies no image.
    pub async fn render_pdf_page(
        &self,
        id: Uuid,
        revision: i64,
        page_number: u32,
    ) -> Result<Option<Vec<u8>>> {
        self.render_pdf_page_with_worker(id, revision, page_number, None)
            .await
    }

    pub(super) async fn render_pdf_page_with_worker(
        &self,
        id: Uuid,
        revision: i64,
        page_number: u32,
        worker: Option<WorkerPermit>,
    ) -> Result<Option<Vec<u8>>> {
        let _permit = self.store.library_transfers.acquire().await?;
        let Some(doc) = self.visual_source(id, revision).await? else {
            return Ok(None);
        };
        if doc.media_type.as_deref() != Some("application/pdf") {
            return Ok(None);
        }
        let bytes = self.document_bytes(&doc, worker.clone()).await?;
        let png = self
            .render_pdf(bytes, page_number, PAGE_EDGE, worker)
            .await?;
        Ok(self.visual_source(id, revision).await?.map(|_| png))
    }

    pub(super) async fn pdf_thumbnail(&self, bytes: Vec<u8>) -> Result<Vec<u8>> {
        self.render_pdf(bytes, 1, THUMBNAIL_EDGE, None).await
    }

    async fn render_pdf(
        &self,
        bytes: Vec<u8>,
        page_number: u32,
        edge: u32,
        worker: Option<WorkerPermit>,
    ) -> Result<Vec<u8>> {
        let mut deleted = self.store.watch_library_deletion(self.bot).await?;
        let render = process(bytes, worker, move |pdf, count, cancel| {
            ensure!(
                (1..=count).contains(&(page_number as usize)),
                "invalid PDF page"
            );
            let index = page_number as usize - 1;
            content_size(pdf, index)?;
            let mut remaining = MAX_SOURCE_PIXELS;
            for image in pdf.page_image_handles(index)? {
                let pixels = u64::from(image.width) * u64::from(image.height);
                ensure!(pixels <= remaining, "PDF images exceed pixel limit");
                remaining -= pixels;
            }
            ensure!(!cancel.is_closed(), "PDF render cancelled");
            let mut opts = RenderOptions::default();
            opts.max_output_pixels = u64::from(edge).pow(2);
            let image = render_page_fit(pdf, index, edge, edge, &opts)?;
            ensure!(
                image.width <= edge && image.height <= edge && image.data.len() <= MAX_IMAGE_BYTES,
                "PDF render exceeds limit"
            );
            if edge == THUMBNAIL_EDGE && image.data.len() > THUMBNAIL_BYTES {
                // Dense photos may not compress to the thumbnail budget at 256 px.
                let mut png = std::io::Cursor::new(Vec::new());
                image::load_from_memory_with_format(&image.data, image::ImageFormat::Png)?
                    .thumbnail(120, 120)
                    .write_to(&mut png, image::ImageFormat::Png)?;
                ensure!(
                    png.get_ref().len() <= THUMBNAIL_BYTES,
                    "PDF thumbnail exceeds limit"
                );
                return Ok(png.into_inner());
            }
            Ok(image.data)
        });
        tokio::select! {
            biased;
            _ = deleted.changed() => Err(super::LibraryBotUnavailable.into()),
            output = render => output,
        }
    }

    /// Physical pages in order for the specified, still-readable revision.
    pub async fn pdf_pages(&self, id: Uuid, revision: i64) -> Result<Vec<PdfPage>> {
        let bot = self.bot;
        self.store
            .with_verified_library(bot, Some(id), move |db, _, _, _| {
                let mut query = db.prepare(
                    "SELECT p.page_number, p.extraction_method FROM pdf_pages p
                 JOIN documents d ON d.document_id = p.document_id
                 WHERE d.bot_id = ?1 AND d.document_id = ?2 AND d.document_revision = ?3
                   AND d.removed_from_library = 0 AND d.source_status = 'available'
                   AND d.authorization_revoked = 0 ORDER BY p.page_number",
                )?;
                Ok(query
                    .query_map(params![bot.as_bytes(), id.as_bytes(), revision], |row| {
                        Ok(PdfPage {
                            page_number: row.get(0)?,
                            extraction_method: row.get(1)?,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }
}

pub(super) async fn prepare(
    bytes: Vec<u8>,
    budget: ChunkBudget,
    permit: WorkerPermit,
) -> Result<IndexResult> {
    process(bytes, Some(permit), move |pdf, count, cancel| {
        prepare_pages(pdf, count, cancel, budget)
    })
    .await
}

fn prepare_pages(
    pdf: &PdfDocument,
    count: usize,
    cancel: oneshot::Sender<()>,
    budget: ChunkBudget,
) -> Result<IndexResult> {
    let mut content_remaining = MAX_CONTENT;
    let mut pages = Vec::with_capacity(count);
    let mut sections = Vec::with_capacity(count);
    let mut remaining = MAX_TEXT;
    for index in 0..count {
        ensure!(!cancel.is_closed(), "PDF extraction cancelled");
        let size = content_size(pdf, index)?;
        ensure!(size <= content_remaining, "PDF streams exceed limit");
        content_remaining -= size;
        let markdown = pdf.extract_text(index)?;
        ensure!(
            markdown.len() <= MAX_PAGE_TEXT.min(remaining),
            "PDF text exceeds limit"
        );
        remaining -= markdown.len();
        let page_number = index as u32 + 1;
        let printable = markdown
            .chars()
            .filter(|ch| !ch.is_control() && !ch.is_whitespace())
            .take(30)
            .count();
        let scan = printable < 30 && !pdf.page_image_handles(index)?.is_empty();
        pages.push(PdfPage {
            page_number,
            extraction_method: (!scan).then_some(ExtractionMethod::Parser),
        });
        if !scan && printable > 0 {
            sections.push(MarkdownSection {
                markdown,
                section_path: None,
                locator: Locator::Page(page_number),
                extraction_method: ExtractionMethod::Parser,
                structured_evidence: StructuredEvidence::Plain,
            });
        }
    }
    ensure!(!cancel.is_closed(), "PDF extraction cancelled");
    let needs_ocr = pages.iter().any(|page| page.extraction_method.is_none());
    let PreparedIndex(publish) = if sections.is_empty() {
        PreparedIndex(Box::new(clear_chunks))
    } else {
        prepare_chunks(sections, budget)?
    };
    let prepared = PreparedIndex(Box::new(move |tx, id| {
        publish(tx, id)?;
        let mut insert = tx.prepare("INSERT INTO pdf_pages(document_id, page_number, extraction_method) VALUES (?1, ?2, ?3)")?;
        for page in pages {
            insert.execute(params![
                id.as_bytes(),
                page.page_number,
                page.extraction_method.map(ExtractionMethod::as_str)
            ])?;
        }
        Ok(())
    }));
    Ok(if needs_ocr {
        IndexResult::PreparedNeedsOcr(prepared)
    } else {
        IndexResult::Prepared(prepared)
    })
}
