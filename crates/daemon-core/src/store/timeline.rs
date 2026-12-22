//! Durable Conversation activity ordered by daemon-wide position.

use std::fmt;
use std::num::NonZeroUsize;

use anyhow::Result;
use metheus_protocol::ProblemBody;
use metheus_protocol::conversation::ChatWait;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use super::{
    Bot, Message, ReplyFragment, Store,
    events::{ActivityStatus, ActivityStep, LiveReplies},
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_step: Option<ActivityStep>,
    // Omit an absent hint on the wire. Readers also accept explicit null.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "specta", specta(type = Option<Option<ChatWait>>))]
    pub chat_wait: Option<ChatWait>,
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
    Collaboration {
        collaboration: metheus_protocol::collaboration::Collaboration,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_request_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<Work>,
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
            "SELECT t.bot_id, c.message_id, c.cards FROM conversation_timeline t
             JOIN message_cards c ON c.message_id = t.message_id
             WHERE t.kind = 'message' AND EXISTS (
                 SELECT 1 FROM card_requests q WHERE q.message_id = c.message_id AND q.skipped = 0
                 AND (q.response_id IS NULL OR q.repeatable = 1)
             ) ORDER BY t.position",
        )?
        .query_map([], |row| {
            let bot = Uuid::from_bytes(row.get(0)?);
            let id = row.get(1)?;
            let cards = super::card_responses::read_cards(row, 2, id)?;
            Ok((bot, id, cards))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (bot, id, cards) in pending {
        if let Some(cards) = cards {
            let mut unsupported = cards
                .iter()
                .filter(|card| has_unsupported_catalog(card))
                .peekable();
            if unsupported.peek().is_none() {
                continue;
            }
            for card in unsupported {
                tx.execute(
                    "UPDATE card_requests SET skipped = 1 WHERE message_id = ?1 AND card_id = ?2 AND (response_id IS NULL OR repeatable = 1)",
                    params![id, card.id().as_bytes()],
                )?;
            }
        } else {
            tx.execute("UPDATE card_requests SET skipped = 1 WHERE message_id = ?1 AND (response_id IS NULL OR repeatable = 1)", [id])?;
        }
        publish_card_states(&tx, bot, id)?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn answer_card(
    db: &Connection,
    bot: Uuid,
    answer: &super::card_responses::Resolved,
    response: i64,
) -> Result<()> {
    let card = answer.response.card;
    let updated = db
        .prepare_cached(
            "UPDATE card_requests SET response_id = ?3 WHERE message_id = ?1 AND card_id = ?2
         AND group_id = ?4 AND item_key = ?5 AND skipped = 0 AND (response_id IS NULL OR repeatable = 1)",
        )?
        .execute(params![
            card.message_id,
            card.card_id.as_bytes(),
            response,
            answer.response.group_id().unwrap_or_default(),
            answer.request_key.as_deref().unwrap_or_default()
        ])?;
    anyhow::ensure!(updated == 1, "selected card request was no longer open");
    // For a question, work admission publishes the answer and queued status together.
    if answer.response.group_id().is_some() {
        publish_card_states(db, bot, card.message_id)?;
    }
    Ok(())
}

pub(super) fn skip_cards(db: &Connection, bot: Uuid) -> Result<()> {
    let ids = db.prepare_cached(
        "UPDATE card_requests SET skipped = 1 WHERE skipped = 0 AND response_id IS NULL
         AND (group_id = '' OR blocking = 1)
         AND EXISTS (SELECT 1 FROM messages m WHERE m.id = card_requests.message_id AND m.bot_id = ?1)
         RETURNING message_id",
    )?.query_map([bot.as_bytes()], |row| row.get(0))?
        .collect::<rusqlite::Result<std::collections::BTreeSet<i64>>>()?;
    for id in ids {
        publish_card_states(db, bot, id)?;
    }
    Ok(())
}

// An older reply must stay in the snapshot while any question still needs work.
fn update_card_position(db: &Connection, id: i64) -> rusqlite::Result<i64> {
    db.prepare_cached(
        "UPDATE conversation_timeline SET settled = NOT EXISTS (
             SELECT 1 FROM card_requests q LEFT JOIN conversation_work w ON w.message_id = q.response_id
             WHERE q.message_id = ?1 AND ((q.blocking = 1 AND q.skipped = 0 AND q.response_id IS NULL)
                OR (q.group_id = '' AND w.status IN ('queued', 'running', 'waiting', 'interrupted')))
         ) WHERE message_id = ?1 RETURNING position",
    )?.query_row([id], |row| row.get(0))
}

pub(super) fn publish_card_states(db: &Connection, bot: Uuid, id: i64) -> Result<()> {
    let position = update_card_position(db, id)?;
    publish_item(db, bot, position, true)?;
    Ok(())
}

pub(super) fn update_work(db: &Connection, message: i64, status: &str) -> rusqlite::Result<i64> {
    if let Some(position) = db.prepare_cached(
        "UPDATE conversation_timeline SET settled = ?2 WHERE message_id = ?1 RETURNING position",
    )?
    .query_row(params![message, !non_terminal(status)], |row| row.get(0)).optional()? {
        return Ok(position);
    }
    let source = db
        .prepare_cached(
            "SELECT message_id FROM card_requests WHERE response_id = ?1 AND group_id = ''",
        )?
        .query_row([message], |row| row.get(0))?;
    update_card_position(db, source)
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
    pub(crate) async fn computer_help(&self, bot: Uuid, help: ComputerHelp) -> Result<bool> {
        let updated = self
            .with_connection(move |db| {
                let tx = db.transaction()?;
                // A delayed retry must never recreate a deleted prompt or overwrite
                // a terminal outcome after its waiting work was dropped.
                if help.status != HelpStatus::Pending
                    && !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM conversation_timeline
                 WHERE bot_id = ?1 AND kind = 'computer_help' AND item_id = ?2 AND settled = 0)",
                        params![bot.as_bytes(), help.id.to_string()],
                        |row| row.get::<_, bool>(0),
                    )?
                {
                    return Ok(false);
                }
                publish_help(&tx, bot, &help)?;
                tx.commit()?;
                Ok(true)
            })
            .await?;
        if updated {
            self.events_changed();
        }
        Ok(updated)
    }
}

pub(super) fn publish_collaboration(
    db: &Connection,
    bot: Uuid,
    item: &metheus_protocol::collaboration::Collaboration,
    settled: bool,
) -> Result<()> {
    let position = save_activity(db, bot, "collaboration", item.id, item, settled)?;
    publish_item(db, bot, position, true)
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
                work, card_states, ..
            } => Some(
                work.iter()
                    .chain(card_states.iter().filter_map(|state| state.work.as_ref())),
            ),
            _ => None,
        })
        .flatten()
        .filter(|work| non_terminal(&work.status))
        .cloned()
        .collect();
    let cursor: i64 = db
        .prepare_cached("SELECT coalesce(max(id), 0) FROM conversation_events WHERE bot_id = ?1")?
        .query_row([id.as_bytes()], |row| row.get(0))?;
    let snapshot = live.snapshot(id);
    let (activity_status, activity_step) = match snapshot.current_activity {
        Some(status) => match status.text {
            Some(text) => (
                Some(ActivityStatus {
                    turn_id: status.turn_id,
                    text,
                    kind: status.kind,
                    app: status.app,
                }),
                None,
            ),
            None => (
                None,
                status.kind.map(|kind| ActivityStep {
                    turn_id: status.turn_id,
                    kind,
                    app: status.app,
                }),
            ),
        },
        None => (None, None),
    };
    Ok(Some(ConversationSnapshot {
        bot: restored.bot,
        page,
        unsettled,
        work,
        // Protocol 15 requires this field even when no reply is pending.
        provisional: Vec::new(),
        activity_status,
        activity_step,
        chat_wait: if configured {
            live.pending_chat(db, id)?.filter(|wait| {
                super::events::remaining_wait(
                    wait.pending_since_ms,
                    chrono::Utc::now().timestamp_millis(),
                )
                .is_zero()
            })
        } else {
            None
        },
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
        ("message", Some(id), _) => read_message(db, id, configured)?,
        ("collaboration", _, Some(data)) => Content::Collaboration {
            collaboration: serde_json::from_str(data)?,
        },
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

fn read_message(db: &Connection, id: i64, configured: bool) -> Result<Content> {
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
                row.get(6)?,
                super::card_responses::read_json(row, 7)?,
            ))
        })?;
    Message::load_attachments(db, None, id, std::iter::once(&mut message))?;
    let make_work = |message_id, status: String, problem| Work {
        message_id,
        reason: (status == "queued" && !configured).then_some("provider_unconfigured"),
        status,
        problem,
    };
    let work = status.map(|status| make_work(id, status, problem));
    let card_states = if message.cards.is_empty() {
        Vec::new()
    } else {
        db.prepare_cached(
            "SELECT q.card_id, q.skipped, r.response, NULLIF(q.group_id, ''),
                    CASE WHEN q.repeatable = 1 THEN r.request_id END, NULLIF(q.item_key, ''),
                    w.message_id, w.status, CASE WHEN w.status IN ('failed', 'interrupted') THEN w.problem END
             FROM card_requests q
             LEFT JOIN card_responses r ON r.message_id = q.response_id
             LEFT JOIN conversation_work w ON q.group_id = '' AND w.message_id = q.response_id
             WHERE q.message_id = ?1 ORDER BY q.rowid",
        )?
        .query_map([id], |row| {
            let card_id = Uuid::from_bytes(row.get(0)?);
            let outcome = match super::card_responses::read_json(row, 2)? {
                Some(response) => CardOutcome::Closed(response),
                None if row.get(1)? => CardOutcome::Status(CardStatus::Skipped),
                None => CardOutcome::Status(CardStatus::Pending),
            };
            Ok(CardState {
                card_id,
                group_id: row.get(3)?,
                item_key: row.get(5)?,
                repeat_request_id: row.get::<_, Option<[u8; 16]>>(4)?.map(Uuid::from_bytes),
                work: match row.get(6)? {
                    Some(id) => Some(make_work(id, row.get(7)?, super::card_responses::read_json(row, 8)?)),
                    None => None,
                },
                outcome,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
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
    async fn chat_wait_snapshot_requires_a_provider_and_tracks_only_foreground_requests()
    -> anyhow::Result<()> {
        use crate::store::events::{ActivityStart, ReplayBatch, RootBlockerKind, RootWaitOwner};
        use crate::store::work::{self, UserMessageSource};
        use std::time::Duration;
        use tokio::time::timeout;

        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Test".into()).await?.id;
        let message_id = store
            .run(move |db| {
                let id = super::super::insert_message(&db.connection, bot, Role::User, "Hello")?;
                super::insert_message(&db.connection, bot, id, false)?;
                work::admit(
                    &db.connection,
                    UserMessageSource {
                        bot,
                        message_id: id,
                    },
                )?;
                db.connection
                    .execute("UPDATE messages SET created_at = 1000 WHERE id = ?1", [id])?;
                Ok(id)
            })
            .await?;
        let snapshot = async || {
            serde_json::to_value(store.conversation_snapshot(bot).await.unwrap().unwrap()).unwrap()
        };
        let initial = snapshot().await;
        assert!(initial["chatWait"].is_null());
        let cursor = initial["cursor"].as_str().unwrap().parse()?;
        let mut replay = store.conversation_replay(bot, true).unwrap();
        assert!(matches!(
            replay.read(cursor).await?,
            Some(ReplayBatch::Current(None))
        ));
        let settings = serde_json::from_value(json!({
            "provider": "openai", "model": "gpt-4o", "apiKey": "test-provider-key"
        }))?;
        store.update_settings(settings, Default::default()).await?;
        // A settings-only commit must wake the stream even without a new event.
        timeout(Duration::from_secs(2), replay.changed()).await?;
        assert!(matches!(
            replay.read(cursor).await?,
            Some(ReplayBatch::Current(Some(_)))
        ));
        let turn_id = Uuid::new_v4();
        let block = async |turn_id, id| {
            let call = store.root_tool_call(RootWaitOwner {
                bot_id: bot,
                turn_id,
                call_id: Uuid::new_v4(),
            });
            let (release, done) = tokio::sync::oneshot::channel::<()>();
            let (ready, active) = tokio::sync::oneshot::channel();
            let store = store.clone();
            let task = tokio::spawn(call.scope(async move {
                let request = store
                    .root_wait(bot, RootBlockerKind::ComputerHelp, Uuid::from_u128(id))
                    .unwrap();
                request.activate();
                ready.send(()).unwrap();
                let _ = done.await;
            }));
            active.await.unwrap();
            (release, task)
        };
        let older_turn = Uuid::new_v4();
        let previous = block(older_turn, 1).await;
        // Direct tool ownership is authoritative even without an activity publication.
        let direct = snapshot().await;
        assert_eq!(direct["chatWait"]["rootTurnId"], json!(older_turn));
        assert_eq!(
            direct["chatWait"]["rootBlockers"][0]["requestId"],
            json!(Uuid::from_u128(1))
        );
        store.begin_activity(bot, turn_id, vec![message_id], ActivityStart::Message);
        let second = block(turn_id, 3).await;
        let first = block(turn_id, 2).await;
        let visible = snapshot().await;
        assert_eq!(
            visible["chatWait"],
            json!({
                "oldestMessageId": message_id, "latestMessageId": message_id, "messageCount": 1,
                "pendingSinceMs": 1000, "rootTurnId": turn_id, "rootBlockers": [
                    { "kind": "computer_help", "requestId": Uuid::from_u128(2) },
                    { "kind": "computer_help", "requestId": Uuid::from_u128(3) }
                ]
            })
        );
        timeout(Duration::from_secs(2), replay.changed()).await?;
        let Some(ReplayBatch::Current(wait)) = replay.read(cursor).await? else {
            anyhow::bail!("missing wait")
        };
        assert_eq!(serde_json::to_value(wait)?, visible["chatWait"]);
        drop(first.0);
        first.1.await?;
        timeout(Duration::from_secs(2), replay.changed()).await?;
        let updated = snapshot().await;
        assert_eq!(
            updated["chatWait"]["rootBlockers"],
            json!([visible["chatWait"]["rootBlockers"][1]])
        );
        assert_eq!(updated["cursor"], visible["cursor"]);
        for (release, task) in [previous, second] {
            drop(release);
            task.await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn startup_settles_unreadable_and_unsupported_pending_cards() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Test".into()).await?.id;
        let waits = store.watch_root_waits(bot).unwrap();
        let version = crate::cards::catalog_version();
        let card = |id: Uuid, version, component| {
            json!([{
                "kind": "bot_card", "id": id, "summary": "Fixture",
                "responses": [{"componentId": "root", "groupId": "confirm", "blocking": true, "lifetime": "single_use"}],
                "catalogVersion": version, "revision": 1, "messages": [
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
            ("Unknown card shape", None),
            ("Old response component", Some((0, "OldButton"))),
            ("Newer catalog", Some((version + 1, "Button"))),
            ("Current catalog", Some((version, "Button"))),
        ];
        store
            .run(move |db| {
                let tx = db.connection.transaction()?;
                for (text, definition) in cases {
                    let card_id = Uuid::new_v4();
                    let cards = match definition {
                        Some((version, component)) => card(card_id, version, component),
                        None => json!([{"kind": "unknown"}]).to_string(),
                    };
                    let id = super::super::insert_message(&tx, bot, Role::Assistant, text)?;
                    super::insert_message(&tx, bot, id, false)?;
                    tx.execute(
                        "INSERT INTO message_cards (message_id, cards) VALUES (?1, ?2)",
                        params![id, cards],
                    )?;
                    tx.execute(
                        "INSERT INTO card_requests (message_id, card_id, group_id, item_key, blocking, repeatable)
                         VALUES (?1, ?2, 'confirm', '', 1, 0)",
                        params![id, card_id.as_bytes()],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        assert!(!waits.has_changed()?);
        assert!(store.root_waits(bot).is_empty());
        drop(store);

        let store = Store::open(file.path())?;
        let snapshot = serde_json::to_value(store.conversation_snapshot(bot).await?)?;
        let items = snapshot["items"].as_array().expect("message timeline");
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["message"]["text"], "Unknown card shape");
        assert!(items[0]["message"].get("cards").is_none());
        assert!(items[0].get("cardStates").is_none());
        for item in &items[..3] {
            assert_eq!(item["settled"], true, "{}", item["message"]["text"]);
        }
        for item in &items[1..3] {
            assert_eq!(item["cardStates"][0]["outcome"], "skipped");
        }
        assert_eq!(items[3]["settled"], false);
        assert_eq!(items[3]["cardStates"][0]["outcome"], "pending");
        assert!(store.root_waits(bot).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn the_snapshot_keeps_only_unsettled_items_from_before_the_page() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Test".into()).await?.id;
        let waits = store.watch_root_waits(bot).unwrap();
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
                            "kind": "question", "id": card, "blocking": true, "question": {
                                "id": "tone", "prompt": "Which tone?", "kind": "single",
                                "options": [{"id": "formal", "label": "Formal"}]
                            }
                        }))?],
                        ..ReplyParts::default()
                    },
                };
                settle_reply(
                    &tx,
                    &mut db.library,
                    bot,
                    &question,
                    ReplyOrigin::Chat(Uuid::new_v4()),
                )?;
                for _ in 0..super::PAGE_SIZE {
                    settle_reply(
                        &tx,
                        &mut db.library,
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
        // Neither a blocking Question nor a pending row without a live owner is a root wait.
        assert!(!waits.has_changed()?);
        assert!(store.root_waits(bot).is_empty());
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
                super::skip_cards(&tx, bot)?;
                let submission = serde_json::from_value(json!({
                    "requestId": Uuid::new_v4(),
                    "card": {"messageId": question_message, "cardId": card},
                    "selection": {"questionId": "tone", "optionId": "formal"},
                }))?;
                assert!(
                    matches!(resolve(&tx, bot, submission)?, Err(Rejection::Closed)),
                    "the later user message should close the question"
                );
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
