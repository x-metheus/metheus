//! A message commit in the main database owns its staged bytes immediately,
//! including the interval before projection creates a Library document.

use std::collections::HashSet;
use std::io;
use std::time::Duration;

use anyhow::Result;
use cap_std::fs::Dir;
use chrono::Utc;
use rusqlite::{Connection, params};
use uuid::Uuid;

use super::{Asset, original};
use crate::store::Store;
use crate::store::knowledge::{BotLibrary, LibraryBotUnavailable};

const HOUR: Duration = Duration::from_secs(3600);

impl Store {
    /// Sweep abandoned stages after binding the locked home, before HTTP admission.
    /// During service allow a day for a composer to submit or retry its upload.
    pub async fn recover_uploads(&self) -> Result<()> {
        for bot in self.library_bots().await? {
            let index = self.knowledge_index(bot);
            index.recover_submissions().await?;
            index.sweep(Sweep::Startup).await?;
            let pending = self.with_library(bot, move |db, _, _| {
                Ok(db.prepare("SELECT document_id FROM documents WHERE bot_id = ?1 AND storage_mode = 'private_asset'
                    AND removed_from_library = 0 AND (parse_status = 'pending'
                        OR (parse_status = 'needs_ocr' AND ocr_status IN ('not_requested', 'pending')))
                    ORDER BY created_at, id")?
                    .query_map([bot.as_bytes()], |row| row.get(0).map(Uuid::from_bytes))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            }).await?;
            if !pending.is_empty() {
                index.dispatch_private(pending);
            }
        }
        let store = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = store.shutdown().wait_for_request() => return,
                    _ = tokio::time::sleep(HOUR) => {}
                    // Coalesce failures, including a file that stays locked across sweeps.
                    _ = async {
                        store.library_cleanup.notified().await;
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    } => {}
                }
                if let Err(error) = store.expire_uploads().await {
                    crate::logging::failure(
                        "upload_cleanup_failed",
                        "Could not expire staged uploads",
                        &error,
                    );
                }
            }
        });
        Ok(())
    }

    async fn expire_uploads(&self) -> Result<()> {
        let mut result = Ok(());
        for bot in self.library_bots().await? {
            if let Err(error) = self.knowledge_index(bot).sweep(Sweep::Expired).await
                && !error.is::<LibraryBotUnavailable>()
            {
                // A failed stage cleanup must not starve other Bots' retries.
                result = Err(error);
            }
        }
        result
    }
}

#[derive(Clone, Copy)]
enum Sweep {
    Startup,
    Expired,
    Cancel(Uuid),
}

impl BotLibrary {
    /// Cancel an unsubmitted stage. Safe to call after a failed or ambiguous send.
    pub async fn discard_staged(&self, id: Uuid) -> Result<bool> {
        self.sweep(Sweep::Cancel(id)).await
    }

    async fn sweep(&self, sweep: Sweep) -> Result<bool> {
        let bot = self.bot;
        let index = self.clone();
        self.store.with_library_state(bot, move |main, db, assets, _| {
            let cutoff = match sweep {
                Sweep::Expired => (Utc::now() - chrono::Duration::days(1)).timestamp_millis(),
                _ => i64::MAX,
            };
            let target = match sweep { Sweep::Cancel(id) => Some(id), _ => None };
            let pending = main.prepare("SELECT asset_id FROM pending_library_submissions WHERE bot_id = ?1")?
                .query_map([bot.as_bytes()], |row| row.get(0).map(Uuid::from_bytes))?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
            if !matches!(sweep, Sweep::Cancel(_)) {
                let retired = db.prepare(
                    "SELECT a.asset_id FROM library_assets a JOIN documents d ON d.asset_id = a.asset_id
                     WHERE a.bot_id = ?1 AND d.bot_id = ?1 AND d.removed_from_library = 1 AND a.byte_size > 0
                     AND NOT EXISTS (SELECT 1 FROM document_messages WHERE document_id = d.document_id)"
                )?.query_map([bot.as_bytes()], |row| row.get(0).map(Uuid::from_bytes))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for id in retired {
                    index.retire_original(main, db, assets, id);
                }
            }
            let tx = db.transaction()?;
            let candidates = tx.prepare(
                "SELECT a.asset_id FROM library_assets a WHERE a.bot_id = ?1 AND a.upload_key IS NOT NULL
                 AND a.created_at <= ?2 AND (?3 IS NULL OR a.asset_id = ?3)
                 AND NOT EXISTS (SELECT 1 FROM documents d WHERE d.asset_id = a.asset_id)"
            )?.query_map(params![bot.as_bytes(), cutoff, target.as_ref().map(Uuid::as_bytes)], |row| row.get(0).map(Uuid::from_bytes))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut removed = Vec::new();
            for id in candidates {
                if !pending.contains(&id) {
                    tx.execute("DELETE FROM library_assets WHERE bot_id = ?1 AND asset_id = ?2", params![bot.as_bytes(), id.as_bytes()])?;
                    removed.push(id);
                }
            }
            tx.commit()?;
            // Always retire the row first. A crash here leaves only a file that
            // the next startup can identify, never a dangling committed record.
            if matches!(sweep, Sweep::Startup) {
                let dir = assets()?;
                // Only interrupted publications and discarded stages have no row.
                // Retrying tombstones here too could turn a locked file into a startup error.
                let mut known = db.prepare(
                    "SELECT EXISTS(SELECT 1 FROM library_assets WHERE bot_id = ?1 AND asset_id = ?2)"
                )?;
                for entry in dir.entries()? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".original"))
                        .and_then(|s| Uuid::parse_str(s).ok()) else { continue };
                    if name == original(id).as_str() && !pending.contains(&id)
                        && !known.query_row(params![bot.as_bytes(), id.as_bytes()], |row| row.get::<_, bool>(0))?
                        && entry.file_type()?.is_file() {
                        unlink(&dir, id)?;
                    }
                }
            } else if !removed.is_empty() {
                let dir = assets()?;
                for &id in &removed { unlink(&dir, id)?; }
            }
            Ok(!removed.is_empty())
        }).await
    }

    /// A committed tombstone keeps its upload key. Its byte count remains charged
    /// until unlink succeeds, even across a crash between unlink and the UPDATE.
    pub(in crate::store::knowledge) fn retire_original(
        &self,
        main: &Connection,
        db: &Connection,
        directory: &dyn Fn() -> io::Result<Dir>,
        id: Uuid,
    ) {
        let result = Asset::find(main, db, self.bot, id).and_then(|owner| {
            if owner.is_none() {
                unlink(&directory()?, id)?;
                db.execute(
                    "UPDATE library_assets SET byte_size = 0 WHERE bot_id = ?1 AND asset_id = ?2",
                    params![self.bot.as_bytes(), id.as_bytes()],
                )?;
            }
            Ok(())
        });
        if result.is_err() {
            self.store.library_cleanup.notify_one();
        }
    }
}

fn unlink(dir: &Dir, id: Uuid) -> io::Result<()> {
    match dir.remove_file(original(id)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
