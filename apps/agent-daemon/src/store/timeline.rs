//! Durable Conversation activity ordered by daemon-wide position.

use std::num::NonZeroUsize;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use super::{Bot, Message, ReplyFragment, Store, events::LiveReplies, restore_conversation};
use crate::cards::{CardPart, CardResponse};

// The initial snapshot size is also the maximum number of items per page.
const PAGE_SIZE: usize = 30;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConversationTimelinePage {
    items: Vec<Item>,
    has_earlier: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConversationSnapshot {
    bot: Bot,
    #[serde(flatten)]
    page: ConversationTimelinePage,
    unsettled: Vec<Item>,
    work: Vec<Work>,
    provisional: Vec<ReplyFragment>,
    cursor: String,
}

#[cfg(test)]
impl ConversationSnapshot {
    pub(super) fn tools(&self) -> impl Iterator<Item = &super::ToolProgress> {
        self.page
            .items
            .iter()
            .chain(&self.unsettled)
            .filter_map(|item| match &item.content {
                Content::Tool { tool } => Some(tool),
                _ => None,
            })
    }

    pub(super) fn into_conversation(self) -> super::Conversation {
        super::Conversation {
            bot: self.bot,
            messages: self
                .page
                .items
                .into_iter()
                .filter_map(|item| match item.content {
                    Content::Message { message, .. } => Some(message),
                    _ => None,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
struct Item {
    #[serde(serialize_with = "serialize_position")]
    position: i64,
    settled: bool,
    #[serde(flatten)]
    content: Content,
}

fn serialize_position<S: Serializer>(position: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(position)
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum Content {
    Message {
        message: Message,
        #[serde(skip_serializing_if = "Option::is_none")]
        work: Option<Work>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        card_states: Vec<CardState>,
    },
    Approval {
        approval: crate::approvals::Event,
    },
    CredentialRequest {
        credential_request: crate::credential_requests::Event,
    },
    Tool {
        tool: super::ToolProgress,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Work {
    message_id: i64,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CardState {
    card_id: Uuid,
    outcome: CardOutcome,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum CardOutcome {
    Closed(CardResponse),
    Status(&'static str),
}

pub(super) fn initialize(db: &Connection) -> Result<()> {
    if table_exists(db, "conversation_timeline")? {
        return Ok(());
    }
    // AUTOINCREMENT persists the daemon-wide high-water mark even after deletion.
    db.execute_batch(
        "CREATE TABLE conversation_timeline (
             position INTEGER PRIMARY KEY AUTOINCREMENT,
             bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             kind TEXT NOT NULL CHECK (kind IN ('message', 'approval', 'credential_request', 'tool')),
             message_id INTEGER UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
             item_id TEXT,
             data TEXT,
             settled INTEGER NOT NULL CHECK (settled IN (0, 1)),
             UNIQUE (bot_id, kind, item_id),
             CHECK ((kind = 'message' AND message_id IS NOT NULL AND item_id IS NULL AND data IS NULL)
                 OR (kind != 'message' AND message_id IS NULL AND item_id IS NOT NULL AND data IS NOT NULL))
         );
         CREATE INDEX conversation_timeline_by_bot ON conversation_timeline(bot_id, position);
         CREATE INDEX conversation_timeline_unsettled ON conversation_timeline(bot_id, position)
             WHERE settled = 0;",
    )?;
    backfill(db)?;
    Ok(())
}

pub(super) fn table_exists(db: &Connection, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )
}

fn backfill(db: &Connection) -> Result<()> {
    // A message without events goes before the next message with a known event,
    // or after the known events if no later message has an event for this Bot.
    let mut select = db.prepare(
        "WITH message_events AS (
             SELECT bot_id, CASE name WHEN 'work' THEN json_extract(data, '$.messageId')
                                 ELSE json_extract(data, '$.id') END AS message_id,
                    min(id) AS first_event
             FROM conversation_events WHERE name IN ('message', 'committed', 'work')
             GROUP BY bot_id, message_id
         ), message_items AS (
             SELECT m.bot_id, m.id, e.first_event,
                    min(e.first_event) OVER (
                        PARTITION BY m.bot_id ORDER BY m.id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING
                    ) AS next_event
             FROM conversation_messages m LEFT JOIN message_events e
               ON e.bot_id = m.bot_id AND e.message_id = m.id
         ), activity AS (
             SELECT bot_id, name, data,
                    min(id) OVER (PARTITION BY bot_id, name, json_extract(data, '$.id')) AS first_event,
                    row_number() OVER (PARTITION BY bot_id, name, json_extract(data, '$.id') ORDER BY id DESC) AS latest
             FROM conversation_events
             WHERE name IN ('approval', 'credential_request', 'tool') AND json_type(data, '$.id') = 'text'
         )
         SELECT bot_id, 'message' AS kind, id AS message_id, NULL AS data,
                coalesce(first_event, next_event) AS event_order, first_event IS NOT NULL AS has_event
         FROM message_items
         UNION ALL
         SELECT bot_id, name, NULL, data, first_event, 1 FROM activity WHERE latest = 1
         ORDER BY event_order NULLS LAST, has_event, message_id",
    )?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let bot = Uuid::from_bytes(row.get(0)?);
        let kind = row.get_ref(1)?.as_str()?;
        let data = row.get_ref(3)?.as_str_or_null()?;
        match kind {
            "message" => {
                let id = row.get(2)?;
                let (work_settled, has_later_input, cards): (bool, bool, Option<Vec<CardPart>>) =
                    db.query_row(
                        "SELECT NOT EXISTS (
                         SELECT 1 FROM conversation_work WHERE message_id = ?1 AND
                             status IN ('queued', 'running', 'waiting', 'interrupted')
                     ), EXISTS (
                         SELECT 1 FROM messages WHERE bot_id = ?2 AND id > ?1 AND role = 0
                     ), (SELECT cards FROM message_cards WHERE message_id = ?1)",
                        params![id, bot.as_bytes()],
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                super::card_responses::read_cards(row, 2, id)?,
                            ))
                        },
                    )?;
                let pending_card = !has_later_input
                    && cards.is_some_and(|cards| cards.iter().any(CardPart::is_interactive));
                insert_message(db, bot, id, work_settled && !pending_card)?;
            }
            "approval" => {
                save_approval(
                    db,
                    &serde_json::from_str(data.context("missing approval payload")?)?,
                )?;
            }
            "credential_request" => {
                save_credential_request(
                    db,
                    &serde_json::from_str(data.context("missing Credential Request payload")?)?,
                )?;
            }
            "tool" => {
                save_tool(
                    db,
                    bot,
                    &serde_json::from_str(data.context("missing tool payload")?)?,
                )?;
            }
            _ => unreachable!("unexpected legacy timeline item kind {kind}"),
        }
    }
    Ok(())
}

pub(super) fn insert_message(
    db: &Connection,
    bot: Uuid,
    message: i64,
    settled: bool,
) -> rusqlite::Result<i64> {
    db.prepare_cached(
        "INSERT INTO conversation_timeline (bot_id, kind, message_id, settled)
         VALUES (?1, 'message', ?2, ?3) RETURNING position",
    )?
    .query_row(params![bot.as_bytes(), message, settled], |row| row.get(0))
}

fn has_unsupported_catalog(card: &CardPart) -> bool {
    matches!(card, CardPart::BotCard { catalog_version, .. } if *catalog_version != crate::cards::catalog_version())
}

/// Close pending items with unsupported or unreadable Bot Cards.
pub(super) fn skip_unsupported_catalog_cards(db: &mut Connection) -> Result<()> {
    let tx = db.transaction()?;
    let pending = tx
        .prepare(
            "SELECT t.bot_id, t.position, c.message_id, c.cards FROM conversation_timeline t
             JOIN message_cards c ON c.message_id = t.message_id
             WHERE t.kind = 'message' AND t.settled = 0 ORDER BY t.position",
        )?
        .query_map([], |row| {
            let bot = Uuid::from_bytes(row.get(0)?);
            let position = row.get(1)?;
            let cards = super::card_responses::read_cards(row, 3, row.get(2)?)?;
            Ok((bot, position, cards))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (bot, position, cards) in pending {
        // The unsettled item records whether the original catalog offered a response.
        if cards.is_none_or(|cards| cards.iter().any(has_unsupported_catalog)) {
            close_cards(&tx, bot, Some(position))?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn close_cards(db: &Connection, bot: Uuid, position: Option<i64>) -> Result<()> {
    // Read the outcomes after associating any new Card Response with its message.
    let mut positions = db
        .prepare_cached(
            "UPDATE conversation_timeline SET settled = 1
         WHERE bot_id = ?1 AND settled = 0 AND kind = 'message'
             AND (?2 IS NULL OR position = ?2)
             AND EXISTS (SELECT 1 FROM messages WHERE id = message_id AND role = 1)
         RETURNING position",
        )?
        .query_map(params![bot.as_bytes(), position], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    positions.sort_unstable();
    for position in positions {
        publish_item(db, bot, position, true)?;
    }
    Ok(())
}

pub(super) fn update_work(db: &Connection, message: i64, status: &str) -> rusqlite::Result<i64> {
    db.prepare_cached(
        "UPDATE conversation_timeline SET settled = ?2 WHERE message_id = ?1 RETURNING position",
    )?
    .query_row(params![message, !non_terminal(status)], |row| row.get(0))
}

/// Append the same item a snapshot would read, inside the mutation's transaction.
pub(super) fn publish_item(
    db: &Connection,
    bot: Uuid,
    position: i64,
    configured: bool,
) -> Result<()> {
    let item = read_item(db, position, configured)?;
    super::events::append(db, bot, "item", serde_json::to_string(&item)?)?;
    Ok(())
}

fn non_terminal(status: &str) -> bool {
    // Retrying interrupted work changes the state of the original message.
    matches!(status, "queued" | "running" | "waiting" | "interrupted")
}

pub(super) fn save_approval(db: &Connection, event: &crate::approvals::Event) -> Result<i64> {
    save_activity(
        db,
        event.bot,
        "approval",
        event.id,
        event,
        !matches!(event.status, crate::approvals::Status::Pending),
    )
}

pub(super) fn save_credential_request(
    db: &Connection,
    event: &crate::credential_requests::Event,
) -> Result<i64> {
    save_activity(
        db,
        event.bot,
        "credential_request",
        event.id,
        event,
        event.status != crate::credential_requests::Status::Pending,
    )
}

pub(super) fn save_tool(db: &Connection, bot: Uuid, tool: &super::ToolProgress) -> Result<i64> {
    save_activity(
        db,
        bot,
        "tool",
        tool.id,
        tool,
        !matches!(tool.status, super::ToolStatus::Running),
    )
}

fn save_activity(
    db: &Connection,
    bot: Uuid,
    kind: &str,
    id: Uuid,
    data: &impl Serialize,
    settled: bool,
) -> Result<i64> {
    let id = id.to_string();
    let data = serde_json::to_string(data)?;
    // UPDATE first: an AUTOINCREMENT UPSERT would advance the high-water mark
    // even when updating an existing item's state.
    let updated = db
        .prepare_cached(
            "UPDATE conversation_timeline SET data = ?4, settled = ?5
         WHERE bot_id = ?1 AND kind = ?2 AND item_id = ?3 RETURNING position",
        )?
        .query_row(params![bot.as_bytes(), kind, id, data, settled], |row| {
            row.get(0)
        })
        .optional()?;
    match updated {
        Some(position) => Ok(position),
        None => Ok(db
            .prepare_cached(
                "INSERT INTO conversation_timeline (bot_id, kind, item_id, data, settled)
             VALUES (?1, ?2, ?3, ?4, ?5) RETURNING position",
            )?
            .query_row(params![bot.as_bytes(), kind, id, data, settled], |row| {
                row.get(0)
            })?),
    }
}

impl Store {
    pub(crate) async fn conversation_snapshot(
        &self,
        bot: Uuid,
    ) -> Result<Option<ConversationSnapshot>> {
        let live = self.3.clone();
        self.run(move |db| {
            load(
                &db.connection,
                bot,
                db.settings.connection().is_some(),
                &live,
            )
        })
        .await
    }

    /// Read a bounded page strictly before a Conversation Timeline position.
    pub(crate) async fn conversation_timeline_page(
        &self,
        bot: Uuid,
        before: i64,
        limit: NonZeroUsize,
    ) -> Result<Option<ConversationTimelinePage>> {
        self.run(move |db| {
            if restore_conversation(&db.connection, bot)?.is_none() {
                return Ok(None);
            }
            let configured = db.settings.connection().is_some();
            let limit = limit.get().min(PAGE_SIZE);
            let page = read_page(
                &db.connection,
                bot,
                before.saturating_sub(1),
                limit,
                configured,
            )?;
            Ok(Some(page))
        })
        .await
    }
}

fn read_page(
    db: &Connection,
    bot: Uuid,
    through: i64,
    limit: usize,
    configured: bool,
) -> Result<ConversationTimelinePage> {
    let mut select = db.prepare_cached(
        "SELECT position FROM conversation_timeline WHERE bot_id = ?1 AND position <= ?2
         ORDER BY position DESC LIMIT ?3",
    )?;
    let mut positions = select
        .query_map(params![bot.as_bytes(), through, limit + 1], |row| {
            row.get(0)
        })?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    let has_earlier = positions.len() > limit;
    positions.truncate(limit);
    let items = positions
        .into_iter()
        .rev()
        .map(|position| read_item(db, position, configured))
        .collect::<Result<Vec<_>>>()?;
    Ok(ConversationTimelinePage { items, has_earlier })
}

fn load(
    db: &Connection,
    id: Uuid,
    configured: bool,
    live: &LiveReplies,
) -> Result<Option<ConversationSnapshot>> {
    let Some(restored) = restore_conversation(db, id)? else {
        return Ok(None);
    };
    let page = read_page(db, id, i64::MAX, PAGE_SIZE, configured)?;
    let unsettled = if let Some(item) = page.items.first().filter(|_| page.has_earlier) {
        db.prepare_cached(
            "SELECT position FROM conversation_timeline WHERE bot_id = ?1 AND settled = 0 AND position < ?2 ORDER BY position",
        )?.query_map(params![id.as_bytes(), item.position], |row| row.get(0))?
            .map(|position| read_item(db, position?, configured)).collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let work = unsettled
        .iter()
        .chain(&page.items)
        .filter_map(|item| match &item.content {
            Content::Message {
                work: Some(work), ..
            } if non_terminal(&work.status) => Some(work.clone()),
            _ => None,
        })
        .collect();
    let cursor: i64 = db
        .prepare_cached("SELECT coalesce(max(id), 0) FROM conversation_events WHERE bot_id = ?1")?
        .query_row([id.as_bytes()], |row| row.get(0))?;
    Ok(Some(ConversationSnapshot {
        bot: restored.bot,
        page,
        unsettled,
        work,
        provisional: live.provisional(id),
        cursor: cursor.to_string(),
    }))
}

fn read_item(db: &Connection, position: i64, configured: bool) -> Result<Item> {
    let (kind, message_id, data, settled): (String, Option<i64>, Option<String>, bool) = db
        .prepare_cached(
            "SELECT kind, message_id, data, settled FROM conversation_timeline WHERE position = ?1",
        )?
        .query_row([position], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    let content = match (kind.as_str(), message_id, data.as_deref()) {
        ("message", Some(id), _) => read_message(db, id, settled, configured)?,
        ("approval", _, Some(data)) => Content::Approval {
            approval: serde_json::from_str(data)?,
        },
        ("credential_request", _, Some(data)) => Content::CredentialRequest {
            credential_request: serde_json::from_str(data)?,
        },
        ("tool", _, Some(data)) => Content::Tool {
            tool: serde_json::from_str(data)?,
        },
        _ => anyhow::bail!("invalid Conversation Timeline item at position {position}"),
    };
    Ok(Item {
        position,
        settled,
        content,
    })
}

fn read_message(db: &Connection, id: i64, settled: bool, configured: bool) -> Result<Content> {
    let (mut message, status): (_, Option<String>) = db.prepare_cached(&format!(
        "SELECT {}, w.status FROM messages m LEFT JOIN conversation_work w ON w.message_id = m.id WHERE m.id = ?1",
        Message::COLUMNS,
    ))?.query_row([id], |row| Ok((Message::read(row)?, row.get(5)?)))?;
    Message::load_attachments(db, None, id, std::iter::once(&mut message))?;
    let work = status.map(|status| Work {
        message_id: id,
        reason: (status == "queued" && !configured).then_some("provider_unconfigured"),
        status,
    });
    let mut response = if settled
        && message
            .cards
            .iter()
            .any(|card| has_unsupported_catalog(card) || card.is_interactive())
    {
        db.prepare_cached(
            "SELECT r.response FROM messages next LEFT JOIN card_responses r ON r.message_id = next.id
             WHERE next.bot_id = (SELECT bot_id FROM messages WHERE id = ?1)
               AND next.id > ?1 AND next.role = 0 ORDER BY next.id LIMIT 1",
        )?.query_row([id], |row| super::card_responses::read_json::<CardResponse>(row, 0)).optional()?.flatten()
    } else {
        None
    };
    let mut card_states = Vec::new();
    for card in &message.cards {
        let card_id = card.id();
        let outcome = match response
            .take_if(|response| response.card.message_id == id && response.card.card_id == card_id)
        {
            Some(response) => CardOutcome::Closed(response),
            None if !card.is_interactive() => continue,
            None if settled => CardOutcome::Status("skipped"),
            None => CardOutcome::Status("pending"),
        };
        card_states.push(CardState { card_id, outcome });
    }
    Ok(Content::Message {
        message,
        work,
        card_states,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{
        History, Reply, ReplyOrigin, ReplyParts, Role, Store, ToolConfirmation, events,
        settle_reply,
    };
    use crate::approvals::{Event as Approval, Status};
    use crate::desktop_tools::Desktops;
    use rusqlite::{Connection, params};
    use serde_json::json;
    use std::num::NonZeroUsize;
    use uuid::Uuid;

    #[tokio::test]
    async fn migration_keeps_first_positions_and_last_outcomes() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let db = Connection::open(file.path())?;
        let bot = Uuid::new_v4();
        let tool = Uuid::new_v4();
        let request = Uuid::new_v4();
        db.execute_batch(
            "CREATE TABLE bots (id BLOB PRIMARY KEY, name TEXT NOT NULL, duties TEXT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, bot_id BLOB NOT NULL, role INTEGER NOT NULL, text TEXT NOT NULL);
             CREATE TABLE memory_reports (message_id INTEGER PRIMARY KEY, sender TEXT NOT NULL, request TEXT NOT NULL);",
        )?;
        events::initialize(&db)?;
        db.execute_batch(
            "CREATE TABLE running_tools (id BLOB PRIMARY KEY, bot_id BLOB, event_id INTEGER REFERENCES conversation_events(id));
             CREATE TABLE tool_retry_inputs (id BLOB PRIMARY KEY, bot_id BLOB, input TEXT, offer_event_id INTEGER REFERENCES conversation_events(id));",
        )?;
        db.execute(
            "INSERT INTO bots VALUES (?1, 'Test', NULL)",
            [bot.as_bytes()],
        )?;
        db.execute("INSERT INTO messages VALUES (1, ?1, 0, 'Old'), (2, ?1, 1, 'New'), (3, ?1, 1, 'Internal')", [bot.as_bytes()])?;
        db.execute(
            "INSERT INTO memory_reports VALUES (3, 'delegate', 'request')",
            [],
        )?;
        let tool_event = |status| json!({"id": tool, "name": "read", "status": status}).to_string();
        events::append(&db, bot, "tool", tool_event("running"))?;
        let mut credential = json!({"id": request, "bot": bot, "status": "pending", "kind": "api_token", "persistence": "ephemeral", "label": "Token", "reason": "Connect", "fields": []});
        events::append(&db, bot, "credential_request", credential.to_string())?;
        events::append(&db, bot, "committed", json!({"id": 2}).to_string())?;
        let failure = events::append(&db, bot, "tool", json!({
            "id": tool, "name": "read", "status": "failed", "retry": {"desktop": false, "outcomeUnknown": false}
        }).to_string())?;
        let input = json!({
            "function": {"name": "read", "arguments": {"path": "draft.txt"}}, "destination": "Daemon",
            "source": null, "recall_through": null, "may_change_external_state": false,
        }).to_string();
        db.execute(
            "INSERT INTO tool_retry_inputs VALUES (?1, ?2, ?3, ?4)",
            params![tool.as_bytes(), bot.as_bytes(), input, failure.id],
        )?;
        credential["status"] = json!("fulfilled");
        credential["fulfillment"] =
            json!({"persistence": "ephemeral", "fields": {"token": "do-not-copy"}});
        let last = events::append(&db, bot, "credential_request", credential.to_string())?;
        drop(db);

        let store = Store::open(file.path())?;
        let snapshot = serde_json::to_value(store.conversation_snapshot(bot).await?)?;
        let items = snapshot["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["tool"]["status"], "failed");
        assert_eq!(items[0]["settled"], true);
        assert_eq!(items[1]["credentialRequest"]["status"], "fulfilled");
        assert_eq!(
            items[1]["credentialRequest"]["fulfillment"],
            json!({"persistence": "ephemeral"})
        );
        assert_eq!(items[2]["message"]["text"], "Old");
        assert_eq!(items[3]["message"]["text"], "New");
        assert_eq!(snapshot["cursor"], last.id.to_string());
        drop(store);

        let store = Store::open(file.path())?;
        assert_eq!(
            serde_json::to_value(store.conversation_snapshot(bot).await?)?,
            snapshot
        );
        let desktops = Desktops::new(store.clone());
        let confirmed = store
            .confirm_tool_retry(bot, tool, None, desktops.clone(), History::Live)
            .await?;
        let ToolConfirmation::Accepted(retry) = confirmed else {
            panic!("the migrated tool offer must be usable");
        };
        assert_eq!(retry.event.retry_of, Some(tool));
        assert!(matches!(
            store
                .confirm_tool_retry(bot, tool, None, desktops, History::Live)
                .await?,
            ToolConfirmation::Unavailable
        ));
        Ok(())
    }

    #[tokio::test]
    async fn startup_settles_unreadable_and_unsupported_pending_cards() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Test".into()).await?.id;
        let version = crate::cards::catalog_version();
        let card = |version, component| {
            json!([{
                "kind": "bot_card", "id": Uuid::new_v4(), "summary": "Fixture",
                "catalogVersion": version, "messages": [null,
                    {"updateComponents": {"components": [{
                        "component": component, "action": {"event": {"name": "confirm"}}
                    }]}}, null]
            }])
            .to_string()
        };
        let cases = [
            ("Unknown card shape", "[{\"kind\":\"unknown\"}]".to_owned()),
            ("Old response component", card(0, "OldButton")),
            ("Newer catalog", card(version + 1, "Button")),
            ("Current catalog", card(version, "Button")),
        ];
        store
            .run(move |db| {
                let tx = db.connection.transaction()?;
                for (text, cards) in cases {
                    let id = super::super::insert_message(&tx, bot, Role::Assistant, text)?;
                    super::insert_message(&tx, bot, id, false)?;
                    tx.execute(
                        "INSERT INTO message_cards VALUES (?1, ?2)",
                        params![id, cards],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        drop(store);

        let store = Store::open(file.path())?;
        let snapshot = serde_json::to_value(store.conversation_snapshot(bot).await?)?;
        let items = snapshot["items"].as_array().expect("message timeline");
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["message"]["text"], "Unknown card shape");
        assert!(items[0]["message"].get("cards").is_none());
        for item in &items[..3] {
            assert_eq!(item["settled"], true, "{}", item["message"]["text"]);
        }
        assert_eq!(items[3]["settled"], false);
        Ok(())
    }

    #[tokio::test]
    async fn the_snapshot_keeps_only_unsettled_items_from_before_the_page() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Test".into()).await?.id;
        let card = Uuid::new_v4();
        let approval = Uuid::new_v4();
        let source = store
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let message_id =
                    super::super::insert_message(&tx, bot, Role::User, "Original work")?;
                let source = crate::agent::conversation::UserMessageSource { bot, message_id };
                super::insert_message(&tx, bot, message_id, false)?;
                super::super::work::admit(&tx, source)?;
                super::save_approval(
                    &tx,
                    &Approval {
                        id: approval,
                        bot,
                        bot_name: "Test".into(),
                        target: "Workspace".into(),
                        tool: "write".into(),
                        operation: "draft.txt".into(),
                        status: Status::Pending,
                        reason: "Ask before writing".into(),
                        credential_detail: None,
                    },
                )?;
                let question = Reply {
                    text: String::new(),
                    parts: ReplyParts {
                        cards: vec![serde_json::from_value(json!({
                            "kind": "question", "id": card, "question": {
                                "id": "tone", "prompt": "Which tone?", "kind": "single",
                                "options": [{"id": "formal", "label": "Formal"}]
                            }
                        }))?],
                        ..ReplyParts::default()
                    },
                };
                settle_reply(&tx, bot, &question, ReplyOrigin::Chat(Uuid::new_v4()), None)?;
                for _ in 0..super::PAGE_SIZE {
                    settle_reply(
                        &tx,
                        bot,
                        &"Background report".into(),
                        ReplyOrigin::ScheduledTask,
                        None,
                    )?;
                }
                tx.commit()?;
                Ok(source)
            })
            .await?;
        store.start_work(vec![source]).await?;
        store
            .fail_work(
                bot,
                Uuid::new_v4(),
                super::super::work::Settlement {
                    started: vec![source.message_id],
                    ..Default::default()
                },
                json!({"message": "Interrupted"}),
                true,
            )
            .await?;
        let snapshot = serde_json::to_value(store.conversation_snapshot(bot).await?)?;
        assert_eq!(snapshot["hasEarlier"], true);
        assert_eq!(snapshot["items"].as_array().unwrap().len(), 30);
        let unsettled = snapshot["unsettled"].as_array().unwrap();
        assert_eq!(unsettled.len(), 3);
        assert_eq!(unsettled[0]["work"]["status"], "interrupted");
        let interrupted_item = store
            .events_after(bot, 0)
            .await?
            .into_iter()
            .filter(|event| event.name == "item")
            .map(|event| serde_json::from_str::<serde_json::Value>(&event.data))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .find(|item| item["work"]["status"] == "interrupted");
        assert_eq!(interrupted_item.as_ref(), Some(&unsettled[0]));
        assert_eq!(unsettled[1]["approval"]["id"], approval.to_string());
        assert_eq!(
            unsettled[2]["cardStates"],
            json!([{"cardId": card, "outcome": "pending"}])
        );

        let before = snapshot["items"][0]["position"].as_str().unwrap().parse()?;
        let limit = NonZeroUsize::new(2).unwrap();
        let page = store.conversation_timeline_page(bot, before, limit).await?;
        let page = serde_json::to_value(page)?;
        assert_eq!(
            page,
            json!({"items": [unsettled[1], unsettled[2]], "hasEarlier": true})
        );

        let before = page["items"][0]["position"].as_str().unwrap().parse()?;
        let page = store.conversation_timeline_page(bot, before, limit).await?;
        assert_eq!(
            serde_json::to_value(page)?,
            json!({"items": [unsettled[0]], "hasEarlier": false})
        );

        let capped = store
            .conversation_timeline_page(bot, i64::MAX, NonZeroUsize::MAX)
            .await?;
        assert_eq!(
            serde_json::to_value(capped)?,
            json!({"items": snapshot["items"], "hasEarlier": true})
        );

        let question_message = unsettled[2]["message"]["id"].clone();
        store
            .run(move |db| {
                use super::super::card_responses::{Rejection, resolve};

                let tx = db.connection.transaction()?;
                let message =
                    super::super::insert_message(&tx, bot, Role::User, "Skip the question")?;
                let submission = serde_json::from_value(json!({
                    "requestId": Uuid::new_v4(),
                    "card": {"messageId": question_message, "cardId": card},
                    "selection": {"questionId": "tone", "optionId": "formal"},
                }))?;
                assert!(
                    matches!(resolve(&tx, bot, submission)?, Err(Rejection::Closed)),
                    "the later user message should close the question before its item is settled"
                );
                super::close_cards(&tx, bot, None)?;
                super::insert_message(&tx, bot, message, true)?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        let snapshot = serde_json::to_value(store.conversation_snapshot(bot).await?)?;
        assert_eq!(snapshot["unsettled"], json!([unsettled[0], unsettled[1]]));
        Ok(())
    }
}
