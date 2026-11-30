//! A paginated projection of the daemon's committed Message History.

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Serialize;
use uuid::Uuid;

use super::{Message, Store};
use crate::attachments;

/// A committed message and the Bot that owns its Conversation.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SharedMessage {
    pub(crate) bot_id: Uuid,
    pub(crate) message: Message,
}

impl Store {
    /// Capture the last allocated message ID before replaying a connection's backlog.
    pub(crate) async fn message_history_through(&self) -> Result<i64> {
        self.run(|db| {
            Ok(db.connection.query_row(
                "SELECT high_water FROM message_order WHERE one = 1",
                [],
                |row| row.get(0),
            )?)
        })
        .await
    }

    /// Read one page of committed messages for all Bots in commit order.
    pub(crate) async fn shared_messages_after(
        &self,
        after: i64,
        through: i64,
    ) -> Result<Vec<SharedMessage>> {
        self.run(move |db| Ok(read_page(&db.connection, after, through)?))
            .await
    }
}

fn read_page(db: &Connection, after: i64, through: i64) -> rusqlite::Result<Vec<SharedMessage>> {
    let mut select = db.prepare_cached(
        "SELECT id, bot_id, role, text FROM messages
         WHERE id > ?1 AND id <= ?2 ORDER BY id LIMIT 128",
    )?;
    let mut entries = select
        .query_map(params![after, through], |row| {
            Ok(SharedMessage {
                bot_id: Uuid::from_bytes(row.get(1)?),
                message: Message {
                    id: row.get(0)?,
                    role: row.get(2)?,
                    text: row.get(3)?,
                    attachments: Vec::new(),
                },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(last) = entries.last() {
        attachments::visit_message_range(db, after, last.message.id, |id, attachment| {
            if let Ok(index) = entries.binary_search_by_key(&id, |entry| entry.message.id) {
                entries[index].message.attachments.push(attachment);
            }
        })?;
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use serde_json::{json, to_value};
    use uuid::Uuid;

    use super::read_page;
    use crate::attachments::{self, Metadata, Stored};
    use crate::store::{ReplyOrigin, Role, Store, insert_message, insert_reply};

    #[test]
    fn committed_history_replays_across_bots_and_resumes_after_the_cursor() {
        let db = Connection::open_in_memory().unwrap();
        Store::initialize(&db).unwrap();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        for (id, name) in [(first, "First"), (second, "Second")] {
            db.execute(
                "INSERT INTO bots (id, name) VALUES (?1, ?2)",
                (id.as_bytes(), name),
            )
            .unwrap();
        }
        let user_id = insert_message(&db, first, Role::User, "Please check the draft.").unwrap();
        let attachment = Uuid::new_v4();
        attachments::insert(
            &db,
            &Stored {
                metadata: Metadata {
                    id: attachment,
                    name: "draft.txt".into(),
                    media_type: "text/plain".into(),
                    available: true,
                },
                content: Some(b"Draft content".to_vec()),
            },
        )
        .unwrap();
        attachments::associate(&db, user_id, 0, attachment).unwrap();
        let (_, report_id) = insert_reply(
            &db,
            second,
            "A new finding.".into(),
            ReplyOrigin::ScheduledTask,
        )
        .unwrap();
        let (_, reply_id) = insert_reply(
            &db,
            first,
            "The draft reads well.".into(),
            ReplyOrigin::Chat,
        )
        .unwrap();

        let replay = read_page(&db, 0, report_id).unwrap();
        assert_eq!(
            to_value(replay).unwrap(),
            json!([
                { "botId": first, "message": {
                    "id": user_id, "role": "user", "text": "Please check the draft.",
                    "attachments": [{ "id": attachment, "name": "draft.txt", "mediaType": "text/plain", "available": true }],
                } },
                { "botId": second, "message": { "id": report_id, "role": "assistant", "text": "A new finding." } },
            ])
        );

        let subsequent = read_page(&db, report_id, i64::MAX).unwrap();
        assert_eq!(
            to_value(subsequent).unwrap(),
            json!([
                { "botId": first, "message": { "id": reply_id, "role": "assistant", "text": "The draft reads well." } },
            ])
        );
    }
}
