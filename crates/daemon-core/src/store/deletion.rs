//! Only the two durable markers authorize cleanup. The in-memory reservation
//! spans the runtime handoff, executor shutdown and all delayed attempts.
use anyhow::Result;
use serde::Serialize;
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

struct Markers {
    library: bool,
    profile: bool,
}

impl Database {
    fn deletion_markers(&self, bot: Uuid) -> Result<Markers> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_library_deletions WHERE bot_id = ?1),
                    EXISTS(SELECT 1 FROM pending_profile_deletions WHERE bot_id = ?1)",
            [bot.as_bytes()],
            |row| {
                Ok(Markers {
                    library: row.get(0)?,
                    profile: row.get(1)?,
                })
            },
        )?)
    }

    fn marked(&self, bot: Uuid) -> Result<bool> {
        let markers = self.deletion_markers(bot)?;
        Ok(markers.library || markers.profile)
    }
}

impl Store {
    /// List committed deletions with at least one outstanding marker.
    ///
    /// # Errors
    /// Returns an error if the markers cannot be read.
    pub async fn pending_deletions(&self) -> Result<Vec<PendingDeletion>> {
        self.run(|db| {
            let mut stmt = db.connection.prepare(
                "SELECT bot_id FROM pending_library_deletions UNION SELECT bot_id FROM pending_profile_deletions",
            )?;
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

    /// Re-read both permissions under the Store lease. A previous attempt may
    /// have completed either half. Library failure must never skip the profile.
    pub(crate) async fn prepare_profile_deletion(
        &self,
        bot: Uuid,
        retry_library: bool,
    ) -> Result<bool> {
        self.run(move |db| {
            let markers = db.deletion_markers(bot)?;
            if markers.library && retry_library {
                db.finish_library_deletion(bot);
            }
            Ok(markers.profile)
        })
        .await
    }

    pub(crate) async fn continue_deletion(&self, bot: Uuid, exhausted: bool) -> Result<bool> {
        self.run(move |db| {
            if !exhausted && db.marked(bot).unwrap_or(true) {
                return Ok(true);
            }
            db.cleaning.remove(&bot);
            Ok(false)
        })
        .await
    }

    pub(crate) async fn claim_deletion(&self, bot: Uuid) -> Result<bool> {
        self.run(move |db| Ok(db.marked(bot)? && db.cleaning.insert(bot)))
            .await
    }
}
