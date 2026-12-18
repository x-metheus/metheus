//! Status columns are the durable work queue. A claim changes one stage to
//! running. A crash leaves it recoverable, never an unversioned work item.

use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;

use super::{BotLibrary, Document, SELECT_DOCUMENT, Store, read_document};

/// Share the job's slot with synchronous work that can outlive cancellation.
pub(super) type WorkerPermit = Arc<OwnedSemaphorePermit>;

impl Store {
    pub(super) async fn library_bots(&self) -> Result<Vec<Uuid>> {
        self.run(|db| {
            Ok(db
                .connection
                .prepare("SELECT id FROM bots EXCEPT SELECT bot_id FROM pending_library_deletions")?
                .query_map([], |row| row.get(0).map(Uuid::from_bytes))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    /// Requeue claims interrupted by a prior process. Called after replaying
    /// permanent deletions and before admitting workers or serving requests.
    pub async fn recover_library_jobs(&self) -> Result<()> {
        let can_recognize = self.library_ocr.is_some();
        for bot in self.library_bots().await? {
            self.with_library_write(bot, move |_, db, _, commit| {
                let tx = db.transaction()?;
                let recovered = tx.execute(
                    "UPDATE documents SET
                        parse_status = CASE parse_status WHEN 'running' THEN 'pending' ELSE parse_status END,
                        ocr_status = CASE WHEN ocr_status = 'running' OR (?3 AND ocr_status = 'unavailable')
                                          THEN 'pending' ELSE ocr_status END,
                        embed_status = CASE embed_status WHEN 'running' THEN 'pending' ELSE embed_status END,
                        updated_at = ?2
                     WHERE bot_id = ?1 AND removed_from_library = 0
                        AND ('running' IN (parse_status, ocr_status, embed_status)
                             OR (?3 AND ocr_status = 'unavailable' AND parse_status = 'needs_ocr'))",
                    params![bot.as_bytes(), Utc::now().timestamp_millis(), can_recognize],
                )?;
                // Phase 2A uploaded the original but had no PDF parser. Change
                // the version once so a later failure stays failed on restart.
                let upgraded = tx.execute(
                    "UPDATE documents SET parser_version = ?2, parse_status = 'pending',
                        document_revision = document_revision + 1, updated_at = ?3
                     WHERE bot_id = ?1 AND storage_mode = 'private_asset' AND removed_from_library = 0
                       AND source_status = 'available' AND authorization_revoked = 0
                       AND parser_version = 'pdf-pending' AND parse_status = 'unsupported_pending'
                       AND EXISTS (SELECT 1 FROM library_assets a WHERE a.bot_id = ?1
                           AND a.asset_id = documents.asset_id AND a.media_type = 'application/pdf')",
                    params![bot.as_bytes(), super::pdf::VERSION, Utc::now().timestamp_millis()],
                )?;
                if recovered > 0 || upgraded > 0 { commit(tx)?; }
                Ok(())
            }).await?;
        }
        self.recover_workspace_links().await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Parse,
    Ocr,
    Embed,
}

impl Stage {
    fn column(self) -> &'static str {
        match self {
            Self::Parse => "parse_status",
            Self::Ocr => "ocr_status",
            Self::Embed => "embed_status",
        }
    }

    fn eligible(self) -> &'static str {
        match self {
            Self::Parse => "parse_status = 'pending'",
            Self::Ocr => {
                "parse_status = 'needs_ocr' AND ocr_status IN ('not_requested', 'pending')"
            }
            Self::Embed => {
                "embed_status = 'pending' AND (parse_status = 'ready' OR
                (parse_status = 'needs_ocr' AND EXISTS (SELECT 1 FROM document_chunks c
                    WHERE c.document_id = documents.document_id)))"
            }
        }
    }
}

type Publish = Box<dyn FnOnce(&rusqlite::Transaction<'_>, Uuid) -> Result<()> + Send>;

/// Only core processors can supply writes. Prepare bytes, tokens and vectors
/// outside SQLite. The callback only persists them for the admitted document.
pub struct PreparedIndex(pub(crate) Publish);

pub enum IndexResult {
    Prepared(PreparedIndex),
    /// Publish this embedding batch and leave the remaining chunks queued.
    MoreEmbeddings(PreparedIndex),
    /// Atomically replace chunk locators before embedding under a new budget.
    Rechunked(PreparedIndex),
    Ready,
    NeedsOcr,
    OcrUnavailable,
    /// Publish available text and the physical pages still awaiting OCR together.
    PreparedNeedsOcr(PreparedIndex),
    UnsupportedPending,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobProgress {
    Idle,
    Discarded,
    Published(i64),
}

struct Claim {
    id: Uuid,
    revision: i64,
    parser_version: String,
    // OCR can append chunks without changing the revision or, for a partial
    // pass, parse_status. Only publication changes whether OCR is ready.
    embedded_parse_status: Option<&'static str>,
    ocr_ready: bool,
    stage: Stage,
}

impl BotLibrary {
    /// Run one job supported by this processor. All Bots and stages share the
    /// Store's limit. Do CPU-bound preparation on a blocking thread, outside
    /// the Store. `Idle` means no matching work is queued for this processor.
    pub async fn run_next<F, Fut>(
        &self,
        stage: Stage,
        parser_version: &str,
        process: F,
    ) -> Result<JobProgress>
    where
        F: FnOnce(Document) -> Fut + Send,
        Fut: Future<Output = Result<IndexResult>> + Send,
    {
        self.run_job(stage, Some(parser_version.to_owned()), |doc, _| {
            process(doc)
        })
        .await
    }

    // Embedding works on published chunks from any parser. Bind the completion
    // to the actual version claimed, just like a version-specific processor.
    pub(super) async fn run_job<F, Fut>(
        &self,
        stage: Stage,
        parser_version: Option<String>,
        process: F,
    ) -> Result<JobProgress>
    where
        F: FnOnce(Document, WorkerPermit) -> Fut + Send,
        Fut: Future<Output = Result<IndexResult>> + Send,
    {
        // A synchronous native call may outlive cancellation. Let it retain
        // its slot until it returns, without holding the Store lease.
        let permit = Arc::new(self.store.library_workers.clone().acquire_owned().await?);
        let mut deletion = self.store.watch_library_deletion(self.bot).await?;
        let Some(document) = self.claim(stage, parser_version).await? else {
            return Ok(JobProgress::Idle);
        };
        let claim = Claim {
            id: document.id,
            revision: document.document_revision,
            embedded_parse_status: (stage == Stage::Embed)
                .then_some(document.parse_status.as_str()),
            ocr_ready: document.ocr_status == "ready",
            parser_version: document
                .parser_version
                .clone()
                .context("missing parser version")?,
            stage,
        };
        let result = tokio::select! {
            biased;
            _ = deletion.changed() => return Ok(JobProgress::Discarded),
            output = process(document, permit.clone()) => output,
        };
        match result {
            Ok(output) => self.finish(claim, output).await,
            Err(error) => {
                self.finish(claim, IndexResult::Failed).await?;
                Err(error)
            }
        }
    }

    async fn claim(
        &self,
        stage: Stage,
        parser_version: Option<String>,
    ) -> Result<Option<Document>> {
        let bot = self.bot;
        let target = self.job_document;
        self.store.with_library_write(bot, move |_, db, _, commit| {
            let tx = db.transaction()?;
            let row_id: Option<i64> = tx.query_row(
                &format!("UPDATE documents SET {} = 'running', updated_at = ?3
                    WHERE id = (SELECT id FROM documents WHERE bot_id = ?1 AND parser_version IS NOT NULL AND (?2 IS NULL OR parser_version = ?2)
                        AND removed_from_library = 0 AND source_status = 'available' AND authorization_revoked = 0
                        AND (?4 IS NULL OR document_id = ?4)
                        AND {} ORDER BY created_at, id LIMIT 1) RETURNING id", stage.column(), stage.eligible()),
                params![bot.as_bytes(), parser_version, Utc::now().timestamp_millis(), target.as_ref().map(Uuid::as_bytes)],
                |row| row.get(0),
            ).optional()?;
            let Some(row_id) = row_id else { return Ok(None) };
            let document = tx.query_row(&format!("{SELECT_DOCUMENT} WHERE d.id = ?1"), [row_id], read_document)?;
            commit(tx)?;
            Ok(Some(document))
        }).await
    }

    async fn finish(&self, claim: Claim, output: IndexResult) -> Result<JobProgress> {
        let bot = self.bot;
        let wake = claim.stage != Stage::Embed
            && matches!(
                output,
                IndexResult::Prepared(_) | IndexResult::PreparedNeedsOcr(_)
            );
        let rechunk = matches!(output, IndexResult::Rechunked(_));
        let events = self.store.library_events.clone();
        let progress = self.store.with_verified_library(bot, Some(claim.id), move |db, _, _, _| {
            let tx = db.transaction()?;
            let column = claim.stage.column();
            let status = match (claim.stage, &output) {
                (_, IndexResult::Ready | IndexResult::Prepared(_))
                | (Stage::Ocr, IndexResult::PreparedNeedsOcr(_)) => "ready",
                (Stage::Embed, IndexResult::MoreEmbeddings(_) | IndexResult::Rechunked(_)) => "pending",
                (Stage::Parse, IndexResult::NeedsOcr | IndexResult::PreparedNeedsOcr(_)) => "needs_ocr",
                (Stage::Parse, IndexResult::UnsupportedPending) => "unsupported_pending",
                (Stage::Ocr, IndexResult::OcrUnavailable) => "unavailable",
                _ => "failed",
            };
            let promote = if claim.stage == Stage::Ocr && matches!(output, IndexResult::PreparedNeedsOcr(_)) {
                // The local pass is complete, but some pages still need transcription.
                ", embed_status = 'pending'"
            } else if claim.stage == Stage::Ocr && status == "ready" {
                ", parse_status = 'ready', embed_status = 'pending'"
            } else if rechunk {
                ", document_revision = document_revision + 1, ocr_status = CASE WHEN ocr_status = 'running' THEN 'pending' ELSE ocr_status END"
            } else { "" };
            let changed = tx.execute(
                &format!("UPDATE documents SET {column} = ?5, updated_at = ?6 {promote}
                    WHERE bot_id = ?1 AND document_id = ?2 AND document_revision = ?3 AND parser_version = ?4
                      AND removed_from_library = 0 AND source_status = 'available' AND authorization_revoked = 0
                      AND {column} = 'running'
                      AND (?7 IS NULL OR (parse_status = ?7 AND (ocr_status = 'ready') = ?8))"),
                params![bot.as_bytes(), claim.id.as_bytes(), claim.revision, claim.parser_version,
                    status, Utc::now().timestamp_millis(), claim.embedded_parse_status, claim.ocr_ready],
            )?;
            if changed == 0 { return Ok(JobProgress::Discarded) }
            if let IndexResult::Prepared(PreparedIndex(publish)) | IndexResult::MoreEmbeddings(PreparedIndex(publish)) | IndexResult::PreparedNeedsOcr(PreparedIndex(publish)) | IndexResult::Rechunked(PreparedIndex(publish)) = output {
                publish(&tx, claim.id)?;
            }
            super::commit(tx, bot, &events).map(JobProgress::Published)
        }).await?;
        if rechunk && matches!(progress, JobProgress::Published(_)) {
            self.dispatch_private([claim.id]);
        }
        if wake && matches!(progress, JobProgress::Published(_)) {
            self.store.library_changes.notify_one();
        }
        Ok(progress)
    }
}
