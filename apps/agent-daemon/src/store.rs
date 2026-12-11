mod approvals;
pub(crate) mod autonomous_tasks;
mod card_responses;
mod credential_requests;
mod devices;
mod events;
pub(crate) use events::bot_exists;
pub(crate) mod mcp;
mod notifications;
mod observations;
mod recall_index;
pub(crate) mod recovery;
pub(crate) mod scheduled_tasks;
pub(crate) mod schema;
mod subagents;
mod timeline;
pub(crate) mod vault;
pub(crate) mod web_search;
pub(crate) mod work;

#[cfg(test)]
mod startup_tests;

pub(crate) use card_responses::{Rejection as CardRejection, Submission as CardSubmission};
pub(crate) use devices::Device;
pub(crate) use events::{
    ActivityStart, ConversationEvent, LiveReply, PendingDesktopConsent, ReplyFragment,
    ReplySegment, TurnEvent,
};
pub(crate) use notifications::LiveEvent;
pub(crate) use subagents::SubagentFailure;
pub(crate) use timeline::{ConversationSnapshot, ConversationTimelinePage, InvalidTimelineItem};

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use rig_core::conversation::MessageId;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::Serialize;
use tokio::sync::watch;
use uuid::Uuid;

use crate::agent::conversation::UserMessageSource;
use crate::attachments::{self, Metadata, Stored, Submission};
use crate::cards::{CardPart, CardResponse};
use crate::settings::providers::{
    self, DiscoveryInput, DiscoveryTarget, Error as ProviderError, Mutation, PreparedSave,
    SaveInput, Status as ProviderStatus,
};
use crate::settings::{ModelAdmissionSnapshot, Settings, SettingsStatus, SettingsUpdate, Update};
use crate::shutdown::Shutdown;
use crate::user_memory::{self, CurrentMemory, MemoryWrite, Proposal};

pub(crate) use observations::{HistoricalMessage, MemoryActivation, MemorySnapshot, Observation};

use crate::desktop_tools::DesktopSource;

/// Wire type for flags that Serde omits when false.
#[cfg(test)]
pub(crate) struct JsonTrue;

#[cfg(test)]
impl specta::Type for JsonTrue {
    fn definition(_: &mut specta::Types) -> specta::datatype::DataType {
        specta_typescript::define("true").into()
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
pub(crate) struct Bot {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) duties: Option<String>,
    #[serde(rename = "allowAutonomousTaskCreation")]
    pub(crate) allow_autonomous_task_creation: bool,
}

#[cfg(test)]
#[derive(Serialize)]
pub(crate) struct Conversation {
    pub(crate) bot: Bot,
    pub(crate) messages: Vec<Message>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
pub(crate) struct Message {
    #[cfg_attr(test, specta(type = specta_typescript::Number))]
    pub(crate) id: i64,
    pub(crate) role: Role,
    pub(crate) text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<Metadata>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cards: Vec<CardPart>,
    #[serde(rename = "cardResponse", skip_serializing_if = "Option::is_none")]
    card_response: Option<CardResponse>,
}

impl Message {
    const COLUMNS: &str = "m.id, m.role, m.text,
        (SELECT cards FROM message_cards WHERE message_id = m.id),
        (SELECT response FROM card_responses WHERE message_id = m.id)";

    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let id = row.get(0)?;
        Ok(Self {
            id,
            role: row.get(1)?,
            text: row.get(2)?,
            attachments: Vec::new(),
            cards: card_responses::read_cards(row, 3, id)?.unwrap_or_default(),
            card_response: card_responses::read_json(row, 4)?,
        })
    }

    pub(crate) fn from_card_response(id: i64, response: CardResponse) -> Self {
        Self {
            id,
            role: Role::User,
            text: String::new(),
            attachments: Vec::new(),
            cards: Vec::new(),
            card_response: Some(response),
        }
    }

    // Both inputs are in message order. A hidden Subagent report may be absent from the projection.
    fn load_attachments<'message>(
        db: &Connection,
        bot: Option<Uuid>,
        through: i64,
        messages: impl Iterator<Item = &'message mut Self>,
    ) -> rusqlite::Result<()> {
        let mut messages = messages.peekable();
        let Some(first) = messages.peek() else {
            return Ok(());
        };
        let first_id = first.id;
        attachments::visit_metadata(db, bot, first_id, through, |id, attachment| {
            while messages.next_if(|message| message.id < id).is_some() {}
            if let Some(message) = messages.peek_mut().filter(|message| message.id == id) {
                message.attachments.push(attachment);
            }
        })
    }
}

/// An assistant's answer and the parts held in memory until publication.
pub(crate) struct Reply {
    pub(crate) text: String,
    pub(crate) parts: ReplyParts,
}

impl Reply {
    pub(crate) fn is_empty(&self) -> bool {
        self.parts.is_empty() && self.text.trim().is_empty()
    }

    pub(crate) fn is_image_only(&self) -> bool {
        !self.parts.attachments.is_empty() && self.text.trim().is_empty()
    }
}

impl From<String> for Reply {
    fn from(text: String) -> Self {
        Self {
            text,
            parts: ReplyParts::default(),
        }
    }
}

#[cfg(test)]
impl From<&str> for Reply {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// Reply attachments and card payloads staged together with the assistant text.
#[derive(Default)]
pub(crate) struct ReplyParts {
    pub(crate) attachments: Vec<Stored>,
    pub(crate) cards: Vec<CardPart>,
}

impl ReplyParts {
    pub(crate) fn is_empty(&self) -> bool {
        self.attachments.is_empty() && self.cards.is_empty()
    }

    pub(crate) fn has_interactive_card(&self) -> bool {
        self.cards.iter().any(CardPart::is_interactive)
    }

    fn background_summary(&self) -> Option<&str> {
        self.cards
            .iter()
            .find(|card| card.is_interactive())
            .or_else(|| self.cards.first())
            .and_then(|card| card.description_lines().next())
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    User = 0,
    Assistant = 1,
}

impl FromSql for Role {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_i64()? {
            0 => Ok(Self::User),
            1 => Ok(Self::Assistant),
            value => Err(FromSqlError::OutOfRange(value)),
        }
    }
}

pub(crate) enum History {
    Restore,
    Live,
}

pub(crate) struct RestoredConversation {
    pub(crate) bot: Bot,
}

pub(crate) enum MessageInput {
    Text {
        request_id: Option<Uuid>,
        text: String,
        submissions: Vec<Submission>,
    },
    Card(CardSubmission),
}

pub(crate) enum Admission {
    BotNotFound,
    AttachmentNotFound,
    Unconfigured,
    CardRejected(CardRejection),
    Replay(Message),
    Accepted {
        history: Option<Box<RestoredConversation>>,
        message_id: i64,
        text: String,
        card_response: Option<CardResponse>,
        attachments: Vec<Stored>,
        desktop: Option<DesktopSource>,
        model: ModelAdmissionSnapshot,
        execution: ActiveExecution,
    },
}

/// Holds an admission through terminal settlement, including runtimes without a work row.
#[derive(bevy_ecs::component::Component, Debug)]
pub(crate) struct ActiveExecution(Arc<AtomicUsize>);

impl ActiveExecution {
    fn admit(active: &Arc<AtomicUsize>) -> Self {
        active.fetch_add(1, Ordering::Relaxed);
        Self(active.clone())
    }
}

impl Drop for ActiveExecution {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

struct Database {
    connection: Connection,
    settings: Settings,
    active_executions: Arc<AtomicUsize>,
    pending_approvals: HashMap<Uuid, approvals::Pending>,
    pending_credential_requests: HashMap<Uuid, credential_requests::Pending>,
}

struct ExpiringCommit<T> {
    output: T,
    expired_approvals: bool,
}

impl Database {
    fn commit_expiring_approvals<T>(
        &mut self,
        operation: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<ExpiringCommit<T>> {
        let tx = self.connection.transaction()?;
        let output = operation(&tx)?;
        let expired = approvals::expire_stale(&tx, &self.pending_approvals)?;
        tx.commit()?;
        let expired_approvals = !expired.is_empty();
        for id in expired {
            self.pending_approvals.remove(&id);
        }
        Ok(ExpiringCommit {
            output,
            expired_approvals,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Store {
    db: Arc<Mutex<Database>>,
    vault_key: vault::KeySource,
    user_memory: CurrentMemory,
    changes: watch::Sender<u64>,
    live: Arc<events::LiveReplies>,
    shutdown: Shutdown,
    effect_recovery: Arc<recovery::dispatch::EffectRecovery>,
    before_memory_snapshot: Option<Arc<dyn Fn(Uuid) + Send + Sync>>,
    pub(crate) activities: crate::logging::Activities,
}

impl Store {
    fn recover_pending_requests_and_effects(connection: &mut Connection) -> Result<()> {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("begin startup recovery")?;
        approvals::expire_on_restart(&tx).context("recover Bot approval requests")?;
        credential_requests::expire_on_restart(&tx).context("recover Credential Requests")?;
        recovery::recover_guards(&tx).context("recover external effect guards")?;
        tx.commit().context("commit startup recovery")
    }

    #[cfg(test)]
    pub(crate) fn open(path: &std::path::Path) -> Result<Self, schema::OpenError> {
        let key = vault::KeySource::Fixture;
        Self::recover_on_startup(schema::open_with_key(path, &key)?, key)
            .map_err(schema::OpenError::OpenFailed)
    }

    /// Recovers persisted runtime state from a schema-checked connection.
    ///
    /// # Errors
    /// Returns an error if recovery or loading the Store's runtime state fails.
    pub(crate) fn recover_on_startup(
        mut connection: Connection,
        vault_key: vault::KeySource,
    ) -> Result<Self> {
        Self::recover_pending_requests_and_effects(&mut connection)?;
        let settings = Settings::load(&connection)?;
        work::restart(&mut connection, settings.is_configured())
            .context("recover Conversation work")?;
        timeline::skip_unsupported_catalog_cards(&mut connection)
            .context("skip unsupported Bot Cards")?;
        let user_memory = CurrentMemory::load(&connection)?;
        let live = events::LiveReplies::load(&connection).context("load Bots for live replies")?;
        Ok(Self {
            db: Arc::new(Mutex::new(Database {
                connection,
                settings,
                active_executions: Arc::default(),
                pending_approvals: HashMap::new(),
                pending_credential_requests: HashMap::new(),
            })),
            vault_key,
            user_memory,
            changes: watch::Sender::new(0),
            live: Arc::new(live),
            shutdown: Shutdown::new(),
            effect_recovery: Arc::default(),
            before_memory_snapshot: None,
            activities: crate::logging::Activities::default(),
        })
    }

    /// Serialize detached runtime admission with selection changes under the same store lock.
    pub(crate) fn admit_execution(&self) -> ActiveExecution {
        let db = self.db.lock().expect("SQLite connection lock poisoned");
        ActiveExecution::admit(&db.active_executions)
    }

    pub(crate) fn shutdown(&self) -> &Shutdown {
        &self.shutdown
    }

    pub(crate) async fn drain(&self) {
        self.shutdown().close_storage();
        let db = self.db.clone();
        // A cancelled async caller can leave its blocking SQLite operation in progress.
        let _ = tokio::task::spawn_blocking(move || {
            drop(db.lock().expect("SQLite connection lock poisoned"));
        })
        .await;
    }

    /// Calls the hook on the snapshot worker before it acquires the database lock.
    #[cfg(test)]
    pub(crate) fn with_memory_snapshot_hook(
        mut self,
        before: impl Fn(Uuid) + Send + Sync + 'static,
    ) -> Self {
        self.before_memory_snapshot = Some(Arc::new(before));
        self
    }

    pub(crate) async fn settings(&self) -> Result<SettingsStatus> {
        self.run(|db| Ok(db.settings.status())).await
    }

    pub(crate) async fn update_settings(
        &self,
        update: SettingsUpdate,
        confirmation: crate::settings::SwitchConfirmation,
    ) -> Result<Update> {
        self.run(move |db| {
            let active_executions = db.active_executions.load(Ordering::Acquire);
            db.settings
                .update(&mut db.connection, update, confirmation, active_executions)
        })
        .await
    }

    pub(crate) async fn provider_status(&self) -> Result<ProviderStatus, ProviderError> {
        self.run(|db| Ok(providers::status(&db.connection)?))
            .await
            .map_err(Into::into)
    }

    pub(crate) async fn prepare_provider_discovery(
        &self,
        input: DiscoveryInput,
    ) -> Result<DiscoveryTarget, ProviderError> {
        self.run(move |db| Ok(providers::prepare_discovery(&db.connection, input)))
            .await?
    }

    pub(crate) async fn prepare_provider_save(
        &self,
        id: Option<Uuid>,
        input: SaveInput,
    ) -> Result<PreparedSave, ProviderError> {
        self.run(move |db| Ok(providers::prepare_save(&db.connection, id, input)))
            .await?
    }

    pub(crate) async fn mutate_provider(
        &self,
        mutation: Mutation,
        confirmation: crate::settings::SwitchConfirmation,
    ) -> Result<ProviderStatus, ProviderError> {
        self.run(move |db| {
            let active_executions = db.active_executions.load(Ordering::Acquire);
            Ok(db.settings.mutate_provider(
                &mut db.connection,
                mutation,
                confirmation,
                active_executions,
            ))
        })
        .await?
    }

    pub(crate) async fn create_bot(&self, name: String) -> Result<Bot> {
        let live = self.live.clone();
        self.run(move |db| {
            let id = Uuid::new_v4();
            db.connection.execute(
                "INSERT INTO bots (id, name) VALUES (?1, ?2)",
                params![id.as_bytes().as_slice(), name],
            )?;
            live.register_bot(id);
            Ok(Bot {
                id,
                name,
                duties: None,
                allow_autonomous_task_creation: true,
            })
        })
        .await
    }

    pub(crate) async fn list_bots(&self) -> Result<Vec<Bot>> {
        self.run(|db| {
            let mut statement = db.connection.prepare_cached(&format!(
                "SELECT {BOT_COLUMNS} FROM bots ORDER BY name COLLATE NOCASE, id"
            ))?;
            Ok(statement
                .query_map([], read_bot)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub(crate) async fn update_bot(&self, id: Uuid, update: BotUpdate) -> Result<Option<Bot>> {
        let store = self.clone();
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            let key = id.as_bytes().as_slice();
            let current = tx
                .query_row(
                    &format!("SELECT {BOT_COLUMNS} FROM bots WHERE id = ?1"),
                    [key],
                    read_bot,
                )
                .optional()?;
            let Some(mut bot) = current else {
                return Ok(None);
            };
            if let Some(name) = update.name {
                tx.execute(
                    "UPDATE bots SET name = ?2 WHERE id = ?1",
                    params![key, name],
                )?;
                bot.name = name;
            }
            if let Some(allowed) = update.allow_autonomous_task_creation {
                if allowed {
                    tx.execute(
                        "DELETE FROM bot_autonomous_tasks_disabled WHERE bot_id = ?1",
                        [key],
                    )?;
                } else {
                    tx.execute(
                        "INSERT OR IGNORE INTO bot_autonomous_tasks_disabled VALUES (?1)",
                        [key],
                    )?;
                }
                bot.allow_autonomous_task_creation = allowed;
            }
            events::append(&tx, id, "bot", serde_json::to_string(&bot)?)?;
            tx.commit()?;
            store.events_changed();
            Ok(Some(bot))
        })
        .await
    }

    pub(crate) async fn delete_bot(&self, bot: Uuid) -> Result<bool> {
        let live = self.live.clone();
        let deleted = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let key = bot.as_bytes();
                // Existing databases require an explicit message delete before removing the Bot.
                tx.execute("DELETE FROM messages WHERE bot_id = ?1", [key])?;
                let deleted = tx.execute("DELETE FROM bots WHERE id = ?1", [key])? != 0;
                tx.commit()?;
                live.discard_bot(bot);
                Ok(deleted)
            })
            .await?;
        if deleted {
            self.activities.discard_bot(bot);
            self.changes
                .send_modify(|deletions| *deletions = deletions.wrapping_add(1));
        }
        Ok(deleted)
    }

    #[cfg(test)]
    pub(crate) async fn conversation(&self, bot: Uuid) -> Result<Option<Conversation>> {
        Ok(self
            .conversation_snapshot(bot)
            .await?
            .map(ConversationSnapshot::into_conversation))
    }

    pub(crate) async fn attachment(&self, bot: Uuid, id: Uuid) -> Result<Option<Stored>> {
        self.run(move |db| Ok(attachments::for_bot(&db.connection, bot, id)?))
            .await
    }

    /// Recover a receipt when a repeated request fails new-message validation.
    pub(crate) async fn message_receipt(
        &self,
        bot: Uuid,
        request_id: Uuid,
    ) -> Result<Option<Message>> {
        self.run(move |db| Ok(message_receipt(&db.connection, bot, request_id)?))
            .await
    }

    pub(crate) async fn accept_message(
        &self,
        bot: Uuid,
        input: MessageInput,
        desktop: Option<DesktopSource>,
        history: History,
    ) -> Result<Admission> {
        let admission = self
            .run(move |db| {
                let transaction = db.connection.transaction()?;
                let receipt = match &input {
                    MessageInput::Text { request_id: Some(id), .. } => {
                        message_receipt(&transaction, bot, *id)?
                    }
                    MessageInput::Text { request_id: None, .. } => None,
                    MessageInput::Card(submitted) => {
                        card_responses::receipt(&transaction, bot, submitted.request_id)?
                    }
                };
                if let Some(receipt) = receipt {
                    return Ok(Admission::Replay(receipt));
                }
                let history = match history {
                    History::Restore => {
                        let Some(history) = restore_conversation(&transaction, bot)? else {
                            return Ok(Admission::BotNotFound);
                        };
                        Some(Box::new(history))
                    }
                    History::Live => None,
                };
                // Settings writes use this same lock and publish only after commit.
                let Some(model) = db.settings.admission_snapshot() else {
                    return Ok(Admission::Unconfigured);
                };
                let (request_id, text, submissions, card) = match input {
                    MessageInput::Text { request_id, text, submissions } => (request_id, text, submissions, None),
                    MessageInput::Card(submitted) => {
                        let request_id = submitted.request_id;
                        match card_responses::resolve(&transaction, bot, submitted)? {
                            Ok(response) => (
                                None,
                                String::new(),
                                Vec::new(),
                                Some((request_id, response)),
                            ),
                            Err(reason) => return Ok(Admission::CardRejected(reason)),
                        }
                    }
                };
                // Resolve against committed history before inserting any associations for this message.
                let mut attachments = Vec::with_capacity(submissions.len());
                for submission in submissions {
                    let attachment = match submission {
                        Submission::Inline(attachment) => {
                            attachments::insert(&transaction, &attachment)?;
                            attachment
                        }
                        Submission::Reference(id) => {
                            let Some(attachment) = attachments::for_bot(&transaction, bot, id)?
                            else {
                                return Ok(Admission::AttachmentNotFound);
                            };
                            attachment
                        }
                    };
                    attachments.push(attachment);
                }
                let message_id = insert_message(&transaction, bot, Role::User, &text)?;
                if let Some(request_id) = request_id {
                    transaction.execute(
                        "INSERT INTO message_requests (message_id, bot_id, request_id) VALUES (?1, ?2, ?3)",
                        params![message_id, bot.as_bytes(), request_id.as_bytes()],
                    )?;
                }
                timeline::insert_message(&transaction, bot, message_id, false)?;
                for (position, attachment) in attachments.iter().enumerate() {
                    attachments::associate(
                        &transaction,
                        message_id,
                        position,
                        attachment.metadata.id,
                    )?;
                }
                let card_response = if let Some((request_id, response)) = card {
                    transaction.execute(
                        "INSERT INTO card_responses (message_id, bot_id, request_id, response)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![
                            message_id,
                            bot.as_bytes(),
                            request_id.as_bytes(),
                            serde_json::to_string(&response)?
                        ],
                    )?;
                    let message = Message::from_card_response(message_id, response);
                    events::append(
                        &transaction,
                        bot,
                        "message",
                        serde_json::to_string(&message)?,
                    )?;
                    message.card_response
                } else {
                    None
                };
                timeline::close_cards(&transaction, bot, None)?;
                work::admit(&transaction, UserMessageSource { bot, message_id })?;
                if let Some(DesktopSource(sender)) = desktop {
                    transaction.execute(
                        "INSERT INTO desktop_work (message_id, sender) VALUES (?1, ?2)",
                        params![message_id, sender.as_bytes()],
                    )?;
                }
                let execution = ActiveExecution::admit(&db.active_executions);
                transaction.commit()?;
                Ok(Admission::Accepted {
                    history,
                    message_id,
                    text,
                    card_response,
                    attachments,
                    desktop,
                    model,
                    execution,
                })
            })
            .await?;
        if matches!(admission, Admission::Accepted { .. }) {
            self.events_changed();
        }
        Ok(admission)
    }

    /// The committed event doubles as the durable receipt for this accepted Rig entry.
    pub(crate) async fn commit_interim_reply(
        &self,
        bot: Uuid,
        position: ReplySegment,
        entry: MessageId,
        text: String,
    ) -> Result<(ConversationEvent, i64)> {
        let live = self.live.clone();
        let committed = self
            .run(move |db| {
                let tx = db
                    .connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                let receipt = tx
                    .query_row(
                        "SELECT id, data, json_extract(data, '$.id')
                     FROM conversation_events WHERE bot_id = ?1 AND name = 'committed'
                     AND json_extract(data, '$.turnId') = ?2
                     AND json_extract(data, '$.replyEntryId') = ?3",
                        params![
                            bot.as_bytes(),
                            position.turn_id.to_string(),
                            entry.to_string()
                        ],
                        |row| {
                            Ok((
                                ConversationEvent {
                                    id: row.get(0)?,
                                    name: "committed".into(),
                                    data: row.get(1)?,
                                },
                                row.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .optional()?;
                if let Some(previous) = receipt {
                    return Ok(previous);
                }
                let committed = settle_reply(
                    &tx,
                    bot,
                    &text.into(),
                    ReplyOrigin::Interim(position, entry),
                )?
                .context("interim reply has no text")?;
                tx.commit()?;
                // Match the database-first lock order used by Conversation Snapshot reads.
                live.commit_segment(bot, position);
                Ok(committed)
            })
            .await?;
        self.events_changed();
        Ok(committed)
    }

    pub(crate) async fn commit_reply(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        reply: Reply,
        duties: Option<crate::duties::Update>,
        work: work::Settlement,
    ) -> Result<(ConversationEvent, i64)> {
        let committed = self
            .run_turn_settlement(bot, turn_id, move |db| {
                let transaction = db.connection.transaction()?;
                let origin = if work.started.is_empty() && !work.reports.is_empty() {
                    ReplyOrigin::DelegatedReport(turn_id)
                } else {
                    ReplyOrigin::Chat(turn_id)
                };
                let (event, id) = settle_reply(&transaction, bot, &reply, origin)?
                    .context("chat reply has no text or staged parts")?;
                let finished = finish_chat_work(&transaction, bot, turn_id, duties, work)?;
                transaction.commit()?;
                Ok((
                    (event, id),
                    events::ActivitySettlement::WorkFinished(finished),
                ))
            })
            .await?;
        self.events_changed();
        Ok(committed)
    }

    pub(crate) async fn settle_reply_without_message(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        duties: Option<crate::duties::Update>,
        work: work::Settlement,
    ) -> Result<ConversationEvent> {
        let event = self
            .run_turn_settlement(bot, turn_id, move |db| {
                let tx = db.connection.transaction()?;
                let data = serde_json::json!({ "turnId": turn_id }).to_string();
                let event = events::append(&tx, bot, "settled", data)?;
                let finished = finish_chat_work(&tx, bot, turn_id, duties, work)?;
                tx.commit()?;
                Ok((event, events::ActivitySettlement::WorkFinished(finished)))
            })
            .await?;
        self.events_changed();
        Ok(event)
    }

    pub(crate) fn user_memory(&self) -> &CurrentMemory {
        &self.user_memory
    }

    pub(crate) async fn remember(
        &self,
        source: UserMessageSource,
        proposal: Proposal,
    ) -> Result<MemoryWrite> {
        let current = self.user_memory.clone();
        self.run(move |db| user_memory::remember(&mut db.connection, &current, source, proposal))
            .await
    }

    pub(crate) async fn inspect_memory(&self, key: Option<String>) -> Result<serde_json::Value> {
        self.run(move |db| user_memory::inspect(&db.connection, key.as_deref()))
            .await
    }

    pub(crate) async fn forget_memory(
        &self,
        source: UserMessageSource,
        key: String,
        evidence: String,
    ) -> Result<MemoryWrite> {
        let current = self.user_memory.clone();
        self.run(move |db| {
            user_memory::forget(&mut db.connection, &current, source, &key, &evidence)
        })
        .await
    }

    pub(crate) async fn with_connection<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(move |db| operation(&mut db.connection)).await
    }

    async fn run_turn_settlement<T: Send + 'static>(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        operation: impl FnOnce(&mut Database) -> Result<(T, events::ActivitySettlement)>
        + Send
        + 'static,
    ) -> Result<T> {
        let live = self.live.clone();
        self.run(move |db| {
            let result = operation(db);
            // Snapshot reads use the same database-first lock order.
            live.settle(bot, turn_id, &result);
            result.map(|(value, _)| value)
        })
        .await
    }

    async fn run<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Database) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        anyhow::ensure!(!self.shutdown().storage_closed(), "daemon_shutting_down");
        let db = self.db.clone();
        let shutdown = self.shutdown().clone();
        tokio::task::spawn_blocking(move || {
            let mut db = db.lock().expect("SQLite connection lock poisoned");
            anyhow::ensure!(!shutdown.storage_closed(), "daemon_shutting_down");
            operation(&mut db)
        })
        .await?
    }
}

fn message_receipt(
    db: &Connection,
    bot: Uuid,
    request_id: Uuid,
) -> rusqlite::Result<Option<Message>> {
    let mut message = db
        .prepare_cached(&format!(
            "SELECT {} FROM message_requests r JOIN messages m ON m.id = r.message_id
             WHERE r.bot_id = ?1 AND r.request_id = ?2",
            Message::COLUMNS,
        ))?
        .query_row(
            params![bot.as_bytes(), request_id.as_bytes()],
            Message::read,
        )
        .optional()?;
    if let Some(message) = &mut message {
        Message::load_attachments(db, None, message.id, std::iter::once(message))?;
    }
    Ok(message)
}

fn user_message_text(
    db: &Connection,
    source: UserMessageSource,
) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT text FROM messages WHERE id = ?1 AND bot_id = ?2 AND role = ?3
         AND NOT EXISTS (SELECT 1 FROM card_responses WHERE message_id = ?1)",
        params![source.message_id, source.bot.as_bytes(), Role::User as i64],
        |row| row.get(0),
    )
    .optional()
}

fn restore_conversation(
    connection: &Connection,
    bot: Uuid,
) -> Result<Option<RestoredConversation>> {
    let bot = connection
        .query_row(
            &format!("SELECT {BOT_COLUMNS} FROM bots WHERE id = ?1"),
            [bot.as_bytes().as_slice()],
            read_bot,
        )
        .optional()?;
    Ok(bot.map(|bot| RestoredConversation { bot }))
}

pub(crate) struct BotUpdate {
    pub(crate) name: Option<String>,
    pub(crate) allow_autonomous_task_creation: Option<bool>,
}

const BOT_COLUMNS: &str = "id, name, duties, NOT EXISTS (
    SELECT 1 FROM bot_autonomous_tasks_disabled WHERE bot_id = bots.id)";

fn read_bot(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bot> {
    Ok(Bot {
        id: Uuid::from_bytes(row.get(0)?),
        name: row.get(1)?,
        duties: row.get(2)?,
        allow_autonomous_task_creation: row.get(3)?,
    })
}

fn finish_chat_work(
    tx: &Transaction<'_>,
    bot: Uuid,
    turn_id: Uuid,
    duties: Option<crate::duties::Update>,
    work: work::Settlement,
) -> Result<Vec<i64>> {
    if let Some(duties) = duties {
        autonomous_tasks::save_duties(tx, bot, duties)?;
        let profile = restore_conversation(tx, bot)?.context("load Bot after saving duties")?;
        events::append(tx, bot, "bot", serde_json::to_string(&profile.bot)?)?;
    }
    let finished = work::settle(tx, bot, work, Some(turn_id), Ok(()))?;
    if !work::has_active_work(tx, turn_id)? {
        recovery::clear_effect_receipts(tx, bot, recovery::ReceiptOwner::Turn(turn_id))?;
    }
    Ok(finished)
}

enum ReplyOrigin {
    Chat(Uuid),
    Interim(ReplySegment, MessageId),
    DelegatedReport(Uuid),
    ScheduledTask,
}

fn settle_reply(
    tx: &Transaction<'_>,
    bot: Uuid,
    reply: &Reply,
    origin: ReplyOrigin,
) -> Result<Option<(ConversationEvent, i64)>> {
    if reply.is_empty() {
        return Ok(None);
    }
    let id = insert_message(tx, bot, Role::Assistant, &reply.text)?;
    let position = timeline::insert_message(tx, bot, id, !reply.parts.has_interactive_card())?;
    for (position, attachment) in reply.parts.attachments.iter().enumerate() {
        attachments::insert(tx, attachment)?;
        attachments::associate(tx, id, position, attachment.metadata.id)?;
    }
    if !reply.parts.cards.is_empty() {
        tx.execute(
            "INSERT INTO message_cards (message_id, cards) VALUES (?1, ?2)",
            params![id, serde_json::to_string(&reply.parts.cards)?],
        )?;
    }
    let mut message = tx
        .prepare_cached(&format!(
            "SELECT {} FROM messages m WHERE m.id = ?1",
            Message::COLUMNS,
        ))?
        .query_row([id], Message::read)?;
    if !reply.parts.attachments.is_empty() {
        Message::load_attachments(tx, None, id, std::iter::once(&mut message))?;
    }
    #[derive(Serialize)]
    struct PublishedReply<'a> {
        #[serde(flatten)]
        message: &'a Message,
        #[serde(skip_serializing_if = "Option::is_none")]
        background: Option<bool>,
        #[serde(flatten)]
        interim: Option<PublishedInterim>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct PublishedInterim {
        interim: bool,
        segment: u32,
        reply_entry_id: String,
    }
    let (turn_id, interim, background) = match origin {
        ReplyOrigin::Chat(id) => (id, None, None),
        ReplyOrigin::Interim(position, entry) => (
            position.turn_id,
            Some(PublishedInterim {
                interim: true,
                segment: position.segment,
                reply_entry_id: entry.to_string(),
            }),
            None,
        ),
        ReplyOrigin::DelegatedReport(id) => (id, None, Some(true)),
        ReplyOrigin::ScheduledTask => (Uuid::new_v4(), None, Some(true)),
    };
    let data = serde_json::to_string(&TurnEvent {
        turn_id,
        data: PublishedReply {
            message: &message,
            background,
            interim,
        },
    })?;
    let event = events::append(tx, bot, "committed", data)?;
    timeline::publish_item(tx, bot, position, true)?;
    match origin {
        ReplyOrigin::Chat(_) | ReplyOrigin::Interim(..) => {}
        ReplyOrigin::ScheduledTask | ReplyOrigin::DelegatedReport(_) => {
            notifications::append_background_result(tx, bot, reply.parts.background_summary())?;
        }
    }
    Ok(Some((event, id)))
}

fn insert_message(
    connection: &Connection,
    bot: Uuid,
    role: Role,
    text: &str,
) -> rusqlite::Result<i64> {
    connection.query_row(
        "INSERT INTO messages (id, bot_id, role, text)
         VALUES ((SELECT high_water + 1 FROM message_order WHERE one = 1), ?1, ?2, ?3)
         RETURNING id",
        params![bot.as_bytes().as_slice(), role as i64, text],
        |row| row.get(0),
    )
}
