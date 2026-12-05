//! Ordered Conversation events in the same database as Message History.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Serialize;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use super::Store;

pub(crate) struct ConversationEvent {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) data: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReplyFragment {
    pub(crate) turn_id: Uuid,
    pub(crate) text: String,
}

/// The running replies at subscription time and the fragments published after that point.
#[derive(Debug)]
pub(crate) struct FragmentSubscription {
    pub(crate) provisional: Vec<ReplyFragment>,
    pub(crate) fragments: broadcast::Receiver<ReplyFragment>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TurnEvent<T> {
    pub(crate) turn_id: Uuid,
    #[serde(flatten)]
    pub(crate) data: T,
}

// A slow subscriber can miss fragments while the durable reply remains available.
const FRAGMENT_BUFFER: usize = 128;
const DELTA_REMOVAL_VERSION: i64 = 1;

pub(super) struct LiveReplies {
    bots: Mutex<HashMap<Uuid, BotReplies>>,
}

#[derive(Default)]
struct BotReplies {
    provisional: Vec<ReplyFragment>,
    fragments: Option<broadcast::Sender<ReplyFragment>>,
}

impl LiveReplies {
    pub(super) fn load(db: &Connection) -> rusqlite::Result<Self> {
        let mut select = db.prepare("SELECT id FROM bots")?;
        let bots = select
            .query_map([], |row| {
                Ok((Uuid::from_bytes(row.get(0)?), BotReplies::default()))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            bots: Mutex::new(bots),
        })
    }

    pub(super) fn register_bot(&self, bot: Uuid) {
        self.bots
            .lock()
            .expect("live replies lock poisoned")
            .insert(bot, BotReplies::default());
    }

    pub(super) fn provisional(&self, bot: Uuid) -> Vec<ReplyFragment> {
        self.bots
            .lock()
            .expect("live replies lock poisoned")
            .get(&bot)
            .map_or_else(Vec::new, |replies| replies.provisional.clone())
    }

    pub(super) fn settle<T>(&self, bot: Uuid, turn_id: Uuid, result: &Result<T>) {
        if let Some(replies) = self
            .bots
            .lock()
            .expect("live replies lock poisoned")
            .get_mut(&bot)
        {
            replies.provisional.retain(|reply| reply.turn_id != turn_id);
            if result.is_err() {
                // Without a durable terminal event, subscribers need a fresh snapshot.
                replies.fragments = None;
            }
        }
    }

    pub(super) fn discard_bot(&self, bot: Uuid) {
        self.bots
            .lock()
            .expect("live replies lock poisoned")
            .remove(&bot);
    }
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS conversation_events (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             name TEXT NOT NULL,
             data TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS conversation_events_by_bot ON conversation_events(bot_id, id);
         CREATE INDEX IF NOT EXISTS conversation_live_events ON conversation_events(id)
             WHERE name IN ('device_notification', 'credential_request');
         DROP INDEX IF EXISTS conversation_device_notifications;",
    )
}

pub(super) fn remove_legacy_deltas(db: &Connection) -> rusqlite::Result<()> {
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version < DELTA_REMOVAL_VERSION {
        db.execute("DELETE FROM conversation_events WHERE name = 'delta'", [])?;
        db.pragma_update(None, "user_version", DELTA_REMOVAL_VERSION)?;
    }
    Ok(())
}

fn bot_exists(db: &Connection, bot: Uuid) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (SELECT 1 FROM bots WHERE id = ?1)",
        [bot.as_bytes()],
        |row| row.get(0),
    )
}

pub(super) fn append(
    db: &Connection,
    bot: Uuid,
    name: &str,
    data: String,
) -> Result<ConversationEvent> {
    let id = db.query_row(
        "INSERT INTO conversation_events (bot_id, name, data) VALUES (?1, ?2, ?3) RETURNING id",
        params![bot.as_bytes(), name, data],
        |row| row.get(0),
    )?;
    Ok(ConversationEvent {
        id,
        name: name.to_owned(),
        data,
    })
}

impl Store {
    pub(crate) fn watch_events(&self) -> watch::Receiver<u64> {
        self.2.subscribe()
    }

    pub(super) fn events_changed(&self) {
        self.2.send_modify(|_| {});
    }

    pub(crate) async fn bot_exists(&self, bot: Uuid) -> Result<bool> {
        self.run(move |db| Ok(bot_exists(&db.connection, bot)?))
            .await
    }

    /// Capture provisional text and subscribe to later fragments under the same lock.
    pub(crate) fn subscribe_fragments(&self, bot: Uuid) -> Option<FragmentSubscription> {
        let mut bots = self.3.bots.lock().expect("live replies lock poisoned");
        let replies = bots.get_mut(&bot)?;
        Some(FragmentSubscription {
            provisional: replies.provisional.clone(),
            fragments: replies
                .fragments
                .get_or_insert_with(|| broadcast::Sender::new(FRAGMENT_BUFFER))
                .subscribe(),
        })
    }

    /// Append provisional text and fan out a fragment with only the in-memory lock.
    pub(crate) fn publish_fragment(&self, bot: Uuid, fragment: ReplyFragment) {
        let mut live = self.3.bots.lock().expect("live replies lock poisoned");
        let Some(replies) = live.get_mut(&bot) else {
            return;
        };
        if let Some(reply) = replies
            .provisional
            .iter_mut()
            .find(|reply| reply.turn_id == fragment.turn_id)
        {
            reply.text.push_str(&fragment.text);
        } else {
            replies.provisional.push(fragment.clone());
        }
        if let Some(sender) = &replies.fragments {
            let _ = sender.send(fragment);
        }
    }

    /// Clear provisional text for a Turn that settled without a reply or work to report.
    pub(crate) async fn settle_provisional(&self, bot: Uuid, turn_id: Uuid) -> Result<()> {
        self.run_turn_settlement(bot, turn_id, move |db| {
            let data = serde_json::json!({ "turnId": turn_id }).to_string();
            append(&db.connection, bot, "settled", data)?;
            Ok(())
        })
        .await?;
        self.events_changed();
        Ok(())
    }

    pub(crate) async fn events_after(
        &self,
        bot: Uuid,
        after: i64,
    ) -> Result<Vec<ConversationEvent>> {
        self.run(move |db| {
            let mut select = db.connection.prepare_cached(
                "SELECT id, name, data FROM conversation_events
                 WHERE bot_id = ?1 AND id > ?2 AND name != ?3 ORDER BY id LIMIT 128",
            )?;
            Ok(select
                .query_map(
                    params![bot.as_bytes(), after, super::notifications::EVENT],
                    |row| {
                        Ok(ConversationEvent {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            data: row.get(2)?,
                        })
                    },
                )?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub(crate) async fn record_event(
        &self,
        bot: Uuid,
        name: &'static str,
        data: impl Serialize,
    ) -> Result<ConversationEvent> {
        let data = serde_json::to_string(&data)?;
        let event = self
            .run(move |db| append(&db.connection, bot, name, data))
            .await?;
        self.events_changed();
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn late_fragments_do_not_recreate_reply_state_for_a_deleted_bot() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Streamer".into()).await.unwrap().id;
        drop(store);

        let store = Store::open(database.path()).unwrap();
        let fragment = ReplyFragment {
            turn_id: Uuid::new_v4(),
            text: "Partial reply".into(),
        };
        store.publish_fragment(bot, fragment.clone());
        assert_eq!(store.3.provisional(bot)[0].text, fragment.text);
        assert!(store.delete_bot(bot).await.unwrap());

        store.publish_fragment(bot, fragment);
        assert!(!store.3.bots.lock().unwrap().contains_key(&bot));
    }
}
