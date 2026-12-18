//! The writer observes policy and Library commits even when no worker is
//! scheduled (a proposal, a busy Bot, or a historical citation). Each actual
//! read and transition checks authority independently of these notifications.
use super::*;
use crate::store::knowledge;

pub(crate) enum Recheck {
    All,
    Policy,
    Library(Uuid),
}

impl Scope {
    pub(super) fn permitted(&self, db: &Connection) -> Result<bool> {
        Ok(self.sender != self.recipient
            && Library::is_live(db, self.sender)?
            && Library::is_live(db, self.recipient)?
            && self.policy.current(db, self.recipient)?)
    }

    pub(super) fn current_source(&self, db: &Connection, library: &mut Library) -> Result<bool> {
        let Some(doc) = self.source else {
            return Ok(true);
        };
        knowledge::current_source(db, library, self.recipient, doc.id, doc.revision)
    }
}

impl Request {
    fn permitted(&self, db: &Connection) -> Result<bool> {
        if self.progress.references_unavailable {
            return Ok(false);
        }
        if let Some(Authority::Paired { desktop }) = self.progress.authority
            && !actions::paired(db, desktop)?
        {
            return Ok(false);
        }
        self.scope.permitted(db)
    }

    pub(super) fn authorized(&self, db: &Connection, library: &mut Library) -> Result<bool> {
        Ok(self.permitted(db)? && self.scope.current_source(db, library)?)
    }

    fn current_after(
        &self,
        change: &Recheck,
        db: &Connection,
        library: &mut Library,
    ) -> Result<bool> {
        // Library events follow a commit, including those from the Workspace
        // scanner. Do not reopen every historical file on each indexing update.
        match change {
            Recheck::All => self.authorized(db, library),
            Recheck::Policy => self.permitted(db),
            Recheck::Library(owner) => {
                let Some(doc) = self.scope.source else {
                    return Ok(true);
                };
                if !Library::is_live(db, *owner)? {
                    return Ok(false);
                }
                library.access(db, *owner, |index, _, _| {
                    knowledge::visible_revision(index, *owner, doc.id, doc.revision)
                })
            }
        }
    }
}

impl Progress {
    pub(super) fn retire_references(&mut self) {
        self.references_unavailable = true;
        self.source_title = None;
        if let Some(receipt) = &mut self.answer {
            // Retain displayed text and extraction uncertainty, never the locator.
            if receipt.answer.extraction_methods.is_empty() {
                receipt
                    .answer
                    .extraction_methods
                    .resize(receipt.answer.citations.len(), "unknown".into());
            }
            receipt.answer.citations.clear();
        }
    }
}

impl Store {
    pub(crate) async fn revalidate_collaborations(
        &self,
        change: Recheck,
        deadlines: Deadlines,
    ) -> Result<Option<Vec<Scheduled>>> {
        let schedule = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let owner = match &change {
                    Recheck::Library(id) => Some(id.as_bytes()),
                    _ => None,
                };
                let ids = tx
                    .prepare_cached(
                        "SELECT id FROM collaboration_requests
                         WHERE json_extract(progress,'$.references_unavailable') IS NOT 1
                           AND (?1 IS NULL OR (recipient=?1 AND json_extract(scope,'$.source') IS NOT NULL))",
                    )?
                    .query_map([owner], |row| {
                        row.get(0).map(Uuid::from_bytes)
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut changed = false;
                for id in ids {
                    let mut request = load(&tx, id)?
                        .ok_or_else(|| anyhow::anyhow!("missing Collaboration Request"))?;
                    let current = request.current_after(&change, &tx, &mut db.library)?;
                    let expired = !request.progress.state.is_settled()
                        && request.active_time(&deadlines).is_none();
                    if current && !expired {
                        continue;
                    }
                    if expired {
                        if !current {
                            request.progress.retire_references();
                        }
                        attempts::stop(&tx, &mut request, Reason::TimedOut)?;
                    } else if request.progress.state.is_settled() {
                        request.progress.retire_references();
                        save(&tx, &mut request)?;
                    } else {
                        attempts::stop(&tx, &mut request, Reason::SourceUnavailable)?;
                    }
                    changed = true;
                }
                let schedule = changed.then(|| schedule::active(&tx)).transpose()?;
                tx.commit()?;
                Ok(schedule)
            })
            .await?;
        if schedule.is_some() {
            self.events_changed();
        }
        Ok(schedule)
    }
}
