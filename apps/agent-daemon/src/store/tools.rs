//! Conversation tool progress and one-use retry confirmations.

use anyhow::Result;
use rig_core::message::ToolFunction;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Store, events};
use crate::desktop_tools::Target;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolProgress {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) status: ToolStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) retry: Option<ToolOffer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retry_of: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolOffer {
    pub(crate) desktop: bool,
    pub(crate) outcome_unknown: bool,
}

/// The durable inputs contain no provider frames, approval tokens, or live session IDs.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct ToolInput {
    pub(crate) function: ToolFunction,
    pub(crate) destination: ToolDestination,
    pub(crate) source: Option<i64>,
    pub(crate) recall_through: Option<i64>,
    pub(crate) may_change_external_state: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) enum ToolDestination {
    Daemon,
    Desktop(Uuid),
}

impl ToolInput {
    pub(crate) fn offer(&self, potentially_started: bool) -> ToolOffer {
        ToolOffer {
            desktop: matches!(self.destination, ToolDestination::Desktop(_)),
            outcome_unknown: potentially_started && self.may_change_external_state,
        }
    }
}

pub(crate) struct ToolRetry {
    pub(crate) bot: Uuid,
    pub(crate) event: ToolProgress,
    pub(crate) input: ToolInput,
    pub(crate) desktop: Option<Target>,
}

pub(crate) enum ToolConfirmation {
    Accepted(Box<ToolRetry>),
    Unavailable,
    DesktopRequired,
}

pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS running_tools (
            id BLOB PRIMARY KEY NOT NULL,
            bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
            event_id INTEGER NOT NULL REFERENCES conversation_events(id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS tool_retry_inputs (
            id BLOB PRIMARY KEY NOT NULL,
            bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
            input TEXT NOT NULL,
            offer_event_id INTEGER REFERENCES conversation_events(id) ON DELETE CASCADE
         );",
    )?;
    let interrupted = db
        .prepare(
            "SELECT r.bot_id, e.data, retry.input
             FROM running_tools AS r JOIN conversation_events AS e ON r.event_id = e.id
             LEFT JOIN tool_retry_inputs AS retry ON retry.id = r.id
             ORDER BY r.event_id",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (bot, data, input) in interrupted {
        let bot = Uuid::from_slice(&bot)?;
        let mut event: ToolProgress = serde_json::from_str(&data)?;
        event.status = ToolStatus::Interrupted;
        if let Some(input) = input {
            event.reason = Some("The Agent Daemon restarted during this call.".to_owned());
            event.retry = Some(serde_json::from_str::<ToolInput>(&input)?.offer(true));
        }
        append_outcome(db, bot, &event)?;
    }
    db.execute("DELETE FROM running_tools", [])?;
    Ok(())
}

fn append_running(
    tx: &Transaction<'_>,
    bot: Uuid,
    event: &ToolProgress,
    input: Option<&ToolInput>,
) -> Result<()> {
    let saved = events::append(tx, bot, "tool", serde_json::to_string(event)?)?;
    tx.execute(
        "INSERT INTO running_tools (id, bot_id, event_id) VALUES (?1, ?2, ?3)",
        params![event.id.as_bytes(), bot.as_bytes(), saved.id],
    )?;
    if let Some(input) = input {
        tx.execute(
            "INSERT INTO tool_retry_inputs (id, bot_id, input) VALUES (?1, ?2, ?3)",
            params![
                event.id.as_bytes(),
                bot.as_bytes(),
                serde_json::to_string(input)?
            ],
        )?;
    }
    Ok(())
}

fn append_outcome(db: &Connection, bot: Uuid, event: &ToolProgress) -> Result<()> {
    let saved = events::append(db, bot, "tool", serde_json::to_string(event)?)?;
    if event.retry.is_some() {
        db.execute(
            "UPDATE tool_retry_inputs SET offer_event_id = ?2 WHERE id = ?1",
            params![event.id.as_bytes(), saved.id],
        )?;
    } else {
        db.execute(
            "DELETE FROM tool_retry_inputs WHERE id = ?1",
            [event.id.as_bytes()],
        )?;
    }
    Ok(())
}

impl Store {
    pub(crate) async fn record_tool(
        &self,
        bot: Uuid,
        event: ToolProgress,
        input: Option<ToolInput>,
    ) -> Result<bool> {
        let changed = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                if matches!(event.status, ToolStatus::Running) {
                    let exists = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM bots WHERE id = ?1)",
                        [bot.as_bytes()],
                        |row| row.get::<_, bool>(0),
                    )?;
                    if !exists {
                        return Ok(false);
                    }
                    append_running(&tx, bot, &event, input.as_ref())?;
                } else {
                    let removed = tx.execute(
                        "DELETE FROM running_tools WHERE id = ?1 AND bot_id = ?2",
                        params![event.id.as_bytes(), bot.as_bytes()],
                    )?;
                    if removed == 0 {
                        return Ok(false);
                    }
                    append_outcome(&tx, bot, &event)?;
                }
                tx.commit()?;
                Ok(true)
            })
            .await?;
        if changed {
            self.events_changed();
        }
        Ok(changed)
    }

    pub(crate) async fn confirm_tool_retry(
        &self,
        bot: Uuid,
        call: Uuid,
        desktop: Option<Target>,
    ) -> Result<ToolConfirmation> {
        let confirmation = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some((input, offer)) = tx
                    .query_row(
                        "SELECT retry.input, e.data FROM tool_retry_inputs AS retry
                 JOIN conversation_events AS e ON e.id = retry.offer_event_id
                 WHERE retry.id = ?1 AND retry.bot_id = ?2",
                        params![call.as_bytes(), bot.as_bytes()],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()?
                else {
                    return Ok(ToolConfirmation::Unavailable);
                };
                let input: ToolInput = serde_json::from_str(&input)?;
                let desktop = match (&input.destination, desktop) {
                    (ToolDestination::Daemon, _) => None,
                    (
                        ToolDestination::Desktop(original),
                        Some(target @ Target::Connected { device, .. }),
                    ) if *original == device => Some(target),
                    _ => return Ok(ToolConfirmation::DesktopRequired),
                };
                let mut offer: ToolProgress = serde_json::from_str(&offer)?;
                offer.retry = None;
                append_outcome(&tx, bot, &offer)?;
                let event = ToolProgress {
                    id: Uuid::new_v4(),
                    name: offer.name,
                    status: ToolStatus::Running,
                    reason: None,
                    retry: None,
                    retry_of: Some(call),
                };
                // The confirmation and the new attempt commit together. A daemon that exits
                // before delivering the call reports interruption instead of replaying it.
                append_running(&tx, bot, &event, Some(&input))?;
                tx.commit()?;
                Ok(ToolConfirmation::Accepted(Box::new(ToolRetry {
                    bot,
                    event,
                    input,
                    desktop,
                })))
            })
            .await?;
        if matches!(confirmation, ToolConfirmation::Accepted(_)) {
            self.events_changed();
        }
        Ok(confirmation)
    }
}
