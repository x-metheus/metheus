//! Private copies handed to asynchronous desktop readers, scoped to a paired connection.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use reqwest::StatusCode;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{request_cancelled, JsonOutcome, ShellError};

mod storage;
use storage::OpenCopy;
pub(crate) use storage::OpenDirectory;

#[derive(Default)]
pub(super) struct OpenedFiles(Mutex<HashMap<Uuid, BotFiles>>);

#[derive(Default)]
struct BotFiles {
    pending: usize,
    cancelled: CancellationToken,
    copies: Vec<OpenCopy>,
}

pub(super) struct Opening<'a> {
    files: &'a OpenedFiles,
    bot: Uuid,
    pub(super) cancelled: CancellationToken,
}

impl Opening<'_> {
    // Serialize handing off the path and retaining it with deletion. A new open for
    // the same UUID must never revive a transfer cancelled by an earlier snapshot.
    pub(super) fn publish(
        &self,
        file: OpenCopy,
        open: impl FnOnce() -> Result<(), ShellError>,
    ) -> Result<(), ShellError> {
        let mut files = self.files.lock();
        if self.cancelled.is_cancelled() {
            return Err(request_cancelled());
        }
        let bot = files.get_mut(&self.bot).ok_or_else(request_cancelled)?;
        open()?;
        bot.copies.push(file);
        Ok(())
    }
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        let mut files = self.files.lock();
        if self.cancelled.is_cancelled() {
            return;
        }
        if let Some(bot) = files.get_mut(&self.bot) {
            bot.pending -= 1;
            if bot.pending == 0 && bot.copies.is_empty() {
                files.remove(&self.bot);
            }
        }
    }
}

impl OpenedFiles {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, BotFiles>> {
        self.0.lock().expect("opened files lock poisoned")
    }

    pub(super) fn begin(&self, bot: Uuid) -> Opening<'_> {
        let mut files = self.lock();
        let entry = files.entry(bot).or_default();
        entry.pending += 1;
        Opening {
            files: self,
            bot,
            cancelled: entry.cancelled.clone(),
        }
    }

    fn discard(&self, matches: impl Fn(&Uuid) -> bool) {
        // Invalidate pending opens while locked, then unlink outside the registry lock.
        let discarded: Vec<_> = self
            .lock()
            .extract_if(|id, files| {
                if !matches(id) {
                    return false;
                }
                files.cancelled.cancel();
                true
            })
            .collect();
        drop(discarded);
    }

    pub(super) fn retire(&self) {
        self.discard(|_| true);
    }

    pub(super) fn observe(
        &self,
        method: &str,
        path: &str,
        status: StatusCode,
        outcome: &JsonOutcome,
    ) {
        match (method, path, status, outcome) {
            ("DELETE", path, StatusCode::NO_CONTENT, JsonOutcome::Empty) => {
                if let Some(id) = path
                    .strip_prefix("/bots/")
                    .and_then(|id| Uuid::try_parse(id).ok())
                {
                    self.discard(|bot| *bot == id);
                }
            }
            ("GET", "/bots", StatusCode::OK, JsonOutcome::Json { body }) => {
                // A malformed row makes the entire snapshot unsuitable for pruning.
                let ids = body.as_array().and_then(|bots| {
                    bots.iter()
                        .map(|bot| Uuid::try_parse(bot.get("id")?.as_str()?).ok())
                        .collect::<Option<HashSet<_>>>()
                });
                if let Some(ids) = ids {
                    self.discard(|bot| !ids.contains(bot));
                }
            }
            _ => {}
        }
    }
}
