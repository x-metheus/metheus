//! Durable Bot permissions and Conversation approval activity.

use std::collections::HashMap;

use anyhow::{Context, Result};
use rig_ecs::model::Connection as Model;
use rusqlite::{Connection, OptionalExtension, params};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{Store, card_responses, events, notifications};
use crate::approvals::{Check, Decision, EVENT, Event, ReviewRequest, Settings, Source, Status};

const SETTINGS_CHANGED: &str = "Bot permissions changed. Request this operation again.";
const SCOPE_CHANGED: &str = "The operation scope changed. Request this operation again.";

pub(super) struct Pending {
    revision: Option<i64>,
    check: Check,
    response: oneshot::Sender<Decision>,
}

pub(super) fn stale_reason(
    db: &Connection,
    reviewed_revision: Option<i64>,
    check: &Check,
) -> Result<Option<&'static str>> {
    if let Some(reviewed) = reviewed_revision
        && revision(db)? != reviewed
    {
        Ok(Some(SETTINGS_CHANGED))
    } else if !check(db)? {
        Ok(Some(SCOPE_CHANGED))
    } else {
        Ok(None)
    }
}

pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS bot_approval_settings (
            singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
            revision INTEGER NOT NULL,
            settings TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS pending_bot_approvals (
            id BLOB PRIMARY KEY NOT NULL,
            bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
            event TEXT NOT NULL
        );",
    )?;
    expire_pending(
        db,
        "The Agent Daemon restarted. Request this operation again.",
    )?;
    Ok(())
}

fn settings(db: &Connection) -> Result<(i64, Settings)> {
    let row = db
        .query_row(
            "SELECT revision, settings FROM bot_approval_settings WHERE singleton = 1",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    match row {
        Some((revision, data)) => Ok((revision, serde_json::from_str(&data)?)),
        None => Ok((0, Settings::default())),
    }
}

fn revision(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT coalesce((SELECT revision FROM bot_approval_settings WHERE singleton = 1), 0)",
        [],
        |row| row.get(0),
    )
}

fn pending(db: &Connection, id: Uuid) -> Result<Option<Event>> {
    let data: Option<String> = db
        .query_row(
            "SELECT event FROM pending_bot_approvals WHERE id = ?1",
            [id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    data.map(|data| Ok(serde_json::from_str(&data)?))
        .transpose()
}

fn expire_pending(db: &Connection, reason: &str) -> Result<()> {
    let mut statement = db.prepare("DELETE FROM pending_bot_approvals RETURNING event")?;
    for data in statement.query_map([], |row| row.get::<_, String>(0))? {
        let mut event: Event = serde_json::from_str(&data?)?;
        mark_stale(&mut event, reason);
        record(db, &event)?;
    }
    Ok(())
}

fn mark_stale(event: &mut Event, reason: &str) {
    event.status = Status::Stale;
    event.reason.insert_str(0, &format!("{reason} "));
}

fn record(db: &Connection, event: &Event) -> Result<()> {
    let position = super::timeline::save_approval(db, event)?;
    events::append(db, event.bot, EVENT, serde_json::to_string(event)?)?;
    super::timeline::publish_item(db, event.bot, position, true)
}

fn review_request(db: &Connection, source: Source) -> Result<Option<ReviewRequest>> {
    if let Source::User(message) = source
        && let Some(response) = db
            .prepare_cached(
                "SELECT response FROM card_responses WHERE message_id = ?1 AND bot_id = ?2",
            )?
            .query_row(params![message.message_id, message.bot.as_bytes()], |row| {
                card_responses::read_json(row, 0)
            })
            .optional()?
            .flatten()
    {
        return Ok(Some(ReviewRequest::Card(response)));
    }
    Ok(super::autonomous_tasks::approval_text(db, source)?.map(ReviewRequest::Text))
}

pub(super) fn expire_stale(
    db: &Connection,
    requests: &HashMap<Uuid, Pending>,
) -> Result<Vec<Uuid>> {
    let mut expired = Vec::new();
    for (&id, live) in requests {
        if let Some(reason) = stale_reason(db, live.revision, &live.check)?
            && let Some(mut event) = pending(db, id)?
        {
            mark_stale(&mut event, reason);
            db.execute("DELETE FROM pending_bot_approvals WHERE id = ?1", [id.as_bytes()])?;
            record(db, &event)?;
            expired.push(id);
        }
    }
    Ok(expired)
}

impl Store {
    pub(crate) async fn bot_permissions(&self) -> Result<Settings> {
        self.run(|db| Ok(settings(&db.connection)?.1)).await
    }

    pub(crate) async fn save_bot_permissions(&self, update: Settings) -> Result<Settings> {
        let (update, changed) = self.run(move |db| {
            let tx = db.connection.transaction()?;
            let (previous_revision, previous) = settings(&tx)?;
            if update == previous {
                return Ok((update, false));
            }
            tx.execute(
                "INSERT INTO bot_approval_settings VALUES (1, ?1, ?2)
                 ON CONFLICT(singleton) DO UPDATE SET revision = excluded.revision, settings = excluded.settings",
                params![previous_revision + 1, serde_json::to_string(&update)?],
            )?;
            let expired = expire_stale(&tx, &db.pending_approvals)?;
            tx.commit()?;
            for id in expired {
                db.pending_approvals.remove(&id);
            }
            Ok((update, true))
        }).await?;
        if changed {
            self.events_changed();
        }
        Ok(update)
    }

    pub(crate) async fn approval_context(
        &self,
        bot: Uuid,
        source: Option<crate::approvals::Source>,
    ) -> Result<(i64, Settings, String, Option<Model>, Option<ReviewRequest>)> {
        self.run(move |db| {
            let (revision, settings) = settings(&db.connection)?;
            let bot_name = db
                .connection
                .query_row(
                    "SELECT name FROM bots WHERE id = ?1",
                    [bot.as_bytes()],
                    |row| row.get(0),
                )
                .optional()?
                .context("Approval Conversation no longer exists")?;
            let request = source
                .filter(|source| source.message().bot == bot)
                .map(|source| review_request(&db.connection, source))
                .transpose()?
                .flatten();
            Ok((
                revision,
                settings,
                bot_name,
                db.settings.connection(),
                request,
            ))
        })
        .await
    }

    pub(crate) async fn approval_is_current(
        &self,
        reviewed_revision: Option<i64>,
        check: Check,
    ) -> Result<bool> {
        self.run(move |db| Ok(stale_reason(&db.connection, reviewed_revision, &check)?.is_none()))
            .await
    }

    pub(crate) async fn record_automatic_approval(
        &self,
        mut event: Event,
        reviewed_revision: i64,
        check: Check,
    ) -> Result<bool> {
        let allowed = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let stale = stale_reason(&tx, Some(reviewed_revision), &check)?;
                if let Some(reason) = stale {
                    mark_stale(&mut event, reason);
                }
                record(&tx, &event)?;
                tx.commit()?;
                Ok(stale.is_none())
            })
            .await?;
        self.events_changed();
        Ok(allowed)
    }

    pub(crate) async fn record_pending_approval(
        &self,
        mut event: Event,
        reviewed_revision: Option<i64>,
        check: Check,
        response: oneshot::Sender<Decision>,
    ) -> Result<bool> {
        let id = event.id;
        let recorded = self
            .run(move |db| {
                if response.is_closed() {
                    return Ok(false);
                }
                let tx = db.connection.transaction()?;
                let stale = stale_reason(&tx, reviewed_revision, &check)?;
                if let Some(reason) = stale {
                    mark_stale(&mut event, reason);
                } else {
                    tx.execute(
                        "INSERT INTO pending_bot_approvals VALUES (?1, ?2, ?3)",
                        params![
                            id.as_bytes(),
                            event.bot.as_bytes(),
                            serde_json::to_string(&event)?
                        ],
                    )?;
                    notifications::append(&tx, event.bot, notifications::Kind::ApprovalRequired)?;
                }
                record(&tx, &event)?;
                tx.commit()?;
                if stale.is_none() {
                    db.pending_approvals.insert(
                        id,
                        Pending {
                            revision: reviewed_revision,
                            check,
                            response,
                        },
                    );
                }
                Ok(stale.is_none())
            })
            .await?;
        self.events_changed();
        Ok(recorded)
    }

    pub(crate) async fn resolve_approval(
        &self,
        bot: Uuid,
        id: Uuid,
        decision: Decision,
        device: Option<Uuid>,
    ) -> Result<bool> {
        let resolved = self.run(move |db| {
            let tx = db.connection.transaction()?;
            let Some(mut event) = pending(&tx, id)?.filter(|event| event.bot == bot) else {
                return Ok(None);
            };
            let Some(live) = db.pending_approvals.get(&id) else {
                return Ok(None);
            };
            if live.response.is_closed() {
                return Ok(None);
            }
            if let Some(device) = device {
                let active = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM paired_devices WHERE id = ?1 AND revoked_at IS NULL)",
                    [device.as_bytes()], |row| row.get::<_, bool>(0),
                )?;
                if !active {
                    return Ok(None);
                }
            }
            if let Some(reason) = stale_reason(&tx, live.revision, &live.check)? {
                mark_stale(&mut event, reason);
            } else {
                let (status, reason) = match decision {
                    Decision::Approve => (Status::Allowed, "Approved in Chat. "),
                    Decision::Deny => (Status::Denied, "Denied in Chat. "),
                };
                event.status = status;
                event.reason.insert_str(0, reason);
            }
            tx.execute("DELETE FROM pending_bot_approvals WHERE id = ?1", [id.as_bytes()])?;
            record(&tx, &event)?;
            tx.commit()?;
            let live = db.pending_approvals.remove(&id).expect("approval held by database lock");
            if !matches!(event.status, Status::Stale) {
                let _ = live.response.send(decision);
            }
            Ok(Some(event.status))
        }).await?;
        if resolved.is_some() {
            self.events_changed();
        }
        Ok(matches!(resolved, Some(Status::Allowed | Status::Denied)))
    }

    pub(crate) async fn cancel_approval(&self, id: Uuid) -> Result<()> {
        let cancelled = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let event = pending(&tx, id)?;
                if let Some(mut event) = event {
                    mark_stale(
                        &mut event,
                        "The operation ended before it could be approved.",
                    );
                    tx.execute(
                        "DELETE FROM pending_bot_approvals WHERE id = ?1",
                        [id.as_bytes()],
                    )?;
                    record(&tx, &event)?;
                    tx.commit()?;
                    db.pending_approvals.remove(&id);
                    return Ok(true);
                }
                db.pending_approvals.remove(&id);
                Ok(false)
            })
            .await?;
        if cancelled {
            self.events_changed();
        }
        Ok(())
    }
}
