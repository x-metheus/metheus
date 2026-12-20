use super::*;
use crate::store::knowledge::{
    self, ParseStatus, PreparedIndex,
    chunks::prepare_append,
    markdown::{ExtractionMethod, Locator, MarkdownSection, StructuredEvidence},
    read::readable_document,
};
use chrono::Utc;
use metheus_protocol::library::TranscriptionSelection;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

impl Document {
    /// Only private originals can be disclosed. A Workspace Link can have
    /// the same media type and content hash as an approved private asset.
    pub fn supports_transcription(&self) -> bool {
        self.source_status == "available"
            && self.storage_mode == "private_asset"
            && self.asset_id.is_some()
            && self
                .media_type
                .as_deref()
                .is_some_and(|mime| mime == "application/pdf" || image_format(mime).is_some())
    }
}

fn private_document(
    db: &Connection,
    bot: Uuid,
    document: Uuid,
    revision: Option<i64>,
) -> Result<Document> {
    readable_document(db, bot, document, revision)?
        .filter(Document::supports_transcription)
        .context("private PDF or image unavailable")
}

fn source(db: &Connection, bot: Uuid, document: Uuid, revision: i64) -> Result<Document> {
    let doc = private_document(db, bot, document, Some(revision))?;
    ensure!(
        doc.parse_status == ParseStatus::Ready
            || (doc.parse_status == ParseStatus::NeedsOcr
                && matches!(doc.ocr_status.as_str(), "ready" | "unavailable" | "failed")),
        "local extraction in progress"
    );
    let hash = doc
        .content_hash
        .as_deref()
        .context("missing content hash")?;
    let asset = doc.asset_id.context("private original required")?;
    let verified: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM library_assets
         WHERE bot_id = ?1 AND asset_id = ?2 AND content_hash = ?3)",
        params![bot.as_bytes(), asset.as_bytes(), hash],
        |row| row.get(0),
    )?;
    ensure!(verified, "original changed");
    Ok(doc)
}

fn page_count(db: &Connection, doc: &Document) -> Result<u32> {
    if doc.media_type.as_deref() == Some("application/pdf") {
        Ok(db.query_row(
            "SELECT count(*) FROM pdf_pages WHERE document_id=?1",
            [doc.id.as_bytes()],
            |row| row.get(0),
        )?)
    } else {
        Ok(1)
    }
}

impl BotLibrary {
    /// Read published coverage and active requests under the same Bot lease.
    pub async fn transcription_status(&self, document: Uuid) -> Result<TranscriptionStatus> {
        let bot = self.bot;
        let requests = self.store.library_vision.clone();
        self.store
            .with_library(bot, move |db, _, _| {
                let doc = private_document(db, bot, document, None)?;
                let completed_pages = db
                    .prepare(
                        "SELECT page FROM vlm_usage WHERE document_id = ?1
                   AND published_attempt IS NOT NULL ORDER BY page",
                    )?
                    .query_map([document.as_bytes()], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(TranscriptionStatus {
                    document_revision: doc.document_revision,
                    total_pages: page_count(db, &doc)?,
                    completed_pages,
                    active_requests: requests
                        .active()
                        .iter()
                        .filter(|(_, a)| a.bot == bot && a.document == document)
                        .map(|(&id, _)| id)
                        .collect(),
                })
            })
            .await
    }

    pub(super) async fn coverage(
        &self,
        mut quote: TranscriptionPlan,
        model: &str,
        selection: TranscriptionSelection,
    ) -> Result<(Document, HashMap<u32, Uuid>, TranscriptionPlan)> {
        let model = model.to_owned();
        let requests = self.store.library_vision.clone();
        self.store
            .with_library(self.bot, move |db, _, _| {
                let id = quote.document_id;
                let doc = source(db, quote.bot_id, id, quote.document_revision)?;
                quote.filename = doc.filename.clone().context("missing filename")?;
                quote.total_pages = page_count(db, &doc)?;
                quote.selected_pages = selection
                    .pages(quote.total_pages)
                    .context("select 1–20 physical pages")?;
                let mut attempts = HashMap::new();
                let mut query = db.prepare(
                    "SELECT page, attempt, markdown IS NOT NULL FROM vlm_pages
                 WHERE bot_id = ?1 AND content_hash = ?2 AND model_id = ?3
                   AND prompt_version = ?4 ORDER BY page",
                )?;
                let mut rows = query.query(params![
                    quote.bot_id.as_bytes(),
                    doc.content_hash,
                    model,
                    PROMPT_VERSION
                ])?;
                while let Some(row) = rows.next()? {
                    let page = row.get(0)?;
                    if row.get(2)? {
                        quote.cached_pages.push(page);
                    } else if quote.selected_pages.contains(&page) {
                        let attempt = Uuid::from_bytes(row.get(1)?);
                        // A concurrent attempt may satisfy the request, but cannot be
                        // retried under an approval obtained while it was in flight.
                        if !requests.active().contains_key(&attempt) {
                            attempts.insert(page, attempt);
                            quote.retry_pages.push(page);
                        }
                    }
                }
                quote.send_pages = quote
                    .selected_pages
                    .iter()
                    .filter(|p| !quote.cached_pages.contains(p))
                    .copied()
                    .collect();
                let mut pages = std::collections::HashSet::new();
                let mut usage =
                    db.prepare("SELECT page, tokens FROM vlm_usage WHERE document_id=?1")?;
                let mut rows = usage.query([id.as_bytes()])?;
                while let Some(row) = rows.next()? {
                    pages.insert(row.get::<_, u32>(0)?);
                    quote.remaining_tokens = quote.remaining_tokens.saturating_sub(row.get(1)?);
                }
                pages.extend(&quote.selected_pages);
                ensure!(
                    pages.len() <= quote.document_page_limit as usize,
                    "document page limit exceeded"
                );
                Ok((doc, attempts, quote))
            })
            .await
    }
}

impl Proposal {
    // Share the Store lease with settings changes, deletion and ordinary index
    // publication. No renderer or provider runs under this lease.
    async fn guarded<T: Send + 'static>(
        &self,
        library: &BotLibrary,
        id: Uuid,
        action: impl FnOnce(&Connection, &Transaction<'_>, &Document, &Requests) -> Result<(T, bool)>
        + Send
        + 'static,
    ) -> Result<T> {
        let snapshot = self.snapshot.clone();
        let revision = self.approval_revision;
        let (bot, document, version) = (library.bot, self.doc.id, self.doc.document_revision);
        let events = library.store.library_events.clone();
        let requests = library.store.library_vision.clone();
        library
            .store
            .run(move |db| {
                ensure!(
                    db.settings
                        .admission_snapshot()
                        .is_some_and(|m| Arc::ptr_eq(m.model(), snapshot.model()))
                        && crate::store::approvals::revision(&db.connection)? == revision,
                    "approval changed"
                );
                let main = &db.connection;
                db.library.access(main, bot, |db, _, _| {
                    let tx = db.transaction()?;
                    let doc = source(&tx, bot, document, version)?;
                    let (result, publish) = action(main, &tx, &doc, &requests)?;
                    // The Store lease orders this final check against cancellation
                    // and deletion. Release the registry before SQLite does I/O.
                    let current = requests
                        .active()
                        .get(&id)
                        .is_some_and(|a| !*a.cancel.borrow());
                    ensure!(current, "request cancelled");
                    if publish {
                        knowledge::commit(tx, bot, &events)?;
                    } else {
                        tx.commit()?;
                    }
                    Ok(result)
                })
            })
            .await
    }

    pub(super) async fn reserve(
        &self,
        library: &BotLibrary,
        page: u32,
        id: Uuid,
        budget: u32,
    ) -> Result<(Uuid, Option<Transcript>)> {
        let bot = library.bot;
        let model = self.model_key.clone();
        let previous = self.attempts.get(&page).copied();
        let allowed = self.plan.send_pages.contains(&page);
        let charge = self.limits.input + self.limits.output;
        self.guarded(library, id, move |_, tx, doc, requests| {
            let cached = tx.query_row(
                "SELECT attempt, title, markdown FROM vlm_pages
                 WHERE bot_id = ?1 AND content_hash = ?2 AND model_id = ?3
                   AND prompt_version = ?4 AND page = ?5",
                params![bot.as_bytes(), doc.content_hash, model, PROMPT_VERSION, page],
                |row| Ok((Uuid::from_bytes(row.get(0)?), row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)),
            ).optional()?;
            if let Some((attempt, Some(title), Some(markdown))) = cached {
                return Ok(((attempt, Some(Transcript { title, markdown })), false));
            }
            ensure!(allowed && budget >= charge && cached.map(|c| c.0) == previous, "new approval required");
            debit(tx, doc.id, page, charge, requests)?;
            tx.execute(
                "INSERT INTO vlm_pages(bot_id, content_hash, model_id, prompt_version, page, attempt)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO UPDATE SET attempt = excluded.attempt",
                params![bot.as_bytes(), doc.content_hash, model, PROMPT_VERSION, page, id.as_bytes()],
            )?;
            Ok(((id, None), false))
        }).await
    }

    pub(super) async fn publish(
        &mut self,
        library: &BotLibrary,
        page: u32,
        id: Uuid,
        attempt: Uuid,
        result: Transcript,
    ) -> Result<()> {
        let bot = library.bot;
        let model = self.model_key.clone();
        let Transcript { title, markdown } = result;
        ensure!(
            !title.trim().is_empty()
                && title.chars().count() <= 256
                && !title.contains(char::is_control)
                && !markdown.trim().is_empty()
                && markdown.len() <= knowledge::pdf::MAX_PAGE_TEXT,
            "invalid transcription"
        );
        let budget = library.chunk_budget();
        let (PreparedIndex(append), markdown) = tokio::task::spawn_blocking(move || {
            let section = MarkdownSection {
                markdown: markdown.clone(),
                section_path: None,
                locator: Locator::Page(page),
                extraction_method: ExtractionMethod::Vlm,
                structured_evidence: StructuredEvidence::Plain,
            };
            anyhow::Ok((prepare_append([section], budget)?, markdown))
        })
        .await??;
        let index = library.clone();
        self.doc.document_revision = self.guarded(library, id, move |main, tx, doc, requests| {
            let document = doc.id.as_bytes();
            let published: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM vlm_usage
                 WHERE document_id = ?1 AND page = ?2 AND published_attempt = ?3)",
                params![document, page, attempt.as_bytes()], |row| row.get(0),
            )?;
            if published {
                return Ok((doc.document_revision, false));
            }
            if attempt == id {
                let changed = tx.execute(
                    "UPDATE vlm_pages SET title = ?7, markdown = ?8
                     WHERE bot_id = ?1 AND content_hash = ?2 AND model_id = ?3
                       AND prompt_version = ?4 AND page = ?5 AND attempt = ?6 AND markdown IS NULL",
                    params![bot.as_bytes(), doc.content_hash, model, PROMPT_VERSION, page, id.as_bytes(), title, markdown],
                )?;
                ensure!(changed == 1, "page claim changed");
            } else {
                debit(tx, doc.id, page, 0, requests)?;
            }
            tx.execute(
                "UPDATE vlm_usage SET published_attempt = ?3 WHERE document_id = ?1 AND page = ?2",
                params![document, page, attempt.as_bytes()],
            )?;
            // Appending evidence keeps existing citations valid. Replacing an
            // earlier model's chunks invalidates their locators and embeddings.
            let replaced = tx.execute(
                "DELETE FROM document_chunks WHERE document_id = ?1 AND page_number = ?2
                   AND extraction_method = 'vlm'", params![document, page],
            )?;
            let revision = doc.document_revision + i64::from(replaced > 0);
            append(tx, doc.id)?;
            tx.execute(
                "UPDATE pdf_pages SET extraction_method = 'vlm' WHERE document_id = ?1 AND page_number = ?2",
                params![document, page],
            )?;
            let row_id = tx.query_row(
                "UPDATE documents SET title = ?2, document_revision = ?3, updated_at = ?4, embed_status = 'pending',
                    parse_status = CASE WHEN EXISTS(SELECT 1 FROM pdf_pages WHERE document_id = ?1
                      AND extraction_method IS NULL) THEN 'needs_ocr' ELSE 'ready' END
                 WHERE document_id = ?1 RETURNING id",
                params![document, title, revision, Utc::now().timestamp_millis()], |row| row.get(0),
            )?;
            knowledge::index_metadata(tx, row_id, &index, Some(main))?;
            Ok((revision, true))
        }).await?;
        library.store.library_changes.notify_one();
        Ok(())
    }
}

fn debit(
    tx: &Transaction<'_>,
    document: Uuid,
    page: u32,
    charge: u32,
    requests: &Requests,
) -> Result<()> {
    tx.execute(
        "INSERT INTO vlm_usage(document_id, page, tokens) VALUES(?1, ?2, ?3)
         ON CONFLICT DO UPDATE SET tokens = tokens + excluded.tokens",
        params![document.as_bytes(), page, charge],
    )?;
    let fits: bool = tx.query_row(
        "SELECT count(*)<=?2 AND sum(tokens)<=?3 FROM vlm_usage WHERE document_id=?1",
        params![
            document.as_bytes(),
            requests.page_limit,
            requests.token_limit
        ],
        |row| row.get(0),
    )?;
    ensure!(fits, "document budget exhausted");
    Ok(())
}
