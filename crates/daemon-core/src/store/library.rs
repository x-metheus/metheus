//! Bot Library operations share the Store worker lease with Permanent Deletion.

use std::collections::HashMap;
use std::io;

use anyhow::{Context, Result};
use cap_std::fs::Dir;
use metheus_daemon_instance::LockedDaemonHome;
use metheus_private_fs::open_dir;
use metheus_protocol::library::LibraryChanged;
use rusqlite::Connection;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use super::{Database, Store, knowledge::links::Workspace};
use crate::instance::{LIBRARY_ASSETS, prepare_library_assets};

// Keep the second connection private so other Store operations cannot skip
// Bot admission by using `Store::run` directly.
pub(super) struct Library {
    knowledge: Connection,
    pub(super) workspace: Option<Workspace>,
    home: Option<Dir>,
    jobs: HashMap<Uuid, watch::Sender<()>>,
}

impl Library {
    pub(super) fn new(
        knowledge: Connection,
        events: &broadcast::Sender<LibraryChanged>,
    ) -> Result<Self> {
        // Restored links must fail closed if a caller reads before startup binds
        // the configured Workspace. No file is opened during database recovery.
        let linked: bool = knowledge.query_row(
            "SELECT EXISTS(SELECT 1 FROM documents WHERE storage_mode = 'workspace_link'
                AND source_status = 'available' AND removed_from_library = 0)",
            [],
            |row| row.get(0),
        )?;
        Ok(Self {
            knowledge,
            workspace: linked.then(|| Workspace::new(None, events.clone())),
            home: None,
            jobs: HashMap::new(),
        })
    }

    /// Check the caller of a cross-Bot lookup under the same lease as owner access.
    pub(super) fn is_live(main: &Connection, bot: Uuid) -> rusqlite::Result<bool> {
        main.query_row(
            "SELECT EXISTS (SELECT 1 FROM bots WHERE id = ?1)
             AND NOT EXISTS (SELECT 1 FROM pending_library_deletions WHERE bot_id = ?1)",
            [bot.as_bytes()],
            |row| row.get(0),
        )
    }

    /// Admit both regular Library work and Conversation transactions that already
    /// hold the Store lease. Never check authorization in a separate checkout.
    pub(super) fn access<T>(
        &mut self,
        main: &Connection,
        bot: Uuid,
        operation: impl FnOnce(
            &mut Connection,
            &dyn Fn() -> io::Result<Dir>,
            watch::Receiver<()>,
        ) -> Result<T>,
    ) -> Result<T> {
        anyhow::ensure!(
            Self::is_live(main, bot)?,
            super::knowledge::LibraryBotUnavailable
        );
        let assets = || {
            let home = self.home.as_ref().ok_or(io::ErrorKind::NotConnected)?;
            prepare_library_assets(home, bot)
        };
        let cancellation = self
            .jobs
            .entry(bot)
            .or_insert_with(|| watch::Sender::new(()))
            .subscribe();
        operation(&mut self.knowledge, &assets, cancellation)
    }

    // Bot removal is committed. Publish its terminal revision before cleanup
    // drops the counter, even when private asset cleanup needs a retry.
    pub(super) fn publish_deletion(&self, bot: Uuid, events: &broadcast::Sender<LibraryChanged>) {
        match super::knowledge::revision(&self.knowledge, bot) {
            Ok(last) => {
                let _ = events.send(LibraryChanged {
                    bot_id: bot,
                    library_revision: last.saturating_add(1),
                });
            }
            Err(_) => tracing::error!(
                error_code = "library_revision_failed",
                "Could not read deleted Bot's Library revision"
            ),
        }
    }

    pub(super) fn assert_idle(&self) {
        // DELETE journaling leaves no WAL to checkpoint on the final lease.
        debug_assert!(
            self.knowledge.is_autocommit(),
            "unfinished Library transaction during drain"
        );
    }
}

impl Store {
    /// Format Unix milliseconds in one saved or host time zone for the entire page.
    /// Each instant gets its own UTC offset, including across daylight saving changes.
    pub fn library_local_time(&self) -> impl Fn(i64) -> Result<String> + use<> {
        let zone = self.message_time_zone();
        move |millis| {
            let time = chrono::DateTime::from_timestamp_millis(millis)
                .context("invalid Library timestamp")?;
            Ok(super::local_time(time, zone))
        }
    }

    /// Live invalidations only. A lagging desktop must reconnect and refetch.
    pub fn subscribe_library_changes(&self) -> broadcast::Receiver<LibraryChanged> {
        self.library_events.subscribe()
    }

    /// Subscribe before doing background work outside the Store. Channel closure
    /// cancels the job. Returning workers must still commit through `with_library`.
    ///
    /// # Errors
    /// Returns an error if the Bot is unavailable or deletion is pending.
    pub async fn watch_library_deletion(&self, bot: Uuid) -> Result<watch::Receiver<()>> {
        self.with_library(bot, |_, _, cancellation| Ok(cancellation))
            .await
    }

    /// Use for every Bot-scoped read, search, asset operation and worker commit.
    /// The lease covers authorization through publication. Never retain the asset
    /// directory outside this closure or hold the lease during model inference.
    pub(super) async fn with_library<T: Send + 'static>(
        &self,
        bot: Uuid,
        operation: impl FnOnce(
            &mut Connection,
            &dyn Fn() -> io::Result<Dir>,
            watch::Receiver<()>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        self.with_library_state(bot, move |_, knowledge, assets, cancellation| {
            operation(knowledge, assets, cancellation)
        })
        .await
    }

    /// Inspect committed submission intents under the same lease as asset cleanup.
    /// A separate read before admission would race a message commit.
    pub(super) async fn with_library_state<T: Send + 'static>(
        &self,
        bot: Uuid,
        operation: impl FnOnce(
            &Connection,
            &mut Connection,
            &dyn Fn() -> io::Result<Dir>,
            watch::Receiver<()>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        self.run(move |db| {
            db.library
                .access(&db.connection, bot, |knowledge, assets, cancellation| {
                    operation(&db.connection, knowledge, assets, cancellation)
                })
        })
        .await
    }

    /// Bind asset operations to the locked Daemon Home and retry only recorded
    /// deletions before admitting work. An absent Bot alone is never evidence.
    ///
    /// # Errors
    /// Returns an error if the home or pending deletion list is unavailable.
    pub async fn recover_library_deletions(&self, home: &LockedDaemonHome) -> Result<()> {
        let directory = home.directory().try_clone()?;
        let retries = self
            .run(move |db| {
                let pending = db
                    .connection
                    .prepare("SELECT bot_id FROM pending_library_deletions")?
                    .query_map([], |row| row.get(0).map(Uuid::from_bytes))?
                    .collect::<Result<Vec<_>, _>>()?;
                db.library.home.get_or_insert(directory);
                let mut retries = Vec::new();
                for bot in pending {
                    db.finish_library_deletion(bot);
                    if db.library_deletion_marked(bot).unwrap_or(true) && db.cleaning.insert(bot) {
                        retries.push(bot);
                    }
                }
                Ok(retries)
            })
            .await?;
        for bot in retries {
            self.schedule_library_cleanup(bot, false);
        }
        Ok(())
    }
}

impl Database {
    // The Bot is already gone. Returning an error to the Conversation writer
    // here would skip runtime teardown.
    pub(super) fn finish_library_deletion(&mut self, bot: Uuid) {
        self.library.jobs.remove(&bot);
        if self.delete_library(bot).is_err() {
            tracing::error!(
                error_code = "library_deletion_failed",
                "Library deletion remains pending"
            );
        }
    }

    fn delete_library(&mut self, bot: Uuid) -> Result<()> {
        let key = bot.as_bytes();
        let tx = self.library.knowledge.transaction()?;
        // Cascades remove links, chunks and embeddings. The document and chunk
        // triggers delete FTS rows, but only rebuild retires their shadow terms.
        tx.execute("DELETE FROM documents WHERE bot_id = ?1", [key])?;
        tx.execute("DELETE FROM library_assets WHERE bot_id = ?1", [key])?;
        tx.execute("DELETE FROM library_revisions WHERE bot_id = ?1", [key])?;
        tx.execute(
            "INSERT INTO documents_fts(documents_fts) VALUES('rebuild')",
            [],
        )?;
        tx.execute(
            "INSERT INTO document_chunks_fts(document_chunks_fts) VALUES('rebuild')",
            [],
        )?;
        tx.commit()?;

        let home = self
            .library
            .home
            .as_ref()
            .context("Library home unavailable")?;
        remove_assets(home, bot)?;
        self.connection.execute(
            "DELETE FROM pending_library_deletions WHERE bot_id = ?1",
            [key],
        )?;
        Ok(())
    }
}

fn remove_assets(home: &Dir, bot: Uuid) -> io::Result<()> {
    let assets = open_dir(home, LIBRARY_ASSETS.as_ref())
        .and_then(|root| open_dir(&root, bot.to_string().as_ref()));
    match assets {
        Ok(dir) => dir.remove_open_dir_all(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}
