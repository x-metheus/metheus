//! A message commit in the main database owns its staged bytes immediately,
//! including the interval before projection creates a Library document.

use std::collections::HashSet;
use std::io;
use std::time::Duration;

use anyhow::Result;
use cap_std::fs::Dir;
use chrono::Utc;
use rusqlite::{Transaction, params};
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
        for bot in self.library_bots().await? {
            if let Err(error) = self.knowledge_index(bot).sweep(Sweep::Expired).await
                && !error.is::<LibraryBotUnavailable>()
            {
                return Err(error);
            }
        }
        Ok(())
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
        self.store.with_library_state(bot, move |main, db, assets, _| {
            let cutoff = match sweep {
                Sweep::Expired => (Utc::now() - chrono::Duration::days(1)).timestamp_millis(),
                _ => i64::MAX,
            };
            let target = match sweep { Sweep::Cancel(id) => Some(id), _ => None };
            let pending = main.prepare("SELECT asset_id FROM pending_library_submissions WHERE bot_id = ?1")?
                .query_map([bot.as_bytes()], |row| row.get(0).map(Uuid::from_bytes))?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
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
                let mut known = db.prepare(
                    "SELECT EXISTS(SELECT 1 FROM library_assets a
                     LEFT JOIN documents d ON d.bot_id = a.bot_id AND d.asset_id = a.asset_id
                     WHERE a.bot_id = ?1 AND a.asset_id = ?2 AND (d.id IS NULL OR d.removed_from_library = 0
                         OR EXISTS (SELECT 1 FROM document_messages WHERE document_id = d.document_id)))"
                )?;
                for entry in dir.entries()? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".original"))
                        .and_then(|s| Uuid::parse_str(s).ok()) else { continue };
                    if name == original(id).as_str() && entry.file_type()?.is_file() && !pending.contains(&id)
                        && !known.query_row(params![bot.as_bytes(), id.as_bytes()], |row| row.get::<_, bool>(0))? {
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
}

/// Keep the tombstone's asset identity and upload key so a delayed retry cannot
/// republish the document. Release the quota in the same transaction, but leave
/// the file intact until commit. Startup finishes any interrupted unlink.
pub(in crate::store::knowledge) fn retire_original(
    main: &rusqlite::Connection,
    tx: &Transaction<'_>,
    bot: Uuid,
    asset: Option<Uuid>,
    directory: &dyn Fn() -> io::Result<Dir>,
) -> Result<Option<(Dir, Uuid)>> {
    let Some(id) = asset else { return Ok(None) };
    if Asset::find(main, tx, bot, id)?.is_some() {
        return Ok(None);
    }
    tx.execute(
        "UPDATE library_assets SET byte_size = 0 WHERE bot_id = ?1 AND asset_id = ?2",
        params![bot.as_bytes(), id.as_bytes()],
    )?;
    Ok(Some((directory()?, id)))
}

pub(in crate::store::knowledge) fn unlink(dir: &Dir, id: Uuid) -> io::Result<()> {
    match dir.remove_file(original(id)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
