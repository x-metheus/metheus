//! One approved Workspace read. Only the private copy can reach settlement.

use std::io;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cap_std::fs::Dir;
use futures::stream;
use metheus_protocol::library::UploadTarget;
use ring::digest::{Context as Digest, SHA256};
use rusqlite::{OptionalExtension, params};
use tokio::io::AsyncReadExt;
use tokio::runtime::Handle;
use uuid::Uuid;

use super::{Asset, AssetOrigin, BotLibrary, Format, Upload, insert_document};
use crate::store::{Database, UserMessageSource};
use crate::workspace_path;

/// Owns cleanup until either a reply or a standalone snapshot commits. If the
/// process exits first, startup replays committed intents before sweeping stages.
pub struct StagedFile {
    id: Uuid,
    path: String,
    index: BotLibrary,
    cleanup: Option<Handle>,
}

impl StagedFile {
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// Publish an approved private copy without linking it to a message.
    /// Cancellation or failure before commit leaves the stage owned by this guard.
    pub async fn save_snapshot(
        mut self,
        source: Option<UserMessageSource>,
    ) -> Result<(Uuid, String)> {
        let store = self.index.store.clone();
        let bot = self.index.bot;
        // A queued Store operation can outlive the calling tool.
        let (request, _lifetime) = tokio::sync::oneshot::channel::<()>();
        store
            .with_library_write(bot, move |main, db, _, commit| {
                let tx = db.transaction()?;
                let asset = Asset::find(main, &tx, bot, self.id)?
                    .context("missing Workspace stage")?;
                // Deduplicate a repeated save from the same request, even after
                // restart. Keep neither a live path nor a reusable read grant.
                if let Some(source) = source {
                    ensure!(source.bot == bot, "snapshot request belongs to another Bot");
                    let mut digest = Digest::new(&SHA256);
                    digest.update(&source.message_id.to_be_bytes());
                    digest.update(&asset.hash);
                    digest.update(self.path.as_bytes());
                    let key = format!("snapshot:{}", URL_SAFE_NO_PAD.encode(digest.finish()));
                    let prior = tx.query_row(
                        "SELECT d.document_id, d.title, d.removed_from_library FROM library_assets a
                         JOIN documents d ON d.asset_id = a.asset_id AND d.bot_id = a.bot_id
                         WHERE a.bot_id = ?1 AND a.upload_key = ?2 AND d.origin = 'workspace_snapshot'",
                        params![bot.as_bytes(), key],
                        |row| Ok((Uuid::from_bytes(row.get(0)?), row.get(1)?, row.get::<_, bool>(2)?)),
                    ).optional()?;
                    if let Some((id, title, removed)) = prior {
                        ensure!(!removed, "snapshot was removed");
                        return Ok((id, title));
                    }
                    tx.execute("UPDATE library_assets SET upload_key = ?1 WHERE bot_id = ?2 AND asset_id = ?3",
                        params![key, bot.as_bytes(), self.id.as_bytes()])?;
                }
                let metadata = asset.metadata;
                let format = Format::for_file(&metadata.name, Some(&metadata.media_type))?;
                let id = Uuid::new_v4();
                let document = format.document(
                    id,
                    self.id,
                    metadata.name.clone(),
                    AssetOrigin::WorkspaceSnapshot,
                );
                insert_document(&tx, &self.index, document)?;
                ensure!(!request.is_closed(), "snapshot cancelled");
                commit(tx)?;
                self.cleanup = None;
                self.index.dispatch_private([id]);
                Ok((id, metadata.name))
            })
            .await
    }

    pub(in crate::store) fn publish(mut files: Vec<Self>, db: &mut Database) {
        for file in &mut files {
            file.cleanup = None;
        }
        if let Some(file) = files.first() {
            file.index
                .publish_submissions(&db.connection, &mut db.library);
        }
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if let Some(runtime) = self.cleanup.take() {
            let index = self.index.clone();
            let id = self.id;
            runtime.spawn(async move {
                if let Err(error) = index.discard_staged(id).await
                    && !error.is::<super::super::LibraryBotUnavailable>()
                {
                    crate::logging::failure(
                        "workspace_cleanup_failed",
                        "Could not discard Workspace stage",
                        &error,
                    );
                }
            });
        }
    }
}

impl BotLibrary {
    /// Capture an approved relative path through the same bounded ingestion as
    /// chat uploads. The caller must authorize the read before calling this.
    pub async fn stage_workspace_file(&self, root: Dir, path: String) -> Result<StagedFile> {
        workspace_path::validate(&path).map_err(anyhow::Error::msg)?;
        let (file, filename, path) = tokio::task::spawn_blocking(move || {
            let (file, name) = workspace_path::open_regular(root, &path)?;
            Ok::<_, io::Error>((file.into_std(), name.to_owned(), path))
        })
        .await?
        .context("expected a readable regular file without symlinks in the Agent Workspace")?;
        let body = stream::try_unfold(tokio::fs::File::from_std(file), |mut file| async move {
            let mut chunk = vec![0; 64 * 1024];
            let len = file.read(&mut chunk).await?;
            chunk.truncate(len);
            Ok::<_, io::Error>((len != 0).then_some((chunk, file)))
        });
        let upload = Upload {
            target: UploadTarget::Chat,
            key: Uuid::new_v4(),
            filename,
            media_type: None,
        };
        let index = self.clone();
        let cleanup = Handle::current();
        self.ingest(upload, Box::pin(body), None, move |receipt| StagedFile {
            id: receipt.asset_id,
            path,
            index,
            cleanup: Some(cleanup),
        })
        .await
    }
}
