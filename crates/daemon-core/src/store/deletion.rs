//! Durable Bot Library deletion markers and bounded retry coordination.
use anyhow::Result;
use serde::Serialize;
use std::time::Duration;
use uuid::Uuid;

use super::{Database, Store};

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct PendingDeletion {
    pub(crate) bot: Uuid,
    state: CleanupState,
}

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
enum CleanupState {
    Cleaning,
    Failed,
}

impl Database {
    pub(super) fn library_deletion_marked(&self, bot: Uuid) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_library_deletions WHERE bot_id = ?1)",
            [bot.as_bytes()],
            |row| row.get(0),
        )?)
    }
}

impl Store {
    /// List committed deletions with an outstanding Library cleanup marker.
    ///
    /// # Errors
    /// Returns an error if the markers cannot be read.
    pub async fn pending_deletions(&self) -> Result<Vec<PendingDeletion>> {
        self.run(|db| {
            let mut stmt = db
                .connection
                .prepare("SELECT bot_id FROM pending_library_deletions")?;
            let rows = stmt.query_map([], |row| {
                let bot = Uuid::from_bytes(row.get(0)?);
                let state = if db.cleaning.contains(&bot) {
                    CleanupState::Cleaning
                } else {
                    CleanupState::Failed
                };
                Ok(PendingDeletion { bot, state })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    /// Retry pending Library cleanup for a previously deleted Bot.
    ///
    /// # Errors
    /// Returns an error if the marker check fails.
    pub async fn retry_deletion(&self, bot: Uuid) -> Result<()> {
        let claimed = self
            .run(move |db| Ok(db.library_deletion_marked(bot)? && db.cleaning.insert(bot)))
            .await?;
        if claimed {
            self.schedule_library_cleanup(bot, true);
        }
        Ok(())
    }

    pub(super) fn schedule_library_cleanup(&self, bot: Uuid, immediate: bool) {
        let store = self.clone();
        tokio::spawn(async move {
            let shutdown = store.shutdown();
            let mut delays = immediate
                .then_some(0)
                .into_iter()
                .chain([1, 2, 4])
                .peekable();
            while let Some(seconds) = delays.next() {
                if seconds > 0 {
                    tokio::select! {
                        _ = shutdown.wait_for_request() => return,
                        _ = tokio::time::sleep(Duration::from_secs(seconds)) => (),
                    }
                } else if shutdown.requested() {
                    return;
                }
                let exhausted = delays.peek().is_none();
                let keep_retrying = store
                    .run(move |db| {
                        match db.library_deletion_marked(bot) {
                            Ok(true) => db.finish_library_deletion(bot),
                            Ok(false) => {
                                db.cleaning.remove(&bot);
                                return Ok(false);
                            }
                            Err(_) => {
                                tracing::error!(
                                    error_code = "library_deletion_failed",
                                    "Library deletion remains pending"
                                );
                            }
                        }
                        if !exhausted && db.library_deletion_marked(bot).unwrap_or(true) {
                            return Ok(true);
                        }
                        db.cleaning.remove(&bot);
                        Ok(false)
                    })
                    .await;
                if !matches!(keep_retrying, Ok(true)) {
                    return;
                }
            }
        });
    }
}
