//! Serialize credential capture with Conversation events and the live tool waiter.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tokio::sync::oneshot;
use tokio::time::Instant;
use uuid::Uuid;

use super::{
    Store, events, notifications,
    vault::{VaultStore, WriteError},
};
use crate::credential_requests::{
    Admission, Answer, EVENT, Event, FulfillmentMetadata, Persistence, Request, Resolution, Status,
};
use crate::ephemeral_credentials::{CredentialScope, OneTimeCapture};

pub(super) struct Pending {
    cancelled: Arc<Mutex<bool>>,
    declined: Option<Arc<AtomicBool>>,
    scope: Option<CredentialScope>,
    response: oneshot::Sender<Answer>,
}

impl Pending {
    fn is_live(&self) -> bool {
        !*self.cancelled.lock().expect("capture lock poisoned") && !self.response.is_closed()
    }
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS pending_credential_requests (
            id BLOB PRIMARY KEY NOT NULL,
            bot_id BLOB NOT NULL UNIQUE REFERENCES bots(id) ON DELETE CASCADE,
            request TEXT NOT NULL
        );",
    )
}

pub(super) fn expire_on_restart(tx: &Transaction<'_>) -> Result<()> {
    let mut statement =
        tx.prepare("DELETE FROM pending_credential_requests RETURNING id, bot_id, request")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let event = Event {
            id: Uuid::from_bytes(row.get(0)?),
            bot: Uuid::from_bytes(row.get(1)?),
            status: Status::Stale,
            request: serde_json::from_str(row.get_ref(2)?.as_str()?)?,
            fulfillment: None,
        };
        append(tx, &event)?;
    }
    Ok(())
}

fn append(db: &Connection, event: &Event) -> Result<()> {
    let position = super::timeline::save_credential_request(db, event)?;
    events::append(db, event.bot, EVENT, serde_json::to_string(event)?)?;
    super::timeline::publish_item(db, event.bot, position, true)
}

fn expire(db: &Connection, id: Uuid) -> Result<bool> {
    let row: Option<([u8; 16], String)> = db
        .query_row(
            "DELETE FROM pending_credential_requests WHERE id = ?1 RETURNING bot_id, request",
            [id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((bot, request)) = row else {
        return Ok(false);
    };
    append(
        db,
        &Event {
            id,
            bot: Uuid::from_bytes(bot),
            status: Status::Stale,
            request: serde_json::from_str(&request)?,
            fulfillment: None,
        },
    )?;
    Ok(true)
}

impl Store {
    pub(crate) async fn pending_credential_requests(
        &self,
        bot: Uuid,
    ) -> Result<Option<Vec<Event>>> {
        self.run(move |db| {
            let mut select = db.connection.prepare_cached(
                "SELECT r.id, r.request FROM bots b
                 LEFT JOIN pending_credential_requests r ON r.bot_id = b.id WHERE b.id = ?1",
            )?;
            let mut rows = select.query([bot.as_bytes()])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let mut pending = Vec::new();
            if let Some(id) = row.get::<_, Option<[u8; 16]>>(0)?.map(Uuid::from_bytes)
                && db
                    .pending_credential_requests
                    .get(&id)
                    .is_some_and(Pending::is_live)
            {
                pending.push(Event {
                    id,
                    bot,
                    status: Status::Pending,
                    request: serde_json::from_str(row.get_ref(1)?.as_str()?)?,
                    fulfillment: None,
                });
            }
            Ok(Some(pending))
        })
        .await
    }

    pub(crate) async fn record_credential_request(
        &self,
        event: Event,
        cancelled: Arc<Mutex<bool>>,
        declined: Option<Arc<AtomicBool>>,
        scope: Option<CredentialScope>,
        response: oneshot::Sender<Answer>,
    ) -> Result<Admission> {
        let store = self.clone();
        self.run(move |db| {
            let live = Pending {
                cancelled,
                declined,
                scope,
                response,
            };
            if !live.is_live() {
                return Ok(Admission::Stale);
            }
            if live
                .declined
                .as_ref()
                .is_some_and(|declined| declined.load(Ordering::Acquire))
            {
                return Ok(Admission::Declined);
            }
            let tx = db.connection.transaction()?;
            let previous = tx
                .query_row(
                    "SELECT id FROM pending_credential_requests WHERE bot_id = ?1",
                    [event.bot.as_bytes()],
                    |row| row.get::<_, [u8; 16]>(0),
                )
                .optional()?
                .map(Uuid::from_bytes);
            if let Some(id) = previous {
                if db
                    .pending_credential_requests
                    .get(&id)
                    .is_some_and(Pending::is_live)
                {
                    return Ok(Admission::Busy);
                }
                // A confirmed Retry may reach the store before cancellation cleanup does.
                expire(&tx, id)?;
            }
            let inserted = tx.execute(
                "INSERT INTO pending_credential_requests (id, bot_id, request)
                 SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM bots WHERE id = ?2)",
                params![
                    event.id.as_bytes(),
                    event.bot.as_bytes(),
                    serde_json::to_string(&event.request)?
                ],
            )?;
            if inserted == 0 {
                return Ok(Admission::Stale);
            }
            append(&tx, &event)?;
            notifications::append_credential_request(&tx, event.bot, event.id)?;
            {
                let cancelled = live.cancelled.lock().expect("capture lock poisoned");
                if *cancelled || live.response.is_closed() {
                    return Ok(Admission::Stale);
                }
                tx.commit()?;
            }
            if let Some(id) = previous {
                db.pending_credential_requests.remove(&id);
            }
            db.pending_credential_requests.insert(event.id, live);
            store.events_changed();
            Ok(Admission::Started)
        })
        .await
    }

    pub(crate) async fn resolve_credential_request(
        &self,
        bot: Uuid,
        id: Uuid,
        device: Uuid,
        resolution: Resolution,
    ) -> Result<bool> {
        let store = self.clone();
        let submitted = Instant::now();
        self.run(move |db| {
            let Some(live) = db
                .pending_credential_requests
                .get(&id)
                .filter(|live| live.is_live())
            else {
                return Ok(false);
            };
            let tx = db.connection.transaction()?;
            let request: Option<String> = tx
                .query_row(
                    "SELECT request FROM pending_credential_requests WHERE id = ?1 AND bot_id = ?2
                 AND EXISTS (SELECT 1 FROM paired_devices WHERE id = ?3 AND revoked_at IS NULL)",
                    params![id.as_bytes(), bot.as_bytes(), device.as_bytes()],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(request) = request else {
                return Ok(false);
            };
            let request: Request = serde_json::from_str(&request)?;
            let mut ephemeral = None;
            let (answer, fulfillment) = match resolution {
                Resolution::Save {
                    persistence: Persistence::Vault,
                    name,
                    allowed_hosts,
                    fields,
                } => {
                    let (fulfilled, name) =
                        VaultStore::save_capture(&tx, &request, name, allowed_hosts, fields)?;
                    (
                        Answer::Fulfilled(fulfilled),
                        Some(FulfillmentMetadata::Vault { name }),
                    )
                }
                Resolution::Save {
                    persistence: Persistence::Ephemeral,
                    allowed_hosts,
                    fields,
                    ..
                } => {
                    let scope = live.scope.as_ref().ok_or(WriteError::Invalid(
                        "ephemeral_scope_unavailable",
                        "Start a new Turn to request a one-time credential.",
                    ))?;
                    let (capture, fulfilled) =
                        OneTimeCapture::prepare(&request, allowed_hosts, fields, submitted)?;
                    ephemeral = Some((scope, capture));
                    (
                        Answer::Fulfilled(fulfilled),
                        Some(FulfillmentMetadata::Ephemeral),
                    )
                }
                Resolution::Select { handle, revision } => {
                    let (fulfilled, name) =
                        VaultStore::select_capture(&tx, &request, &handle, revision)?;
                    (
                        Answer::Fulfilled(fulfilled),
                        Some(FulfillmentMetadata::Vault { name }),
                    )
                }
                Resolution::Decline => (Answer::Declined, None),
            };
            let status = if fulfillment.is_some() {
                Status::Fulfilled
            } else {
                Status::Declined
            };
            tx.execute(
                "DELETE FROM pending_credential_requests WHERE id = ?1",
                [id.as_bytes()],
            )?;
            append(
                &tx,
                &Event {
                    id,
                    bot,
                    status,
                    request,
                    fulfillment,
                },
            )?;
            // Lock order is database, capture, then ephemeral scope.
            let cancelled = Arc::clone(&live.cancelled);
            let cancelled = cancelled.lock().expect("capture lock poisoned");
            if *cancelled || live.response.is_closed() {
                return Ok(false);
            }
            if let Some((scope, capture)) = ephemeral {
                scope.publish(capture, || tx.commit())?;
            } else {
                tx.commit()?;
            }
            let live = db
                .pending_credential_requests
                .remove(&id)
                .expect("request is held by the database lock");
            if status == Status::Declined
                && let Some(declined) = live.declined
            {
                declined.store(true, Ordering::Release);
            }
            store.events_changed();
            let _ = live.response.send(answer);
            Ok(true)
        })
        .await
    }

    pub(crate) async fn cancel_credential_request(&self, id: Uuid) -> Result<()> {
        let cancelled = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let expired = expire(&tx, id)?;
                tx.commit()?;
                db.pending_credential_requests.remove(&id);
                Ok(expired)
            })
            .await?;
        if cancelled {
            self.events_changed();
        }
        Ok(())
    }
}
