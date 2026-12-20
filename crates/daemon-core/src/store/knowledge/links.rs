//! A Workspace Link authorizes one relative name beneath one configured directory.
//! Reopen by descriptor on every use. Never persist an absolute path or copy the original.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cap_fs_ext::MetadataExt;
use cap_std::fs::Dir;
use chrono::Utc;
use metheus_private_fs::{ensure_dir_identity, open_absolute_dir};
use metheus_protocol::library::LibraryChanged;
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tokio::sync::{Notify, broadcast, watch};
use uuid::Uuid;

use super::assets::{Format, UploadError};
use super::{
    BotLibrary, DocumentSource, NewDocument, Store, clear_chunks, commit, insert_document,
};
use crate::approvals::Authorization;
use crate::workspace_path;

#[derive(Clone)]
pub(in crate::store) struct Workspace {
    root: Option<PathBuf>,
    events: broadcast::Sender<LibraryChanged>,
    wake: Arc<Notify>,
}

fn metadata_identity(metadata: &cap_std::fs::Metadata) -> String {
    // Creation time also distinguishes reused inode numbers where supported.
    let created = metadata
        .created()
        .ok()
        .and_then(|time| time.into_std().duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |age| age.as_nanos());
    format!("{}:{}:{created}", metadata.dev(), metadata.ino())
}

fn identity(path: &Path, root: &Dir, relative: &str) -> Result<String> {
    let root_metadata = root.dir_metadata()?;
    let file = workspace_path::open_regular(root.try_clone()?, relative)?.0;
    let file_metadata = file.metadata()?;
    let root_path = digest(&SHA256, path.as_os_str().as_encoded_bytes());
    let relative_path = digest(&SHA256, relative.as_bytes());
    Ok(format!(
        "{}:{}:{}:{}",
        URL_SAFE_NO_PAD.encode(root_path),
        URL_SAFE_NO_PAD.encode(relative_path),
        metadata_identity(&root_metadata),
        metadata_identity(&file_metadata)
    ))
}

struct Original {
    format: Format,
    bytes: Vec<u8>,
    hash: ring::digest::Digest,
}

impl Workspace {
    pub(in crate::store) fn new(
        root: Option<PathBuf>,
        events: broadcast::Sender<LibraryChanged>,
    ) -> Self {
        Self {
            root,
            events,
            wake: Arc::new(Notify::new()),
        }
    }

    fn path(&self) -> Result<&Path> {
        self.root.as_deref().context("Workspace access disabled")
    }

    fn read(&self, root_id: &str, relative: &str) -> Result<Original> {
        workspace_path::validate(relative).map_err(anyhow::Error::msg)?;
        let path = self.path()?;
        let root = open_absolute_dir(path)?;
        ensure!(
            identity(path, &root, relative)? == root_id,
            "Workspace or linked file changed"
        );
        let (file, name) = workspace_path::open_regular(root.try_clone()?, relative)?;
        let before = file.metadata()?;
        let format = Format::for_file(name, None)?;
        let mut bytes = Vec::new();
        file.take(format.limit() as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= format.limit(), UploadError::TooLarge);
        let (current, _) = workspace_path::open_regular(root.try_clone()?, relative)?;
        let after = current.metadata()?;
        ensure_dir_identity(&root, path)?;
        ensure!(
            (before.dev(), before.ino()) == (after.dev(), after.ino()),
            "Workspace file moved during read"
        );
        ensure!(
            identity(path, &root, relative)? == root_id,
            "Workspace or linked file changed during read"
        );
        let hash = digest(&SHA256, &bytes);
        Ok(Original {
            format,
            bytes,
            hash,
        })
    }

    pub(in crate::store) fn check(
        &self,
        db: &mut Connection,
        bot: Uuid,
        target: Option<Uuid>,
    ) -> Result<Option<Vec<u8>>> {
        let links = db.prepare_cached("SELECT document_id, workspace_root_id, workspace_relative_path, content_hash, document_revision
            FROM documents WHERE bot_id = ?1 AND storage_mode = 'workspace_link' AND removed_from_library = 0
                AND source_status = 'available' AND authorization_revoked = 0 AND (?2 IS NULL OR document_id = ?2)")?
            .query_map(params![bot.as_bytes(), target.as_ref().map(Uuid::as_bytes)], |row| Ok((
                Uuid::from_bytes(row.get(0)?), row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                row.get::<_, Option<Vec<u8>>>(3)?, row.get::<_, i64>(4)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut bytes = None;
        for (id, root, path, hash, revision) in links {
            let Ok(original) = self.read(&root, &path) else {
                let tx = db.transaction()?;
                disconnect(&tx, bot, id, false)?;
                commit(tx, bot, &self.events)?;
                continue;
            };
            if hash.as_deref() != Some(original.hash.as_ref()) {
                let tx = db.transaction()?;
                ensure!(
                    super::reindex_document(
                        &tx,
                        bot,
                        id,
                        original.format.parser,
                        Some(original.hash.as_ref()),
                        original.format.status,
                        Some(revision)
                    )?,
                    "Workspace Link changed during check"
                );
                commit(tx, bot, &self.events)?;
                self.wake.notify_one();
            }
            if target.is_some() {
                bytes = Some(original.bytes);
            }
        }
        Ok(bytes)
    }
}

fn disconnect(tx: &Transaction<'_>, bot: Uuid, id: Uuid, revoke: bool) -> Result<bool> {
    let changed = tx.execute("UPDATE documents SET source_status = 'disconnected', authorization_revoked = ?3,
        document_revision = document_revision + 1, content_hash = NULL, chunker_version = NULL, updated_at = ?4,
        parse_status = 'pending', ocr_status = 'not_requested', embed_status = 'pending'
        WHERE bot_id = ?1 AND document_id = ?2 AND storage_mode = 'workspace_link' AND removed_from_library = 0
        AND source_status = 'available' AND authorization_revoked = 0",
        params![bot.as_bytes(), id.as_bytes(), revoke, Utc::now().timestamp_millis()])?;
    if changed > 0 {
        clear_chunks(tx, id)?;
    }
    Ok(changed > 0)
}

impl Store {
    /// Bind the configured host Workspace before admitting Library requests.
    pub async fn bind_library_workspace(&self, root: Option<PathBuf>) -> Result<()> {
        let workspace = Workspace::new(root, self.library_events.clone());
        self.run(move |db| {
            db.library.workspace = Some(workspace);
            Ok(())
        })
        .await
    }

    pub(super) async fn recover_workspace_links(&self) -> Result<()> {
        let Some(wake) = self
            .run(|db| {
                Ok(db
                    .library
                    .workspace
                    .as_ref()
                    .map(|workspace| workspace.wake.clone()))
            })
            .await?
        else {
            return Ok(());
        };
        self.scan_workspace_links().await?;
        let store = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = store.shutdown().wait_for_request() => return,
                    _ = wake.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {},
                }
                if let Err(error) = store.scan_workspace_links().await {
                    crate::logging::failure(
                        "library_link_check_failed",
                        "Could not check Workspace Links",
                        &error,
                    );
                }
            }
        });
        Ok(())
    }

    async fn scan_workspace_links(&self) -> Result<()> {
        for bot in self.library_bots().await? {
            let pending = self.with_verified_library(bot, None, move |db, _, _, _| {
                Ok(db.prepare_cached("SELECT document_id FROM documents WHERE bot_id = ?1
                    AND storage_mode = 'workspace_link' AND removed_from_library = 0 AND source_status = 'available'
                    AND authorization_revoked = 0 AND (parse_status = 'pending' OR
                    (parse_status = 'needs_ocr' AND ocr_status IN ('not_requested','pending')))")?
                    .query_map([bot.as_bytes()], |row| row.get(0).map(Uuid::from_bytes))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            }).await;
            match pending {
                Ok(ids) if !ids.is_empty() => self.knowledge_index(bot).dispatch_private(ids),
                Err(error) if !error.is::<super::LibraryBotUnavailable>() => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    // The source check, invalidation and use of the index share the Store lease
    // with revocation, removal and Permanent Deletion. No model runs here.
    pub(super) async fn with_verified_library<T: Send + 'static>(
        &self,
        bot: Uuid,
        target: Option<Uuid>,
        operation: impl FnOnce(
            &mut Connection,
            &dyn Fn() -> std::io::Result<Dir>,
            watch::Receiver<()>,
            Option<Vec<u8>>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        self.run(move |db| {
            let workspace = db.library.workspace.clone();
            db.library
                .access(&db.connection, bot, |knowledge, assets, deletion| {
                    let bytes = match workspace {
                        Some(workspace) => workspace.check(knowledge, bot, target)?,
                        None => None,
                    };
                    operation(knowledge, assets, deletion, bytes)
                })
        })
        .await
    }
}

impl BotLibrary {
    /// Revoke without opening the source, even if its directory is no longer readable.
    pub async fn revoke_workspace_link(&self, id: Uuid) -> Result<Option<i64>> {
        let bot = self.bot;
        self.store
            .with_library_write(bot, move |_, db, _, commit| {
                let tx = db.transaction()?;
                if !disconnect(&tx, bot, id, true)? {
                    return Ok(None);
                }
                commit(tx).map(Some)
            })
            .await
    }

    /// Establish or explicitly renew ongoing access after manual review of this path.
    pub async fn link_workspace(
        &self,
        root: Dir,
        path: String,
        authorization: Authorization,
    ) -> Result<(Uuid, String)> {
        let Authorization::WorkspaceLink(revision) = authorization else {
            anyhow::bail!("Workspace Links require manual approval");
        };
        workspace_path::validate(&path).map_err(anyhow::Error::msg)?;
        let index = self.clone();
        let bot = self.bot;
        let events = self.store.library_events.clone();
        self.store.run(move |db| {
            let workspace = db.library.workspace.clone().context("Workspace unavailable")?;
            db.library.access(&db.connection, bot, |knowledge, _, _| {
                ensure!(crate::store::approvals::revision(&db.connection)? == revision, "Approval expired");
                ensure_dir_identity(&root, workspace.path()?)?;
                let root_id = identity(workspace.path()?, &root, &path)?;
                let original = workspace.read(&root_id, &path)?;
                let format = original.format;
                format.verify(&original.bytes)?;
                let title = path.rsplit('/').next().context("missing filename")?.to_owned();
                let now = Utc::now().timestamp_millis();
                let tx = knowledge.transaction()?;
                let existing = tx.query_row(
                    "SELECT document_id FROM documents WHERE bot_id = ?1 AND storage_mode = 'workspace_link'
                       AND workspace_relative_path = ?2 AND removed_from_library = 0",
                    params![bot.as_bytes(), path], |row| row.get(0).map(Uuid::from_bytes),
                ).optional()?;
                let id = existing.unwrap_or_else(Uuid::new_v4);
                if existing.is_none() {
                    insert_document(&tx, &index, NewDocument {
                        id, title: title.clone(), kind: if format.media_type.starts_with("image/") { "image" } else { "file" }.into(),
                        caption: None, source_uri: None,
                        source: DocumentSource::WorkspaceLink { root_id: root_id.clone(), relative_path: path, authorized_at: now },
                        parse_status: format.status, parser_version: format.parser.into(),
                    })?;
                } else {
                    clear_chunks(&tx, id)?;
                }
                tx.execute("UPDATE documents SET workspace_root_id = ?2, authorized_at = ?3, updated_at = ?3,
                    authorization_revoked = 0, source_status = 'available', document_revision = document_revision + ?4,
                    content_hash = ?5, parser_version = ?6, parse_status = ?7, chunker_version = NULL,
                    ocr_status = 'not_requested', embed_status = 'pending' WHERE document_id = ?1",
                    params![id.as_bytes(), root_id, now, existing.is_some(), original.hash.as_ref(), format.parser, format.status.as_str()])?;
                commit(tx, bot, &events)?;
                workspace.wake.notify_one();
                Ok((id, title))
            })
        }).await
    }
}
