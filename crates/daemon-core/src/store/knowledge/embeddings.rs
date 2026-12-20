//! The model is immutable for a worker's lifetime. Coverage is checked against
//! the actual model and vector width, never inferred from a document status.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use futures::future::BoxFuture;
use rusqlite::params;

use super::jobs::WorkerPermit;
use super::{BotLibrary, Document, IndexResult, JobProgress, PreparedIndex, Stage, Store};
use crate::embedder::{Availability, DIMENSIONS, Embedder};

const BATCH_SIZE: usize = 4;

/// A model ID identifies weights, preprocessing and dimensions. Implementations
/// return finite, unit-normalized vectors and release inference after each call.
pub trait EmbeddingProvider: Send + Sync {
    fn model_id(&self) -> &str;
    fn dimensions(&self) -> usize;
    fn max_tokens(&self) -> usize;
    fn availability(&self) -> Availability {
        Availability::Ready
    }
    fn embed_passage(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>>;
    fn embed_query(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>>;
}

impl EmbeddingProvider for Embedder {
    fn model_id(&self) -> &str {
        "multilingual-e5-small-xenova-int8-v1:384"
    }
    fn dimensions(&self) -> usize {
        DIMENSIONS
    }
    fn max_tokens(&self) -> usize {
        512
    }
    fn availability(&self) -> Availability {
        self.availability()
    }
    fn embed_passage(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        Box::pin(async move { Ok(self.embed_passage(text).await?.to_vec()) })
    }
    fn embed_query(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        Box::pin(async move { Ok(self.embed_query(text).await?.to_vec()) })
    }
}

// c is a published chunk. A changed dimension is a miss even for an incorrectly
// reused model ID. Never try to truncate or pad a stored vector.
pub(super) const MISSING: &str = "NOT EXISTS (SELECT 1 FROM chunk_embeddings e
    WHERE e.chunk_id = c.chunk_id AND e.model_id = ?2 AND length(e.embedding) = ?3)";

impl Store {
    /// Configure the Store handles used by Library processors and queries.
    #[must_use]
    pub fn with_library_embeddings(mut self, provider: impl EmbeddingProvider + 'static) -> Self {
        self.library_provider = Some(Arc::new(provider));
        self
    }

    /// Start once after model readiness. Sweep recovered work at startup, then
    /// sleep until a parser publishes more chunks. Notify retains racing wakes.
    pub async fn run_library_embeddings(&self) -> Result<()> {
        let provider = self
            .library_provider
            .as_ref()
            .context("missing embedding provider")?;
        ensure!(
            provider.availability() == Availability::Ready
                && provider.dimensions() > 0
                && provider.max_tokens() > 0
                && !provider.model_id().is_empty(),
            "invalid embedding provider"
        );
        let mut startup = true;
        loop {
            let mut libraries = Vec::new();
            for bot in self.list_bots().await? {
                let library = self.knowledge_index(bot.id);
                if startup && library.requeue_embeddings(provider.clone()).await.is_err() {
                    tracing::warn!(
                        code = "library_embedding_requeue_failed",
                        "Could not requeue Library embeddings"
                    );
                }
                libraries.push(library);
            }
            startup = false;
            // One batch per Bot per round, releasing both worker capacity and
            // the Store lease before another claim, even for a very large file.
            while !libraries.is_empty() {
                let mut pending = Vec::new();
                for library in libraries {
                    let result = library
                        .run_job(Stage::Embed, None, |doc, permit| {
                            library.embed_batch(doc, provider.clone(), permit)
                        })
                        .await;
                    match result {
                        Ok(JobProgress::Idle) => (),
                        Ok(_) => pending.push(library),
                        Err(_) => tracing::warn!(
                            code = "library_embedding_failed",
                            "Could not embed Library chunks"
                        ),
                    }
                }
                libraries = pending;
                tokio::task::yield_now().await;
            }
            self.library_changes.notified().await;
        }
    }
}

impl BotLibrary {
    async fn requeue_embeddings(&self, provider: Arc<dyn EmbeddingProvider>) -> Result<()> {
        let bot = self.bot;
        let version = self.chunk_budget().version();
        self.store.with_library_write(bot, move |_, db, _, commit| {
            let tx = db.transaction()?;
            let changed = tx.execute(&format!(
                "UPDATE documents SET embed_status = 'pending'
                 WHERE bot_id = ?1 AND removed_from_library = 0 AND source_status = 'available'
                   AND authorization_revoked = 0 AND parse_status IN ('ready', 'needs_ocr')
                   AND EXISTS (SELECT 1 FROM document_chunks c WHERE c.document_id = documents.document_id
                       AND (chunker_version IS NOT ?4 OR (embed_status IN ('ready', 'failed') AND {MISSING})))"
            ), params![bot.as_bytes(), provider.model_id(), provider.dimensions() * 4, version])?;
            if changed > 0 { commit(tx)?; }
            Ok(())
        }).await
    }

    async fn embed_batch(
        &self,
        doc: Document,
        provider: Arc<dyn EmbeddingProvider>,
        permit: WorkerPermit,
    ) -> Result<IndexResult> {
        let bot = self.bot;
        let budget = self.chunk_budget();
        if doc.chunker_version.as_deref() != Some(&budget.version()) {
            let id = doc.id;
            let rows = self.store.with_verified_library(bot, Some(id), move |db, _, _, _| {
                let mut stmt = db.prepare(&format!("SELECT {} FROM document_chunks c WHERE c.document_id = ?1 ORDER BY c.chunk_index", super::read::CHUNK_COLUMNS))?;
                Ok(stmt.query_map([id.as_bytes()], |row| super::read::read_chunk(row, id, 0.0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            }).await?;
            if !rows.is_empty() {
                return tokio::task::spawn_blocking(move || {
                    let _slot = permit;
                    super::chunks::repartition(rows, budget)
                })
                .await?;
            }
        }
        let model = provider.model_id().to_owned();
        let width = provider.dimensions();
        let mut rows = self.store.with_verified_library(bot, Some(doc.id), move |db, _, _, _| {
            let mut stmt = db.prepare_cached(&format!(
                "SELECT c.chunk_id, c.text FROM document_chunks c JOIN documents d ON d.document_id = c.document_id
                 WHERE d.bot_id = ?1 AND {MISSING} AND d.document_id = ?4 AND d.document_revision = ?5
                   AND d.parser_version = ?6 AND d.removed_from_library = 0 AND d.source_status = 'available'
                   AND d.authorization_revoked = 0 AND d.embed_status = 'running'
                 ORDER BY c.chunk_index LIMIT ?7"
            ))?;
            Ok(stmt.query_map(params![bot.as_bytes(), model, width * 4, doc.id.as_bytes(), doc.document_revision,
                doc.parser_version, BATCH_SIZE + 1], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        }).await?;
        let more = rows.len() > BATCH_SIZE;
        rows.truncate(BATCH_SIZE);
        let mut vectors = Vec::with_capacity(rows.len());
        for (id, text) in rows {
            let vector = match provider.embed_passage(text).await {
                Ok(vector) if vector.len() == width && vector.iter().all(|v| v.is_finite()) => {
                    vector
                }
                _ => {
                    // Publish a terminal failure for this document so the next claim
                    // can still advance other documents in the same Library.
                    tracing::warn!(
                        code = "library_inference_failed",
                        "Could not encode a passage"
                    );
                    return Ok(IndexResult::Failed);
                }
            };
            let bytes: Vec<_> = vector.into_iter().flat_map(f32::to_le_bytes).collect();
            vectors.push((id, bytes));
        }
        let prepared = PreparedIndex(Box::new(move |tx, _| {
            let mut insert = tx.prepare_cached(
                "INSERT INTO chunk_embeddings(chunk_id, model_id, embedding) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chunk_id, model_id) DO UPDATE SET embedding = excluded.embedding",
            )?;
            for (id, bytes) in vectors {
                insert.execute(params![id, provider.model_id(), bytes])?;
            }
            Ok(())
        }));
        Ok(if more {
            IndexResult::MoreEmbeddings(prepared)
        } else {
            IndexResult::Prepared(prepared)
        })
    }
}
