//! One approved Workspace read. Only the private copy can reach settlement.

use std::io;

use anyhow::{Context, Result};
use cap_std::fs::Dir;
use futures::stream;
use metheus_protocol::library::UploadTarget;
use tokio::io::AsyncReadExt;
use tokio::runtime::Handle;
use uuid::Uuid;

use super::{BotLibrary, Upload};
use crate::store::Database;
use crate::workspace_path;

/// The reply owns cleanup until its message transaction commits. If the process
/// exits first, startup replays committed intents before sweeping orphan stages.
pub struct StagedFile {
    id: Uuid,
    index: BotLibrary,
    cleanup: Option<Handle>,
}

impl StagedFile {
    pub fn id(&self) -> Uuid {
        self.id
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
                        "reply_cleanup_failed",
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
        let (file, filename) = tokio::task::spawn_blocking(move || {
            workspace_path::open_regular(root, &path)
                .map(|(file, name)| (file.into_std(), name.to_owned()))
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
        self.ingest(upload, Box::pin(body), move |receipt| StagedFile {
            id: receipt.asset_id,
            index,
            cleanup: Some(cleanup),
        })
        .await
    }
}
