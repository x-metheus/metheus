//! Durable Conversation activity ordered by daemon-wide position.

use std::fmt;
use std::num::NonZeroUsize;

use anyhow::Result;
use metheus_protocol::ProblemBody;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use super::{
    Bot, Message, ReplyFragment, Store,
    events::{ActivityStatus, LiveReplies},
    restore_conversation,
};
use crate::cards::{CardPart, CardResponse};

// The initial snapshot size is also the maximum number of items per page.
const PAGE_SIZE: usize = 30;

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ConversationTimelinePage {
    pub items: Vec<Item>,
    pub has_earlier: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ConversationSnapshot {
    pub bot: Bot,
    #[serde(flatten)]
    pub page: ConversationTimelinePage,
    pub unsettled: Vec<Item>,
    pub work: Vec<Work>,
    pub provisional: Vec<ReplyFragment>,
    pub activity_status: Option<ActivityStatus>,
    pub native_desktop_consent_pending: bool,
    pub cursor: String,
}

#[cfg(any(test, feature = "test-util"))]
impl ConversationSnapshot {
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
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Item {
    #[serde(serialize_with = "serialize_position")]
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub position: i64,
    pub settled: bool,
    #[serde(flatten)]
    pub content: Content,
}

pub(super) fn serialize_position<S: Serializer>(
    position: &i64,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(position)
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Content {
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
    ComputerHelp {
        help: ComputerHelp,
    },
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct Work {
    #[cfg_attr(feature = "specta", specta(type = specta_typescript::Number))]
    pub message_id: i64,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<ProblemBody>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct CardState {
    pub card_id: Uuid,
    pub outcome: CardOutcome,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(untagged)]
pub enum CardOutcome {
    Closed(CardResponse),
    Status(CardStatus),
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum CardStatus {
    Pending,
    Skipped,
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

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ComputerHelp {
    pub id: Uuid,
    pub reason: HelpReason,
    pub status: HelpStatus,
}

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HelpReason {
    Request { text: String },
    Verification,
    IdentityChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum HelpStatus {
    Pending,
    WaitingForHandback,
    HandedBack,
    Cancelled,
    Stale,
}

fn publish_help(db: &Connection, bot: Uuid, help: &ComputerHelp) -> Result<()> {
    let position = save_activity(
        db,
        bot,
        "computer_help",
        help.id,
        help,
        !matches!(
            help.status,
            HelpStatus::Pending | HelpStatus::WaitingForHandback
        ),
    )?;
    publish_item(db, bot, position, true)
}

// Live requests belong to a specific tool call and executor generation. A
// restarted daemon recovers interrupted work separately, never the old grant.
pub(super) fn expire_help(db: &Connection) -> Result<()> {
    let pending = db.prepare("SELECT bot_id, data FROM conversation_timeline WHERE kind = 'computer_help' AND settled = 0")?
        .query_map([], |row| Ok((Uuid::from_bytes(row.get(0)?), row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (bot, data) in pending {
        let mut help: ComputerHelp = serde_json::from_str(&data)?;
        help.status = HelpStatus::Stale;
        publish_help(db, bot, &help)?;
    }
    Ok(())
}

impl Store {
    pub(crate) async fn computer_help(&self, bot: Uuid, help: ComputerHelp) -> Result<()> {
        self.with_connection(move |db| {
            let tx = db.transaction()?;
            publish_help(&tx, bot, &help)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
        self.events_changed();
        Ok(())
    }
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
    pub async fn conversation_snapshot(&self, bot: Uuid) -> Result<Option<ConversationSnapshot>> {
        let live = self.live.clone();
        self.run(move |db| load(&db.connection, bot, db.settings.is_configured(), &live))
            .await
    }

    /// Read a bounded page strictly before a Conversation Timeline position.
    pub async fn conversation_timeline_page(
        &self,
        bot: Uuid,
        before: i64,
        limit: NonZeroUsize,
    ) -> Result<Option<ConversationTimelinePage>> {
        self.run(move |db| {
            if restore_conversation(&db.connection, bot)?.is_none() {
                return Ok(None);
            }
            let configured = db.settings.is_configured();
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
    let snapshot = live.snapshot(id);
    Ok(Some(ConversationSnapshot {
        bot: restored.bot,
        page,
        unsettled,
        work,
        provisional: snapshot.provisional,
        activity_status: snapshot.activity_status,
        native_desktop_consent_pending: snapshot.native_desktop_consent_pending,
        cursor: cursor.to_string(),
    }))
}

#[derive(Debug)]
pub struct InvalidTimelineItem {
    pub(crate) position: i64,
}

impl fmt::Display for InvalidTimelineItem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid Conversation Timeline item at position {}",
            self.position
        )
    }
}

impl std::error::Error for InvalidTimelineItem {}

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
        ("computer_help", _, Some(data)) => Content::ComputerHelp {
            help: serde_json::from_str(data)?,
        },
        ("approval", _, Some(data)) => Content::Approval {
            approval: serde_json::from_str(data)?,
        },
        ("credential_request", _, Some(data)) => Content::CredentialRequest {
            credential_request: serde_json::from_str(data)?,
        },
        _ => return Err(InvalidTimelineItem { position }.into()),
    };
    Ok(Item {
        position,
        settled,
        content,
    })
}

fn read_message(db: &Connection, id: i64, settled: bool, configured: bool) -> Result<Content> {
    let (mut message, status, problem): (_, Option<String>, _) = db
        .prepare_cached(&format!(
        // A failed Run may be waiting for the Bot or another Delegation to finish.
        "SELECT {}, w.status, CASE WHEN w.status IN ('failed', 'interrupted') THEN w.problem END
         FROM messages m LEFT JOIN conversation_work w ON w.message_id = m.id WHERE m.id = ?1",
        Message::COLUMNS,
    ))?
        .query_row([id], |row| {
            Ok((
                Message::read(row)?,
                row.get(5)?,
                super::card_responses::read_json(row, 6)?,
            ))
        })?;
    Message::load_attachments(db, None, id, std::iter::once(&mut message))?;
    let work = status.map(|status| Work {
        message_id: id,
        reason: (status == "queued" && !configured).then_some("provider_unconfigured"),
        status,
        problem,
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
            None if settled => CardOutcome::Status(CardStatus::Skipped),
            None => CardOutcome::Status(CardStatus::Pending),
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
    use super::super::{Reply, ReplyOrigin, ReplyParts, Role, Store, settle_reply};
    use crate::approvals::Reason as ApprovalReason;
    use crate::approvals::{Event as Approval, Status};
    use crate::store::work::TurnFailure;
    use rusqlite::params;
    use serde_json::json;
    use std::num::NonZeroUsize;
    use uuid::Uuid;

    #[tokio::test]
    async fn startup_settles_unreadable_and_unsupported_pending_cards() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Test".into()).await?.id;
        let version = crate::cards::catalog_version();
        let card = |version, component| {
            let id = Uuid::new_v4();
            json!([{
                "kind": "bot_card", "id": id, "summary": "Fixture",
                "catalogVersion": version, "messages": [
                    {"version": "1.0", "createSurface": {"surfaceId": id, "catalogId": "https://metheus.app/bot-card/v1"}},
                    {"version": "1.0", "updateComponents": {"surfaceId": id, "components": [
                        {"id": "root", "component": component, "child": "label", "action": {"event": {"name": "confirm"}}},
                        {"id": "label", "component": "Text", "text": "Confirm"}
                    ]}},
                    {"version": "1.0", "updateDataModel": {"surfaceId": id, "path": "/", "value": {}}}
                ]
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
                let source = crate::store::work::UserMessageSource { bot, message_id };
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
                        reason: ApprovalReason::Legacy("Ask before writing".to_owned()),
                        resolution: None,
                        display: None,
                        credential_detail: None,
                        outcome_unknown: None,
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
                settle_reply(&tx, bot, &question, ReplyOrigin::Chat(Uuid::new_v4()))?;
                for _ in 0..super::PAGE_SIZE {
                    settle_reply(
                        &tx,
                        bot,
                        &"Background report".into(),
                        ReplyOrigin::ScheduledTask,
                    )?;
                }
                tx.commit()?;
                Ok(source)
            })
            .await?;
        let turn = Uuid::new_v4();
        store.start_work(bot, turn, vec![source], vec![]).await?;
        store
            .fail_work(
                bot,
                turn,
                super::super::work::Settlement {
                    started: vec![source.message_id],
                    ..Default::default()
                },
                TurnFailure::DaemonInterrupted,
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
