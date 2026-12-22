//! Bot-scoped document metadata and indexing in knowledge.db.

use anyhow::{Result, ensure};
use chrono::Utc;
use metheus_protocol::{
    SearchMode,
    library::{LibraryChanged, LibraryFilter},
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use uuid::Uuid;

use super::Store;
use crate::lexical;

pub mod assets;
mod chunks;
mod embeddings;
pub(super) mod evidence;
pub use embeddings::EmbeddingProvider;
pub use evidence::LibraryEvidence;
pub(super) use evidence::ReplyReference;
mod jobs;
pub(super) mod links;
pub(super) mod ocr;
mod pdf;
mod provenance;
pub use provenance::{ObservedDocument, SourceSelection};
pub(super) use provenance::{current_source, purge_source_links, visible_revision};
mod read;
mod search;
pub mod transcription;
pub use chunks::{ChunkHit, TEXT_PARSER_VERSION, prepare_markdown};
pub use jobs::{IndexResult, JobProgress, PreparedIndex, Stage};
pub use pdf::PdfPage;
pub(super) use provenance::source_title;
pub use read::{ReadPage, ReadTarget};
pub use search::{LibraryHit, SearchHits};

pub(super) const WORKER_LIMIT: usize = 2;

#[cfg(test)]
pub(super) mod tests;

/// The owning Bot is absent or has entered Permanent Deletion.
#[derive(Debug)]
pub struct LibraryBotUnavailable;

impl std::fmt::Display for LibraryBotUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("library_bot_unavailable")
    }
}

impl std::error::Error for LibraryBotUnavailable {}

/// A Library handle retains the originating Bot, never a connection or permission
/// to use one. Each operation goes through Store admission again.
#[derive(Clone)]
pub struct BotLibrary {
    store: Store,
    bot: Uuid,
    /// A targeted worker must never claim work meant for another source reader.
    job_document: Option<Uuid>,
}

impl Store {
    pub fn knowledge_index(&self, bot: Uuid) -> BotLibrary {
        BotLibrary {
            store: self.clone(),
            bot,
            job_document: None,
        }
    }
}

/// Mutations return the committed Library revision. `None` means that no
/// live document in this Library matched, so no mutation was published.
pub trait KnowledgeIndex: Send + Sync {
    fn add(&self, document: NewDocument) -> impl Future<Output = Result<i64>> + Send;
    /// An empty query browses the newest items. Text queries rank metadata and bodies.
    fn search(&self, query: &str, limit: u32) -> impl Future<Output = Result<Documents>> + Send;
    fn document(&self, id: Uuid) -> impl Future<Output = Result<Option<(i64, Document)>>> + Send;
    fn update_metadata(
        &self,
        id: Uuid,
        title: String,
        caption: Option<String>,
        source_uri: Option<String>,
    ) -> impl Future<Output = Result<Option<i64>>> + Send;
    fn reindex(
        &self,
        id: Uuid,
        parser_version: String,
        content_hash: Option<Vec<u8>>,
    ) -> impl Future<Output = Result<Option<i64>>> + Send;
    fn remove(&self, id: Uuid) -> impl Future<Output = Result<Option<i64>>> + Send;
}

macro_rules! text_enum {
    ($name:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $value),+ }
            }
        }

        impl rusqlite::types::FromSql for $name {
            fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                match value.as_str()? {
                    $($value => Ok(Self::$variant),)+
                    _ => Err(rusqlite::types::FromSqlError::InvalidType),
                }
            }
        }
    };
}

pub mod markdown;

text_enum!(ParseStatus {
    Pending => "pending", Running => "running", NeedsOcr => "needs_ocr", UnsupportedPending => "unsupported_pending",
    Failed => "failed", Ready => "ready",
});
text_enum!(AssetOrigin {
    ChatUpload => "chat_upload", LibraryUpload => "library_upload", BotReply => "bot_reply",
    WorkspaceSnapshot => "workspace_snapshot", WebSnapshot => "web_snapshot",
});

pub enum DocumentSource {
    Asset {
        id: Uuid,
        origin: AssetOrigin,
    },
    WorkspaceLink {
        root_id: String,
        relative_path: String,
        authorized_at: i64,
    },
}

pub struct NewDocument {
    pub id: Uuid,
    pub title: String,
    pub kind: String,
    pub caption: Option<String>,
    pub source_uri: Option<String>,
    pub source: DocumentSource,
    pub parse_status: ParseStatus,
    pub parser_version: String,
}

#[derive(Debug)]
pub struct Document {
    pub id: Uuid,
    pub title: String,
    pub kind: String,
    pub caption: Option<String>,
    pub source_uri: Option<String>,
    pub filename: Option<String>,
    pub origin: String,
    pub storage_mode: String,
    pub asset_id: Option<Uuid>,
    pub media_type: Option<String>,
    pub byte_size: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub document_revision: i64,
    pub parser_version: Option<String>,
    pub chunker_version: Option<String>,
    pub content_hash: Option<Vec<u8>>,
    pub source_status: String,
    pub parse_status: ParseStatus,
    pub ocr_status: String,
    pub embed_status: String,
}

pub struct Documents {
    pub library_revision: i64,
    pub documents: Vec<Document>,
    pub mode: Option<SearchMode>,
    /// Bind cursors to the ranking even when switching to a fully cached model.
    pub model_id: Option<String>,
    pub note: Option<&'static str>,
}

/// Insert and index a document inside the caller's asset or projection transaction.
fn insert_document(tx: &Transaction<'_>, index: &BotLibrary, document: NewDocument) -> Result<()> {
    insert_document_at(tx, index, document, Utc::now().timestamp_millis())
}

fn insert_document_at(
    tx: &Transaction<'_>,
    index: &BotLibrary,
    document: NewDocument,
    created_at: i64,
) -> Result<()> {
    let bot = index.bot;
    ensure!(
        !document.parser_version.is_empty(),
        "missing parser version"
    );
    ensure!(
        !matches!(
            document.parse_status,
            ParseStatus::Running | ParseStatus::Ready
        ),
        "invalid initial parse status"
    );
    // VLM publication can replace the display title repeatedly. A user rename
    // withdraws the old title from discovery, including after later publications.
    let upload_title = matches!(
        document.source,
        DocumentSource::Asset {
            origin: AssetOrigin::ChatUpload | AssetOrigin::LibraryUpload,
            ..
        }
    )
    .then(|| source_title(&document.title));
    let (origin, mode, asset, root, path, authorized) = match document.source {
        DocumentSource::Asset { id, origin } => {
            (origin.as_str(), "private_asset", Some(id), None, None, None)
        }
        DocumentSource::WorkspaceLink {
            root_id,
            relative_path,
            authorized_at,
        } => (
            "workspace_link",
            "workspace_link",
            None,
            Some(root_id),
            Some(relative_path),
            Some(authorized_at),
        ),
    };
    let row_id = tx.query_row(
                "INSERT INTO documents(document_id, bot_id, title, kind, caption, source_uri, origin, storage_mode,
                   asset_id, workspace_root_id, workspace_relative_path, authorized_at, parse_status, parser_version,
                   created_at, updated_at, upload_title, content_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, ?16,
                   (SELECT content_hash FROM library_assets WHERE bot_id = ?2 AND asset_id = ?9)) RETURNING id",
                params![document.id.as_bytes(), bot.as_bytes(), document.title, document.kind, document.caption,
                    document.source_uri, origin, mode, asset.as_ref().map(Uuid::as_bytes), root, path, authorized,
                    document.parse_status.as_str(), document.parser_version, created_at, upload_title],
                |row| row.get(0),
            )?;
    index_metadata(tx, row_id, index, None)
}

impl KnowledgeIndex for BotLibrary {
    async fn add(&self, document: NewDocument) -> Result<i64> {
        let index = self.clone();
        let bot = self.bot;
        self.store
            .with_library_write(bot, move |_, db, _, commit| {
                let tx = db.transaction()?;
                insert_document(&tx, &index, document)?;
                commit(tx)
            })
            .await
    }

    async fn update_metadata(
        &self,
        id: Uuid,
        title: String,
        caption: Option<String>,
        source_uri: Option<String>,
    ) -> Result<Option<i64>> {
        let bot = self.bot;
        let index = self.clone();
        self.store
            .with_library_write(bot, move |main, db, _, commit| {
                let tx = db.transaction()?;
                let row_id = tx
                    .query_row(
                        "UPDATE documents SET title = ?3, caption = ?4,
                   upload_title = CASE WHEN title = ?3 THEN upload_title END,
                   source_uri = CASE WHEN origin = 'web_snapshot' THEN source_uri ELSE ?5 END,
                   updated_at = ?6
                 WHERE bot_id = ?1 AND document_id = ?2 AND removed_from_library = 0 RETURNING id",
                        params![
                            bot.as_bytes(),
                            id.as_bytes(),
                            title,
                            caption,
                            source_uri,
                            Utc::now().timestamp_millis()
                        ],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(row_id) = row_id else {
                    return Ok(None);
                };
                index_metadata(&tx, row_id, &index, Some(main))?;
                commit(tx).map(Some)
            })
            .await
    }

    async fn reindex(
        &self,
        id: Uuid,
        parser_version: String,
        content_hash: Option<Vec<u8>>,
    ) -> Result<Option<i64>> {
        ensure!(!parser_version.is_empty(), "missing parser version");
        let bot = self.bot;
        let events = self.store.library_events.clone();
        self.store
            .with_verified_library(bot, Some(id), move |db, _, _, linked| {
                // A Workspace Link derives its hash only from the verified file.
                // The check has already invalidated a changed source, including
                // concurrent reports of the same edit. A manual retry has no hash.
                if linked.is_some() && content_hash.is_some() {
                    return revision(db, bot).map(Some);
                }
                let tx = db.transaction()?;
                if !reindex_document(
                    &tx,
                    bot,
                    id,
                    &parser_version,
                    content_hash.as_deref(),
                    ParseStatus::Pending,
                    None,
                )? {
                    return Ok(None);
                }
                commit(tx, bot, &events).map(Some)
            })
            .await
    }

    async fn remove(&self, id: Uuid) -> Result<Option<i64>> {
        let bot = self.bot;
        let index = self.clone();
        self.store
            .with_library_write(bot, move |main, db, directory, commit| {
                let tx = db.transaction()?;
                let removed = tx
                    .query_row(
                        "UPDATE documents SET removed_from_library = 1, upload_title = NULL, updated_at = ?3
                     WHERE bot_id = ?1 AND document_id = ?2 AND removed_from_library = 0
                     RETURNING id, asset_id",
                        params![bot.as_bytes(), id.as_bytes(), Utc::now().timestamp_millis()],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, Option<_>>(1)?.map(Uuid::from_bytes),
                            ))
                        },
                    )
                    .optional()?;
                let Some((row_id, asset)) = removed else {
                    return Ok(None);
                };
                clear_chunks(&tx, id)?;
                tx.execute("DELETE FROM documents_fts WHERE rowid = ?1", [row_id])?;
                let revision = commit(tx)?;
                if let Some(asset) = asset {
                    index.retire_original(main, db, directory, asset);
                }
                Ok(Some(revision))
            })
            .await
    }

    async fn document(&self, id: Uuid) -> Result<Option<(i64, Document)>> {
        let bot = self.bot;
        self.store.with_verified_library(bot, Some(id), move |db, _, _, _| {
            let doc = db.query_row(
                &format!("{SELECT_DOCUMENT} WHERE d.bot_id = ?1 AND d.document_id = ?2 AND d.removed_from_library = 0"),
                params![bot.as_bytes(), id.as_bytes()], read_document,
            ).optional()?;
            doc.map(|doc| Ok((revision(db, bot)?, doc))).transpose()
        }).await
    }

    async fn search(&self, query: &str, limit: u32) -> Result<Documents> {
        self.search_page(query, LibraryFilter::All, limit, 0).await
    }
}

impl BotLibrary {
    /// Filter before taking a page, retaining the search order and revision of this read.
    ///
    /// # Errors
    /// Returns an error on failed Bot admission or database access.
    pub async fn search_page(
        &self,
        query: &str,
        filter: LibraryFilter,
        limit: u32,
        offset: u32,
    ) -> Result<Documents> {
        let bot = self.bot;
        let media = media_filter(filter);
        if !query.trim().is_empty() {
            let page = self
                .ranked(query, media, search::Results::Documents, limit, offset)
                .await?;
            return Ok(Documents {
                library_revision: page.library_revision,
                documents: page.hits.into_iter().map(|hit| hit.document).collect(),
                mode: Some(page.mode),
                model_id: page.model_id,
                note: page.note,
            });
        }
        self.store
            .with_verified_library(bot, None, move |db, _, _, _| {
                let library_revision = revision(db, bot)?;
                let documents = db
                    .prepare_cached(&format!(
                        "{SELECT_DOCUMENT} {VISIBLE_DOCUMENTS}
                         ORDER BY d.created_at DESC, d.id DESC LIMIT ?3 OFFSET ?4"
                    ))?
                    .query_map(params![bot.as_bytes(), media, limit, offset], read_document)?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(Documents {
                    library_revision,
                    documents,
                    mode: None,
                    model_id: None,
                    note: None,
                })
            })
            .await
    }
}

const SELECT_DOCUMENT: &str = "SELECT d.document_id, d.title, d.kind, d.caption, d.source_uri,
    coalesce(a.filename, d.workspace_relative_path), d.origin, d.storage_mode, d.asset_id,
    d.created_at, d.updated_at, d.document_revision, d.parser_version,
    CASE WHEN d.authorization_revoked = 0 THEN d.source_status ELSE 'disconnected' END,
    d.parse_status, d.ocr_status, d.embed_status, d.chunker_version, d.content_hash,
    a.media_type, a.byte_size
    FROM documents d LEFT JOIN library_assets a ON a.bot_id = d.bot_id AND a.asset_id = d.asset_id";

fn media_filter(filter: LibraryFilter) -> Option<bool> {
    match filter {
        LibraryFilter::All => None,
        LibraryFilter::Media => Some(true),
        LibraryFilter::Files => Some(false),
    }
}

// Private assets have a verified media type. Workspace Links only carry the document kind.
const VISIBLE_DOCUMENTS: &str = "WHERE d.bot_id = ?1 AND d.removed_from_library = 0
    AND (?2 IS NULL OR coalesce(a.media_type LIKE 'image/%', d.kind = 'image') = ?2)";

fn read_document(row: &Row<'_>) -> rusqlite::Result<Document> {
    let mut doc = Document {
        id: Uuid::from_bytes(row.get(0)?),
        title: row.get(1)?,
        kind: row.get(2)?,
        caption: row.get(3)?,
        source_uri: row.get(4)?,
        filename: row
            .get::<_, Option<String>>(5)?
            .and_then(|path| path.rsplit(['/', '\\']).next().map(str::to_owned)),
        origin: row.get(6)?,
        storage_mode: row.get(7)?,
        asset_id: row.get::<_, Option<_>>(8)?.map(Uuid::from_bytes),
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        document_revision: row.get(11)?,
        parser_version: row.get(12)?,
        source_status: row.get(13)?,
        parse_status: row.get(14)?,
        ocr_status: row.get(15)?,
        embed_status: row.get(16)?,
        chunker_version: row.get(17)?,
        content_hash: row.get(18)?,
        media_type: row.get(19)?,
        byte_size: row.get(20)?,
    };
    if doc.storage_mode == "workspace_link"
        && let Some(name) = &doc.filename
        && let Ok(format) = assets::Format::for_file(name, None)
    {
        doc.media_type = Some(format.media_type.into());
    }
    Ok(doc)
}

fn index_metadata(
    tx: &Transaction<'_>,
    row_id: i64,
    index: &BotLibrary,
    main: Option<&Connection>,
) -> Result<()> {
    let doc = tx.query_row(
        &format!("{SELECT_DOCUMENT} WHERE d.id = ?1"),
        [row_id],
        read_document,
    )?;
    // Index the RFC 3339 time shown in previews and evidence alongside the compact filename.
    let captured_at = doc.web_capture().map(|capture| capture.timestamp());
    let fields = [
        Some(doc.title),
        doc.filename,
        doc.caption,
        doc.source_uri,
        captured_at,
    ];
    let local = index.store.library_local_time();
    let mut text = fields.into_iter().flatten().collect::<Vec<_>>().join(" ");
    text.push(' ');
    text.push_str(&local(doc.created_at)?[..10]);
    // Only an existing document has message links. Rebuild from the owner's
    // committed messages so title changes and replay preserve earlier sends.
    if let Some(main) = main {
        let mut messages = tx.prepare_cached(
            "SELECT message_id, attached_at FROM document_messages WHERE document_id = ?1",
        )?;
        let mut caption = main.prepare_cached(
            "SELECT text FROM messages WHERE bot_id = ?1 AND id = ?2 AND role = ?3",
        )?;
        let mut rows = messages.query([doc.id.as_bytes()])?;
        while let Some(row) = rows.next()? {
            text.push(' ');
            text.push_str(&local(row.get(1)?)?[..10]);
            if let Some(value) = caption
                .query_row(
                    params![
                        index.bot.as_bytes(),
                        row.get::<_, i64>(0)?,
                        super::Role::User as i64
                    ],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            {
                text.push(' ');
                text.push_str(&value);
            }
        }
    }
    let tokens = lexical::tokenize_for_fts(&text);
    tx.execute(
        "INSERT OR REPLACE INTO documents_fts(rowid, tokens) VALUES (?1, ?2)",
        params![row_id, tokens],
    )?;
    Ok(())
}

fn reindex_document(
    tx: &Transaction<'_>,
    bot: Uuid,
    id: Uuid,
    parser: &str,
    hash: Option<&[u8]>,
    status: ParseStatus,
    revision: Option<i64>,
) -> Result<bool> {
    let changed = tx.execute(
        "UPDATE documents SET document_revision = document_revision + 1, parser_version = ?3,
           content_hash = coalesce(?4, content_hash), chunker_version = NULL, updated_at = ?5,
           parse_status = ?6, ocr_status = 'not_requested', embed_status = 'pending'
         WHERE bot_id = ?1 AND document_id = ?2 AND removed_from_library = 0
           AND source_status = 'available' AND authorization_revoked = 0 AND (?7 IS NULL OR document_revision = ?7)",
        params![bot.as_bytes(), id.as_bytes(), parser, hash, Utc::now().timestamp_millis(), status.as_str(), revision],
    )?;
    if changed > 0 {
        clear_chunks(tx, id)?;
    }
    Ok(changed > 0)
}

fn clear_chunks(tx: &Transaction<'_>, id: Uuid) -> Result<()> {
    tx.execute(
        "UPDATE vlm_usage SET published_attempt = NULL WHERE document_id = ?1",
        [id.as_bytes()],
    )?;
    tx.execute(
        "DELETE FROM pdf_pages WHERE document_id = ?1",
        [id.as_bytes()],
    )?;
    // The schema cascades embeddings and removes each chunk's FTS row.
    tx.execute(
        "DELETE FROM document_chunks WHERE document_id = ?1",
        [id.as_bytes()],
    )?;
    Ok(())
}

pub(super) fn revision(db: &Connection, bot: Uuid) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT library_revision FROM library_revisions WHERE bot_id = ?1",
            [bot.as_bytes()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

impl Store {
    // Publish inside the Store lease so concurrent writers cannot reorder events
    // and dropping a caller after commit cannot suppress the invalidation.
    async fn with_library_write<T: Send + 'static>(
        &self,
        bot: Uuid,
        operation: impl FnOnce(
            &Connection,
            &mut Connection,
            &dyn Fn() -> std::io::Result<cap_std::fs::Dir>,
            &dyn Fn(Transaction<'_>) -> Result<i64>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        let events = self.library_events.clone();
        self.with_library_state(bot, move |main, db, assets, _| {
            operation(main, db, assets, &|tx| commit(tx, bot, &events))
        })
        .await
    }
}

/// Both Library writers and message projection publish under the Store lease.
fn commit(
    tx: Transaction<'_>,
    bot: Uuid,
    events: &tokio::sync::broadcast::Sender<LibraryChanged>,
) -> Result<i64> {
    let revision = tx.query_row(
        "INSERT INTO library_revisions(bot_id, library_revision) VALUES (?1, 1)
         ON CONFLICT(bot_id) DO UPDATE SET library_revision = library_revision + 1 RETURNING library_revision",
        [bot.as_bytes()], |row| row.get(0),
    )?;
    tx.commit()?;
    let _ = events.send(LibraryChanged {
        bot_id: bot,
        library_revision: revision,
    });
    Ok(revision)
}
