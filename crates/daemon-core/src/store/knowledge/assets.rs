//! Bot-private originals. The only filename on disk is derived from the asset UUID.

use std::io::{Read, Write};

use anyhow::{Context, Result, ensure};
use cap_std::fs::{Dir, OpenOptions};
use chrono::{DateTime, SecondsFormat, Utc};
use futures::{Stream, StreamExt};
use metheus_private_fs::is_singly_linked_file;
use metheus_protocol::library::{MAX_DOCUMENT_BYTES, MAX_IMAGE_BYTES, UploadReceipt, UploadTarget};
use ring::digest::{SHA256, digest};
use rusqlite::{OptionalExtension, Transaction, params};
use url::Url;
use uuid::Uuid;

use super::jobs::WorkerPermit;
use super::markdown::{ChunkBudget, parse_docx, parse_pptx, spreadsheet};
use super::{
    AssetOrigin, BotLibrary, Document, IndexResult, JobProgress, KnowledgeIndex, Stage,
    TEXT_PARSER_VERSION, insert_document, pdf, prepare_markdown,
};
use crate::attachments::{Metadata, Stored, decode_static_image, image_format};

mod archive;
pub use archive::checked_archive;
pub(super) use archive::{ODS, PPTX, XLS, XLSX, checked_office_archive};
mod cleanup;
mod format;
mod prompt;
mod submissions;
mod workspace;
pub(super) use format::Format;
pub use workspace::StagedFile;

pub(super) const DOCX_PARSER_VERSION: &str = "docx-v1";
pub(super) const PPTX_PARSER_VERSION: &str = "pptx-v1";
const IMAGE_VERSION: &str = "image-v1";
pub(super) const IMAGE_DIMENSION: u32 = 4096;

#[derive(Debug)]
pub enum UploadError {
    Invalid,
    TooLarge,
    Quota,
    KeyConflict,
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Library upload rejected: {self:?}")
    }
}
impl std::error::Error for UploadError {}

#[derive(Debug)]
pub struct Upload {
    pub target: UploadTarget,
    pub key: Uuid,
    pub filename: String,
    pub media_type: Option<String>,
}

pub(super) struct WebCapture {
    url: Url,
    captured_at: DateTime<Utc>,
}

impl WebCapture {
    pub(super) fn timestamp(&self) -> String {
        self.captured_at
            .to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    pub(super) fn header(&self) -> String {
        format!("Source: {}\nCaptured: {}\n\n", self.url, self.timestamp())
    }
}

impl Document {
    pub(super) fn web_capture(&self) -> Option<WebCapture> {
        if self.origin != AssetOrigin::WebSnapshot.as_str() {
            return None;
        }
        Some(WebCapture {
            url: Url::parse(self.source_uri.as_deref()?).ok()?,
            captured_at: DateTime::from_timestamp_millis(self.created_at)?,
        })
    }
}

impl BotLibrary {
    /// Archive an approved public page in the same transaction as its private
    /// original. Only the document carries provenance into retrieval. A title
    /// can cross Bot boundaries, so derive it from neither the URI nor page text.
    pub async fn save_web_snapshot(&self, url: Url, markdown: String) -> Result<(Uuid, String)> {
        self.save_web_snapshot_at(url, markdown, Utc::now()).await
    }

    pub(super) async fn save_web_snapshot_at(
        &self,
        url: Url,
        markdown: String,
        captured_at: DateTime<Utc>,
    ) -> Result<(Uuid, String)> {
        let upload = Upload {
            target: UploadTarget::Library,
            key: Uuid::new_v4(),
            filename: format!(
                "Web snapshot {} UTC.md",
                captured_at.format("%Y-%m-%d %H%M%S%.3f")
            ),
            media_type: Some("text/markdown".into()),
        };
        let capture = WebCapture { url, captured_at };
        let body = futures::stream::iter([Ok::<_, ()>(capture.header()), Ok(markdown)]);
        let receipt = self
            .ingest(upload, body, Some(capture), std::convert::identity)
            .await?;
        Ok((
            receipt.document_id.context("missing web snapshot")?,
            receipt.filename,
        ))
    }

    /// Consume raw frames under a shared memory bound. Disconnect, deletion or a
    /// failed check drops the buffer without leaving any unverified file behind.
    pub async fn upload<B: AsRef<[u8]>, E>(
        &self,
        upload: Upload,
        body: impl Stream<Item = Result<B, E>> + Unpin,
    ) -> Result<UploadReceipt> {
        self.ingest(upload, body, None, std::convert::identity)
            .await
    }

    // Construct the owner on the Store worker. Cancellation between the file
    // commit and delivery of the result must also drop a Workspace stage.
    async fn ingest<B: AsRef<[u8]>, E, T: Send + 'static>(
        &self,
        upload: Upload,
        mut body: impl Stream<Item = Result<B, E>> + Unpin,
        capture: Option<WebCapture>,
        finish: impl FnOnce(UploadReceipt) -> T + Send + 'static,
    ) -> Result<T> {
        let format = Format::for_upload(&upload)?;
        let mut deleted = self.store.watch_library_deletion(self.bot).await?;
        let permit = tokio::select! {
            _ = deleted.changed() => return Err(super::LibraryBotUnavailable.into()),
            permit = self.store.library_transfers.clone().acquire_owned() => permit?,
        };
        let mut bytes = Vec::new();
        loop {
            let frame = tokio::select! {
                biased;
                _ = deleted.changed() => return Err(super::LibraryBotUnavailable.into()),
                frame = body.next() => frame,
            };
            let Some(frame) = frame else { break };
            let chunk = frame.map_err(|_| UploadError::Invalid)?;
            ensure!(
                chunk.as_ref().len() <= format.limit() - bytes.len(),
                UploadError::TooLarge
            );
            bytes.extend_from_slice(chunk.as_ref());
        }
        let (permit, bytes, hash) = tokio::task::spawn_blocking(move || -> Result<_> {
            format.verify(&bytes)?;
            let hash = digest(&SHA256, &bytes);
            Ok((permit, bytes, hash))
        })
        .await??;
        let bot = self.bot;
        let quota = self.store.library_quota;
        let index = self.clone();
        // Store operations run on a blocking worker. If the HTTP task disappears
        // while queued or syncing the file, abort before the SQLite commit.
        let (request, _lifetime) = tokio::sync::oneshot::channel::<()>();
        self.store.with_library_write(bot, move |_, db, directory, commit| {
            ensure!(!request.is_closed(), "upload cancelled");
            let _permit = permit;
            let tx = db.transaction()?;
            if let Some(receipt) = upload.retry(&tx, bot, hash.as_ref())? {
                return Ok(finish(receipt));
            }
            let used: u64 = tx.query_row(
                "SELECT coalesce(sum(byte_size), 0) FROM library_assets WHERE bot_id = ?1",
                [bot.as_bytes()], |row| row.get(0),
            )?;
            ensure!(bytes.len() as u64 <= quota.saturating_sub(used), UploadError::Quota);
            let id = Uuid::new_v4();
            let receipt = UploadReceipt {
                asset_id: id,
                document_id: (upload.target == UploadTarget::Library).then(Uuid::new_v4),
                filename: upload.filename,
                media_type: format.media_type.into(),
                byte_size: bytes.len() as u32,
            };
            tx.execute("INSERT INTO library_assets(asset_id, bot_id, filename, media_type, byte_size, content_hash, upload_key, created_at)
                        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id.as_bytes(), bot.as_bytes(), receipt.filename, receipt.media_type, receipt.byte_size,
                    hash.as_ref(), upload.key.to_string(), Utc::now().timestamp_millis()])?;
            if let Some(document) = receipt.document_id {
                let title = receipt.filename.clone();
                if let Some(capture) = capture {
                    let mut doc = format.document(document, id, title, AssetOrigin::WebSnapshot);
                    doc.source_uri = Some(capture.url.into());
                    super::insert_document_at(&tx, &index, doc, capture.captured_at.timestamp_millis())?;
                } else {
                    insert_document(&tx, &index, format.document(document, id, title, AssetOrigin::LibraryUpload))?;
                }
            }
            let dir = directory()?;
            let file = create_original(&dir, id)?;
            let result = write_original(&dir, file, &bytes).and_then(|()| {
                ensure!(!request.is_closed(), "upload cancelled");
                if receipt.document_id.is_some() {
                    commit(tx)?;
                } else {
                    tx.commit()?;
                }
                Ok(())
            });
            if let Err(error) = result {
                index.discard_unpublished(db, &dir, id, receipt.byte_size.into())?;
                return Err(error);
            }
            if let Some(id) = receipt.document_id {
                index.dispatch_private([id]);
            }
            Ok(finish(receipt))
        }).await
    }

    /// Queue newly committed or recovered documents. Claims remain versioned
    /// and conditional, so redundant dispatch after a retry is harmless.
    pub fn dispatch_private<I>(&self, documents: I)
    where
        I: IntoIterator<Item = Uuid> + Send + 'static,
        I::IntoIter: Send,
    {
        let index = self.clone();
        tokio::spawn(async move {
            for id in documents {
                let result = tokio::select! {
                    biased;
                    _ = index.store.shutdown().wait_for_request() => break,
                    result = index.parse_document(id) => result,
                };
                if let Err(error) = result {
                    if error.is::<super::LibraryBotUnavailable>() {
                        break;
                    }
                    crate::logging::failure(
                        "library_parse_failed",
                        "Could not index Library document",
                        &error,
                    );
                }
            }
        });
    }

    async fn parse_document(&self, id: Uuid) -> Result<()> {
        enum Parser {
            Blocking(fn(&Document, &[u8], ChunkBudget) -> Result<IndexResult>),
            Pdf,
            Image,
        }

        // Select a supported processor before claiming. The guarded claim checks
        // both this version and job_document again, including after a reindex.
        let Some((_, document)) = self.document(id).await? else {
            return Ok(());
        };
        let version = document.parser_version.as_deref().unwrap_or_default();
        let parser = match version {
            TEXT_PARSER_VERSION => Parser::Blocking(|doc, bytes, budget| {
                let name = doc.filename.as_deref().context("missing source filename")?;
                // Keep the exact source URL in the private original and metadata
                // index. Never copy its path or query into model-visible chunks.
                let bytes = if doc.origin == AssetOrigin::WebSnapshot.as_str() {
                    let capture = doc.web_capture().context("missing web provenance")?;
                    bytes
                        .strip_prefix(capture.header().as_bytes())
                        .context("web provenance changed")?
                } else {
                    bytes
                };
                super::chunks::prepare_text(name, bytes, budget)
            }),
            DOCX_PARSER_VERSION => {
                Parser::Blocking(|_, bytes, budget| prepare_markdown(parse_docx(bytes)?, budget))
            }
            PPTX_PARSER_VERSION => {
                Parser::Blocking(|_, bytes, budget| prepare_markdown(parse_pptx(bytes)?, budget))
            }
            spreadsheet::VERSION => Parser::Blocking(|doc, bytes, budget| {
                let sheets = spreadsheet::parse(doc.media_type.as_deref(), bytes)?;
                prepare_markdown(sheets.iter().map(spreadsheet::Sheet::summary), budget)
            }),
            pdf::VERSION => Parser::Pdf,
            IMAGE_VERSION => Parser::Image,
            _ => return Ok(()),
        };
        let mut worker = self.clone();
        worker.job_document = Some(id);
        if document.parse_status == super::ParseStatus::Pending {
            let progress = match parser {
                Parser::Blocking(parse) => worker.run_blocking_parser(version, parse).await?,
                Parser::Pdf => {
                    worker
                        .run_job(
                            Stage::Parse,
                            Some(version.to_owned()),
                            |doc, permit| async move {
                                let bytes = self.document_bytes(&doc, Some(permit.clone())).await?;
                                pdf::prepare(bytes, self.chunk_budget(), permit).await
                            },
                        )
                        .await?
                }
                Parser::Image => {
                    worker
                        .run_next(Stage::Parse, version, |_| async {
                            Ok(IndexResult::NeedsOcr)
                        })
                        .await?
                }
            };
            if progress == JobProgress::Discarded {
                return Ok(());
            }
        }
        if matches!(version, pdf::VERSION | IMAGE_VERSION) {
            worker
                .run_job(Stage::Ocr, Some(version.to_owned()), |doc, permit| {
                    self.prepare_ocr(doc, permit)
                })
                .await?;
        }
        Ok(())
    }

    pub(super) async fn run_blocking_parser(
        &self,
        version: &str,
        parse: impl FnOnce(&Document, &[u8], ChunkBudget) -> Result<IndexResult> + Send + 'static,
    ) -> Result<JobProgress> {
        let budget = self.chunk_budget();
        self.run_job(
            Stage::Parse,
            Some(version.to_owned()),
            |doc, permit| async move {
                let bytes = self.document_bytes(&doc, Some(permit.clone())).await?;
                tokio::task::spawn_blocking(move || {
                    let _slot = permit;
                    parse(&doc, &bytes, budget)
                })
                .await?
            },
        )
        .await
    }

    pub(super) async fn document_bytes(
        &self,
        doc: &Document,
        worker: Option<WorkerPermit>,
    ) -> Result<Vec<u8>> {
        if doc.storage_mode == "workspace_link" {
            let (id, revision, bot) = (doc.id, doc.document_revision, self.bot);
            let bytes = self
                .store
                .with_verified_library(bot, Some(id), move |db, _, _, bytes| {
                    super::read::readable_document(db, bot, id, Some(revision))?
                        .and(bytes)
                        .context("Workspace Link unavailable")
                })
                .await?;
            let format =
                Format::for_file(doc.filename.as_deref().context("missing filename")?, None)?;
            return tokio::task::spawn_blocking(move || {
                let _slot = worker;
                format.verify(&bytes)?;
                Ok(bytes)
            })
            .await?;
        }
        self.asset(doc.asset_id.context("missing private asset id")?)
            .await?
            .map(|asset| asset.content)
            .context("missing private asset")
    }

    /// Verify the live source again after decoding or rendering outside the Store.
    pub(super) async fn visual_source(&self, id: Uuid, revision: i64) -> Result<Option<Document>> {
        Ok(self
            .document(id)
            .await?
            .map(|(_, doc)| doc)
            .filter(|doc| doc.document_revision == revision && doc.source_status == "available"))
    }

    /// Preview an authorized image directly from the Workspace without storing a copy.
    pub async fn linked_image(&self, id: Uuid, revision: i64) -> Result<Option<(String, Vec<u8>)>> {
        let _permit = self.store.library_transfers.acquire().await?;
        let Some(doc) = self.visual_source(id, revision).await? else {
            return Ok(None);
        };
        let Some(mime) = doc
            .media_type
            .as_deref()
            .filter(|mime| image_format(mime).is_some())
        else {
            return Ok(None);
        };
        if doc.storage_mode != "workspace_link" {
            return Ok(None);
        }
        let bytes = self.document_bytes(&doc, None).await?;
        ensure!(bytes.len() <= MAX_IMAGE_BYTES, "linked image exceeds limit");
        Ok(self
            .visual_source(id, revision)
            .await?
            .map(|_| (mime.to_owned(), bytes)))
    }

    /// Generate a bounded PNG on demand so there is no second copy to invalidate or sweep.
    pub async fn thumbnail(&self, id: Uuid) -> Result<Option<Vec<u8>>> {
        let permit = self.store.library_transfers.clone().acquire_owned().await?;
        let Some(asset) = self.asset(id).await? else {
            return Ok(None);
        };
        if asset.metadata.media_type == "application/pdf" {
            let bytes = asset.content;
            return self.pdf_thumbnail(bytes).await.map(Some);
        }
        let Some(format) = image_format(&asset.metadata.media_type) else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let image = decode_static_image(format, &asset.content, IMAGE_DIMENSION)
                .ok_or(UploadError::Invalid)?;
            let mut png = std::io::Cursor::new(Vec::new());
            image
                .thumbnail(256, 256)
                .write_to(&mut png, image::ImageFormat::Png)?;
            Ok(Some(png.into_inner()))
        })
        .await?
    }

    /// Read only the current Bot's verified original, including retained Timeline references.
    pub async fn asset(&self, id: Uuid) -> Result<Option<Stored>> {
        let bot = self.bot;
        self.store
            .with_library_state(bot, move |main, db, directory, _| {
                Asset::find(main, db, bot, id)?
                    .map(|asset| asset.read(directory()?))
                    .transpose()
            })
            .await
    }
}

struct Asset {
    metadata: Metadata,
    size: u64,
    hash: Vec<u8>,
}

impl Asset {
    fn find(
        main: &rusqlite::Connection,
        db: &rusqlite::Connection,
        bot: Uuid,
        id: Uuid,
    ) -> Result<Option<Self>> {
        // A committed message owns the original even before document_messages
        // is projected. Both reads run under the same Store lease as removal.
        let pending: bool = main.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_library_submissions WHERE bot_id = ?1 AND asset_id = ?2)",
            params![bot.as_bytes(), id.as_bytes()], |row| row.get(0),
        )?;
        let asset = db
            .query_row(
                "SELECT a.filename, a.media_type, a.byte_size, a.content_hash FROM library_assets a
             LEFT JOIN documents d ON d.bot_id = a.bot_id AND d.asset_id = a.asset_id
             WHERE a.bot_id = ?1 AND a.asset_id = ?2 AND (
                (d.id IS NULL AND a.upload_key IS NOT NULL) OR d.removed_from_library = 0
                OR ?3 OR EXISTS (SELECT 1 FROM document_messages WHERE document_id = d.document_id))",
                params![bot.as_bytes(), id.as_bytes(), pending],
                |row| {
                    let metadata = Metadata {
                        id,
                        name: row.get(0)?,
                        media_type: row.get(1)?,
                        available: true,
                    };
                    Ok(Self {
                        metadata,
                        size: row.get(2)?,
                        hash: row.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(asset)
    }

    fn read(self, directory: Dir) -> Result<Stored> {
        let content = read_original(directory, self.metadata.id, self.size, &self.hash)?;
        Ok(Stored {
            metadata: self.metadata,
            content,
        })
    }
}

/// Only a successful exclusive create gives rollback ownership of this path.
fn create_original(dir: &Dir, id: Uuid) -> std::io::Result<cap_std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    dir.open_with(original(id), &options)
}

fn write_original(_dir: &Dir, mut file: cap_std::fs::File, bytes: &[u8]) -> Result<()> {
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    #[cfg(unix)]
    _dir.open(".")?.sync_all()?;
    Ok(())
}

fn original(id: Uuid) -> String {
    format!("{id}.original")
}

pub(super) fn read_original(dir: Dir, id: Uuid, size: u64, hash: &[u8]) -> Result<Vec<u8>> {
    let (file, _) = crate::workspace_path::open_regular(dir, &original(id))?;
    let metadata = file.metadata()?;
    ensure!(
        is_singly_linked_file(&metadata)
            && metadata.len() == size
            && size <= MAX_DOCUMENT_BYTES as u64,
        "invalid private asset"
    );
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(size + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == size && digest(&SHA256, &bytes).as_ref() == hash,
        "private asset changed"
    );
    Ok(bytes)
}

impl Upload {
    fn retry(&self, tx: &Transaction<'_>, bot: Uuid, hash: &[u8]) -> Result<Option<UploadReceipt>> {
        let prior = tx.query_row(
            "SELECT a.asset_id, a.filename, a.media_type, a.byte_size, a.content_hash,
                    d.document_id, d.origin, d.removed_from_library
             FROM library_assets a LEFT JOIN documents d ON a.asset_id = d.asset_id AND a.bot_id = d.bot_id
             WHERE a.bot_id = ?1 AND a.upload_key = ?2",
            params![bot.as_bytes(), self.key.to_string()], |row| {
                let receipt = UploadReceipt {
                    asset_id: Uuid::from_bytes(row.get(0)?),
                    filename: row.get(1)?,
                    media_type: row.get(2)?,
                    byte_size: row.get(3)?,
                    document_id: row.get::<_, Option<_>>(5)?.map(Uuid::from_bytes),
                };
                Ok((receipt, row.get::<_, Vec<u8>>(4)?, row.get::<_, Option<String>>(6)?, row.get::<_, Option<bool>>(7)?))
            }).optional()?;
        let Some((mut receipt, stored_hash, origin, removed)) = prior else {
            return Ok(None);
        };
        ensure!(
            removed != Some(true)
                && self.filename == receipt.filename
                && hash == stored_hash
                && matches!(
                    (self.target, origin.as_deref()),
                    (UploadTarget::Chat, None | Some("chat_upload"))
                        | (UploadTarget::Library, Some("library_upload"))
                ),
            UploadError::KeyConflict
        );
        if self.target == UploadTarget::Chat {
            receipt.document_id = None;
        }
        Ok(Some(receipt))
    }
}
