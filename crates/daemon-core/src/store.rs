mod approvals;
pub(crate) use approvals::revision as approval_revision;
pub mod autonomous_tasks;
mod bot_computer;
mod card_history;
mod card_responses;
pub mod collaboration;
mod connection;
mod credential_requests;
mod devices;
pub mod events;
pub(crate) use events::bot_exists;
mod deletion;
pub mod knowledge;
pub use deletion::PendingDeletion;
mod library;
pub(crate) mod mcp;
pub mod notifications;
mod observations;
mod previews;
mod recall_index;
pub mod recovery;
pub mod scheduled_tasks;
pub mod schema;
mod search;
mod subagents;
pub mod timeline;
pub mod vault;
pub mod web_search;
pub mod work;

#[cfg(test)]
mod deletion_tests;
#[cfg(test)]
mod startup_tests;

pub use card_responses::{Rejection as CardRejection, Submission as CardSubmission};
pub use devices::Device;
pub(crate) use events::PendingDesktopConsent;
pub use events::{
    ActivityStart, ConversationEvent, LiveReply, ReplyFragment, ReplySegment, TurnEvent,
};
pub use notifications::LiveEvent;
pub use previews::{ConversationPreview, PreviewStatus};
pub use search::{MessageMatch, MessageSearchPage, SearchKind};
pub use subagents::SubagentFailure;
pub use timeline::{ConversationSnapshot, ConversationTimelinePage, InvalidTimelineItem};

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};
use chrono_tz::Tz;
use metheus_protocol::library::LibraryChanged;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use crate::attachments::{self, Metadata, Stored, Submission};
use crate::cards::{CardPart, CardResponse};
use crate::reply_entry_id::ReplyEntryId;
use crate::settings::providers::{
    self, DiscoveryInput, DiscoveryTarget, Error as ProviderError, Mutation, PreparedSave,
    SaveInput, Status as ProviderStatus,
};
use crate::settings::{ModelAdmissionSnapshot, Settings, SettingsStatus, SettingsUpdate, Update};
use crate::shutdown::Shutdown;
use crate::user_memory::{self, CurrentMemory, MemoryWrite, Proposal};

pub use observations::{HistoricalMessage, MemoryActivation, MemorySnapshot, Observation};

use work::UserMessageSource;

/// Wire type for flags that Serde omits when false.
#[cfg(feature = "specta")]
pub(crate) struct JsonTrue;

#[cfg(feature = "specta")]
impl specta::Type for JsonTrue {
    fn definition(_: &mut specta::Types) -> specta::datatype::DataType {
        specta_typescript::define("true").into()
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Bot {
    pub id: Uuid,
    pub name: String,
    pub duties: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<Box<BotAvatar>>,
    #[serde(rename = "allowAutonomousTaskCreation")]
    pub allow_autonomous_task_creation: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "specta", specta(type = JsonTrue))]
    pub pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space: Option<Uuid>,
}

/// A named Space. Home is represented by an absent Space on a Bot.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Space {
    pub id: Uuid,
    pub name: String,
}

/// Resolved visual choices. Artwork and playback state belong to the client.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct BotAvatar {
    pub style: String,
    pub seed: String,
    pub palette: String,
    pub colors: HashMap<String, String>,
    pub variants: HashMap<String, String>,
    pub personality: AvatarPersonality,
}

/// Visual motion style of a Bot Avatar. This choice has no effect on Bot duties or decisions.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum AvatarPersonality {
    Calm,
    Curious,
    Playful,
    Focused,
    Energetic,
    Sleepy,
}

#[cfg(any(test, feature = "test-util"))]
#[derive(Serialize)]
pub struct Conversation {
    pub(crate) bot: Bot,
    pub(crate) messages: Vec<Message>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct Message {
    #[cfg_attr(feature = "specta", specta(type = specta_typescript::Number))]
    pub id: i64,
    pub role: Role,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Metadata>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<metheus_protocol::library::LibraryCitation>,
    #[serde(rename = "sourceLinks", skip_serializing_if = "Vec::is_empty")]
    pub source_links: Vec<metheus_protocol::library::SourceLink>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<CardPart>,
    #[serde(rename = "cardResponse", skip_serializing_if = "Option::is_none")]
    pub card_response: Option<CardResponse>,
}

impl Message {
    const COLUMNS: &str = "m.id, m.role, m.text,
        (SELECT cards FROM message_cards WHERE message_id = m.id),
        (SELECT response FROM card_responses WHERE message_id = m.id),
        (SELECT citations FROM message_citations WHERE message_id = m.id)";

    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let id = row.get(0)?;
        let mut citations = Vec::new();
        let mut source_links = Vec::new();
        for reference in
            card_responses::read_json::<Vec<knowledge::ReplyReference>>(row, 5)?.unwrap_or_default()
        {
            match reference {
                knowledge::ReplyReference::Citation(citation) => citations.push(citation),
                knowledge::ReplyReference::Source { link, .. } => source_links.push(link),
            }
        }
        Ok(Self {
            id,
            role: row.get(1)?,
            text: row.get(2)?,
            attachments: Vec::new(),
            cards: card_responses::read_cards(row, 3, id)?.unwrap_or_default(),
            card_response: card_responses::read_json(row, 4)?,
            citations,
            source_links,
        })
    }

    fn from_action(id: i64, response: CardResponse) -> Self {
        Self {
            id,
            role: Role::User,
            text: String::new(),
            attachments: Vec::new(),
            cards: Vec::new(),
            card_response: Some(response),
            citations: Vec::new(),
            source_links: Vec::new(),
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
pub struct Reply {
    pub text: String,
    pub parts: ReplyParts,
}

impl Reply {
    pub fn is_empty(&self) -> bool {
        self.parts.is_empty() && self.text.trim().is_empty()
    }

    pub(crate) fn is_update_only(&self) -> bool {
        self.text.trim().is_empty()
            && self.parts.cards.is_empty()
            && self.parts.attachments.is_empty()
            && !self.parts.updates.is_empty()
    }

    pub fn is_image_only(&self) -> bool {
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

#[cfg(any(test, feature = "test-util"))]
impl From<&str> for Reply {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// Reply attachments and card payloads staged together with the assistant text.
#[derive(Default)]
pub struct ReplyParts {
    pub evidence: knowledge::LibraryEvidence,
    pub attachments: Vec<knowledge::assets::StagedFile>,
    pub cards: Vec<CardPart>,
    /// Replacements for committed cards, published at their original positions.
    pub updates: Vec<CardPart>,
}

impl ReplyParts {
    pub fn is_empty(&self) -> bool {
        self.attachments.is_empty() && self.cards.is_empty() && self.updates.is_empty()
    }

    fn has_blocking_card(&self) -> bool {
        self.cards.iter().any(CardPart::is_blocking)
    }

    fn background_summary(&self) -> Option<&str> {
        self.cards
            .iter()
            .find(|card| card.is_blocking())
            .or_else(|| self.cards.first())
            .and_then(|card| card.description_lines().next())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Role {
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

pub enum History {
    Restore,
    Live,
}

pub struct RestoredConversation {
    pub bot: Bot,
}

pub enum MessageInput {
    Text {
        request_id: Option<Uuid>,
        text: String,
        submissions: Vec<Submission>,
    },
    Card(CardSubmission),
}

/// Only text and composed card actions have their own chat message.
#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(untagged)]
pub enum Receipt {
    Message(Message),
    Question {
        #[cfg_attr(feature = "specta", specta(type = specta_typescript::Number))]
        id: i64,
        #[serde(rename = "cardResponse")]
        card_response: CardResponse,
    },
}

impl Receipt {
    pub(crate) fn from_card_response(id: i64, response: CardResponse) -> Self {
        if response.group_id().is_none() {
            Self::Question {
                id,
                card_response: response,
            }
        } else {
            Self::Message(Message::from_action(id, response))
        }
    }
}

pub enum Admission {
    BotNotFound,
    AttachmentNotFound,
    Unconfigured,
    CardRejected(CardRejection),
    Replay(Receipt),
    Accepted {
        history: Option<Box<RestoredConversation>>,
        message_id: i64,
        text: String,
        card_response: Option<CardResponse>,
        attachments: Vec<attachments::PromptAttachment>,
        desktop: Option<Uuid>,
        model: ModelAdmissionSnapshot,
        execution: ActiveExecution,
    },
}

/// Holds an admission through terminal settlement, including runtimes without a work row.
#[derive(Debug)]
pub struct ActiveExecution(Arc<AtomicUsize>);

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
    library: library::Library,
    cleaning: HashSet<Uuid>,
    scheduled_pauses: Arc<bot_computer::Pauses>,
    settings: Settings,
    web_search_configured: bool,
    active_executions: Arc<AtomicUsize>,
    pending_approvals: HashMap<Uuid, approvals::Pending>,
    pending_credential_requests: HashMap<Uuid, credential_requests::Pending>,
    // Monotonic expiries never survive daemon restart. Keys include the
    // directory authorization, which changes even on in-place grant rotation.
    mcp_indexes: HashMap<Uuid, mcp::IndexState>,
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
pub struct Store {
    db: Arc<connection::Slot>,
    library_workers: Arc<tokio::sync::Semaphore>,
    library_transfers: Arc<tokio::sync::Semaphore>,
    library_quota: u64,
    library_provider: Option<Arc<dyn knowledge::EmbeddingProvider>>,
    library_ocr: Option<knowledge::ocr::HostOcr>,
    library_vision: Arc<knowledge::transcription::Requests>,
    library_changes: Arc<tokio::sync::Notify>,
    library_cleanup: Arc<tokio::sync::Notify>,
    library_events: broadcast::Sender<LibraryChanged>,
    vault_key: vault::KeySource,
    user_memory: CurrentMemory,
    desktop_devices: watch::Sender<Arc<[Device]>>,
    changes: watch::Sender<u64>,
    pub(crate) mcp_directory_changes: watch::Sender<()>,
    pub(crate) collaboration_policy_changes: watch::Sender<()>,
    pub(crate) scheduled_pauses: Arc<bot_computer::Pauses>,
    live: Arc<events::LiveReplies>,
    shutdown: Shutdown,
    effect_recovery: Arc<recovery::dispatch::EffectRecovery>,
    before_memory_snapshot: Option<Arc<dyn Fn(Uuid) + Send + Sync>>,
    pub activities: crate::logging::Activities,
}

impl Store {
    fn recover_pending_requests_and_effects(connection: &mut Connection) -> Result<()> {
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("begin startup recovery")?;
        approvals::expire_on_restart(&tx).context("recover Bot approval requests")?;
        credential_requests::expire_on_restart(&tx).context("recover Credential Requests")?;
        timeline::expire_help(&tx).context("expire interrupted Bot Computer requests")?;
        recovery::recover_guards(&tx).context("recover external effect guards")?;
        tx.commit().context("commit startup recovery")
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn open(path: &std::path::Path) -> Result<Self, schema::OpenError> {
        let key = vault::KeySource::Fixture;
        Self::recover_on_startup(
            schema::open(path)?,
            schema::open_knowledge_in_memory()?,
            key,
        )
        .map_err(schema::OpenError::OpenFailed)
    }

    /// Recovers persisted runtime state after both databases pass schema checks.
    ///
    /// # Errors
    /// Returns an error if recovery or loading the Store's runtime state fails.
    pub fn recover_on_startup(
        mut connection: Connection,
        knowledge: Connection,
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
        // Invalidate queued search results on any directory write, including
        // cascading removals and same-revision grant rotations. A rollback
        // conservatively requires a new search. No second SQLite read on Rig.
        let mcp_directory_changes = watch::Sender::new(());
        let changed = mcp_directory_changes.clone();
        let collaboration_policy_changes = watch::Sender::new(());
        let policy = collaboration_policy_changes.clone();
        connection.update_hook(Some(move |action, _: &str, table: &str, _| {
            if table == "mcp_directory" {
                changed.send_replace(());
            }
            // A hint only. The writer checks committed state on a fresh lease,
            // including after a rollback. Inserts cannot revoke an existing Bot or pairing.
            if table == "bot_approval_settings"
                || (matches!(table, "bots" | "paired_devices")
                    && action == rusqlite::hooks::Action::SQLITE_UPDATE)
            {
                policy.send_replace(());
            }
        }));
        let scheduled_pauses = Arc::new(bot_computer::Pauses::load(&connection)?);
        let library_events = broadcast::Sender::new(256);
        let library = library::Library::new(knowledge, &library_events)?;
        Ok(Self {
            scheduled_pauses: scheduled_pauses.clone(),
            mcp_directory_changes,
            collaboration_policy_changes,
            desktop_devices: watch::Sender::new(devices::paired_devices(&connection)?.into()),
            library_workers: Arc::new(tokio::sync::Semaphore::new(knowledge::WORKER_LIMIT)),
            library_transfers: Arc::new(tokio::sync::Semaphore::new(2)),
            library_quota: 512 * 1024 * 1024,
            library_provider: None,
            library_ocr: knowledge::ocr::detect(),
            library_vision: Arc::new(knowledge::transcription::Requests::from_env()?),
            library_changes: Arc::new(tokio::sync::Notify::new()),
            library_cleanup: Arc::new(tokio::sync::Notify::new()),
            library_events,
            db: Arc::new(connection::Slot::new(Database {
                scheduled_pauses,
                web_search_configured: web_search::configured(&connection),
                connection,
                library,
                cleaning: HashSet::new(),
                settings,
                active_executions: Arc::default(),
                pending_approvals: HashMap::new(),
                pending_credential_requests: HashMap::new(),
                mcp_indexes: HashMap::new(),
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

    /// Pin the current selection when the runtime starts a foreground Turn.
    pub fn foreground_model(&self) -> Result<Option<ModelAdmissionSnapshot>> {
        Ok(self.db.checkout()?.settings.admission_snapshot())
    }

    /// Serialize detached runtime admission with selection changes.
    pub fn admit_execution(&self) -> ActiveExecution {
        let db = self
            .db
            .checkout()
            .expect("execution requires a healthy Store");
        ActiveExecution::admit(&db.active_executions)
    }

    pub fn shutdown(&self) -> &Shutdown {
        &self.shutdown
    }

    pub async fn drain(&self) {
        self.shutdown().close_storage();
        let db = self.db.clone();
        // A cancelled async caller can leave its blocking SQLite operation in progress.
        let checkpoint = tokio::task::spawn_blocking(move || -> Result<()> {
            let db = db.checkout()?;
            db.library.assert_idle();
            // Admission is closed. External readers must not consume the shutdown budget.
            db.connection.busy_timeout(std::time::Duration::ZERO)?;
            let busy: bool =
                db.connection
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
            if busy {
                tracing::warn!("SQLite WAL checkpoint busy during shutdown");
            }
            Ok(())
        })
        .await;
        if !matches!(checkpoint, Ok(Ok(()))) {
            tracing::warn!("SQLite WAL checkpoint failed during shutdown");
        }
    }

    /// Calls the hook on the snapshot worker before it acquires the database lock.
    #[cfg(any(test, feature = "test-util"))]
    pub fn with_memory_snapshot_hook(
        mut self,
        before: impl Fn(Uuid) + Send + Sync + 'static,
    ) -> Self {
        self.before_memory_snapshot = Some(Arc::new(before));
        self
    }

    pub async fn settings(&self) -> Result<SettingsStatus> {
        self.run(|db| Ok(db.settings.status())).await
    }

    pub async fn update_settings(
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

    pub async fn provider_status(&self) -> Result<ProviderStatus, ProviderError> {
        self.run(|db| Ok(providers::status(&db.connection)?))
            .await
            .map_err(Into::into)
    }

    pub async fn prepare_provider_discovery(
        &self,
        input: DiscoveryInput,
    ) -> Result<DiscoveryTarget, ProviderError> {
        self.run(move |db| Ok(providers::prepare_discovery(&db.connection, input)))
            .await?
    }

    pub async fn prepare_provider_save(
        &self,
        id: Option<Uuid>,
        input: SaveInput,
    ) -> Result<PreparedSave, ProviderError> {
        self.run(move |db| Ok(providers::prepare_save(&db.connection, id, input)))
            .await?
    }

    pub async fn mutate_provider(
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

    pub async fn list_spaces(&self) -> Result<Vec<Space>> {
        self.run(|db| {
            let mut statement = db
                .connection
                .prepare_cached("SELECT id, name FROM spaces ORDER BY position")?;
            Ok(statement
                .query_map([], |row| {
                    Ok(Space {
                        id: Uuid::from_bytes(row.get(0)?),
                        name: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn create_space(&self, name: String) -> Result<Space> {
        let store = self.clone();
        self.run(move |db| {
            let id = Uuid::new_v4();
            db.connection.execute(
                "INSERT INTO spaces (id, name) VALUES (?1, ?2)",
                params![id.as_bytes(), name],
            )?;
            store.bot_list_changed();
            Ok(Space { id, name })
        })
        .await
    }

    pub async fn rename_space(&self, id: Uuid, name: String) -> Result<Space> {
        let store = self.clone();
        self.run(move |db| {
            let changed = db.connection.execute(
                "UPDATE spaces SET name = ?2 WHERE id = ?1",
                params![id.as_bytes(), name],
            )?;
            anyhow::ensure!(changed != 0, UnknownSpace);
            store.bot_list_changed();
            Ok(Space { id, name })
        })
        .await
    }

    pub async fn delete_space(&self, id: Uuid) -> Result<()> {
        let store = self.clone();
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            check_space(&tx, Some(id))?;
            // Positions start at one and include hidden Pinned Bots in both lists.
            let end: i64 = tx.query_row(
                "SELECT coalesce(max(position), 0) FROM bots WHERE space IS NULL",
                [],
                |row| row.get(0),
            )?;
            tx.execute(
                "UPDATE bots SET space = NULL, position = position + ?2 WHERE space = ?1",
                params![id.as_bytes(), end],
            )?;
            tx.execute("DELETE FROM spaces WHERE id = ?1", [id.as_bytes()])?;
            tx.commit()?;
            store.bot_list_changed();
            Ok(())
        })
        .await
    }

    pub async fn create_bot(&self, name: String) -> Result<Bot> {
        self.create_bot_with_avatar(name, None, None).await
    }

    /// Stores a new Bot and its optional avatar selection in a single write.
    ///
    /// # Errors
    ///
    /// Returns an error if the avatar cannot be serialized or the store cannot save the Bot.
    pub async fn create_bot_with_avatar(
        &self,
        name: String,
        avatar: Option<BotAvatar>,
        space: Option<Uuid>,
    ) -> Result<Bot> {
        let store = self.clone();
        self.run(move |db| {
            let id = Uuid::new_v4();
            let tx = db.connection.transaction()?;
            check_space(&tx, space)?;
            tx.execute(
                "INSERT INTO bots (id, name, avatar, space, position)
                 SELECT ?1, ?2, ?3, ?4, coalesce(max(position), 0) + 1 FROM bots WHERE space IS ?4",
                params![
                    id.as_bytes().as_slice(),
                    name,
                    avatar.as_ref().map(serde_json::to_string).transpose()?,
                    space.as_ref().map(Uuid::as_bytes),
                ],
            )?;
            tx.commit()?;
            store.live.register_bot(id);
            store.bot_list_changed();
            Ok(Bot {
                id,
                name,
                duties: None,
                avatar: avatar.map(Box::new),
                allow_autonomous_task_creation: true,
                pinned: false,
                space,
            })
        })
        .await
    }

    fn bot_list_changed(&self) {
        self.changes
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    pub async fn list_bots(&self) -> Result<Vec<Bot>> {
        self.run(|db| {
            let mut statement = db.connection.prepare_cached(&format!(
                "SELECT {BOT_COLUMNS} FROM bots ORDER BY pin_position NULLS LAST,
                 (SELECT position FROM spaces WHERE id = bots.space), position"
            ))?;
            Ok(statement
                .query_map([], read_bot)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn update_bot(&self, id: Uuid, update: BotUpdate) -> Result<Option<Bot>> {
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
            if let Some(avatar) = update.avatar {
                tx.execute(
                    "UPDATE bots SET avatar = ?2 WHERE id = ?1",
                    params![key, serde_json::to_string(&avatar)?],
                )?;
                bot.avatar = Some(Box::new(avatar));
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
            if let Some(placement) = update.pin {
                place_pin(&tx, id, placement)?;
                bot.pinned = matches!(placement, PinPlacement::Pin { .. });
            }
            if let Some(placement) = update.space {
                bot.space = place_in_space(&tx, id, placement)?;
            }
            events::append(&tx, id, "bot", serde_json::to_string(&bot)?)?;
            tx.commit()?;
            store.events_changed();
            Ok(Some(bot))
        })
        .await
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) async fn delete_bot(&self, bot: Uuid) -> Result<bool> {
        Ok(self.delete_bot_data(bot).await?.is_some())
    }

    pub(crate) async fn delete_bot_data(
        &self,
        bot: Uuid,
    ) -> Result<Option<Vec<collaboration::Scheduled>>> {
        let store = self.clone();
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            if !events::bot_exists(&tx, bot)? {
                return Ok(None);
            }
            let key = bot.as_bytes();
            // Purge FTS5 rows and rebuild the index before deleting messages so SQLite
            // secure_delete overwrites every tombstoned term in the FTS shadow tables.
            tx.execute(
                "DELETE FROM recall_fts WHERE rowid IN (SELECT id FROM messages WHERE bot_id = ?1)",
                [key],
            )?;
            tx.execute("INSERT INTO recall_fts(recall_fts) VALUES('rebuild')", [])?;
            // The cascades below remove requests and work but do not own the
            // other participant's Conversation items or their event copies.
            collaboration::retire_participant(&tx, bot)?;
            knowledge::purge_source_links(&tx, bot)?;
            // Existing databases require an explicit message delete before removing the Bot.
            tx.execute("DELETE FROM messages WHERE bot_id = ?1", [key])?;
            anyhow::ensure!(
                tx.execute("DELETE FROM bots WHERE id = ?1", [key])? == 1,
                "Bot deletion interrupted"
            );
            tx.execute("INSERT INTO pending_profile_deletions VALUES (?1)", [key])?;
            tx.execute("INSERT INTO pending_library_deletions VALUES (?1)", [key])?;
            let schedule = collaboration::active(&tx)?;
            tx.commit()?;
            store.live.discard_bot(bot);
            // Reserve cleanup until the runtime hands off to the profile worker.
            // No retry can observe committed markers before this lease ends.
            db.cleaning.insert(bot);
            store.activities.discard_bot(bot);
            store.bot_list_changed();
            store.events_changed();
            db.library.publish_deletion(bot, &store.library_events);
            db.finish_library_deletion(bot);
            Ok(Some(schedule))
        })
        .await
    }

    #[cfg(any(test, feature = "test-util"))]
    pub async fn conversation(&self, bot: Uuid) -> Result<Option<Conversation>> {
        Ok(self
            .conversation_snapshot(bot)
            .await?
            .map(ConversationSnapshot::into_conversation))
    }

    /// Configure the per-Bot byte quota before sharing the Store with workers.
    #[must_use]
    pub fn with_library_quota(mut self, bytes: u64) -> Self {
        self.library_quota = bytes;
        self
    }

    /// Resolve a paired download, including message rows whose bytes live on disk.
    pub async fn attachment(&self, bot: Uuid, id: Uuid) -> Result<Option<Stored>> {
        self.knowledge_index(bot).asset(id).await
    }

    /// Local Conversation access alone does not authorize private Library downloads.
    pub async fn message_attachment(&self, bot: Uuid, id: Uuid) -> Result<Option<Stored>> {
        let message = self
            .run(move |db| Ok(attachments::for_bot(&db.connection, bot, id)?))
            .await?;
        if !message {
            return Ok(None);
        }
        self.attachment(bot, id).await
    }

    /// Recover a receipt when a repeated request fails new-message validation.
    pub async fn message_receipt(&self, bot: Uuid, request_id: Uuid) -> Result<Option<Message>> {
        let index = self.knowledge_index(bot);
        self.run(move |db| {
            let receipt = message_receipt(&db.connection, bot, request_id)?;
            if receipt
                .as_ref()
                .is_some_and(|message| !message.attachments.is_empty())
            {
                index.publish_submissions(&db.connection, &mut db.library);
            }
            Ok(receipt)
        })
        .await
    }

    pub async fn pending_dispatch(&self, bot: Uuid) -> Result<Option<work::PendingDispatch>> {
        self.run(move |db| work::pending_dispatch(&db.connection, bot))
            .await
    }

    pub async fn accept_message(
        &self,
        bot: Uuid,
        input: MessageInput,
        desktop: Option<Uuid>,
        history: History,
    ) -> Result<Admission> {
        let index = self.knowledge_index(bot);
        let admission = self
            .run(move |db| {
                let transaction = db.connection.transaction()?;
                let receipt = match &input {
                    MessageInput::Text { request_id: Some(id), .. } => {
                        message_receipt(&transaction, bot, *id)?
                    }
                    MessageInput::Text { request_id: None, .. } => None,
                    MessageInput::Card(submitted) => {
                        if let Some((receipt, fingerprint)) = card_responses::receipt(&transaction, bot, submitted.request_id)? {
                            if fingerprint != Some(submitted.fingerprint(&transaction)?) {
                                return Ok(Admission::CardRejected(CardRejection::RequestConflict));
                            }
                            return Ok(Admission::Replay(receipt));
                        }
                        None
                    }
                };
                if let Some(receipt) = receipt {
                    drop(transaction);
                    if !receipt.attachments.is_empty() {
                        index.publish_submissions(&db.connection, &mut db.library);
                    }
                    return Ok(Admission::Replay(Receipt::Message(receipt)));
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
                        let revision = submitted.revision();
                        let fingerprint = submitted.fingerprint(&transaction)?;
                        match card_responses::resolve(&transaction, bot, submitted)? {
                            Ok(response) => (
                                None,
                                String::new(),
                                Vec::new(),
                                Some((request_id, response, revision, fingerprint)),
                            ),
                            Err(reason) => return Ok(Admission::CardRejected(reason)),
                        }
                    }
                };
                let Some(attachments) = db.library.resolve_submissions(&transaction, bot, submissions)? else {
                    return Ok(Admission::AttachmentNotFound);
                };
                let question = card.as_ref().is_some_and(|(_, resolved, _, _)| {
                    resolved.response.group_id().is_none()
                });
                let message_id = if question {
                    // The inbox needs a durable input ID for ordered delivery and retries.
                    // A question answer belongs to the original card, never a new chat message.
                    insert_input(&transaction, bot, QUESTION_INPUT, "")?
                } else {
                    let id = insert_message(&transaction, bot, Role::User, &text)?;
                    timeline::insert_message(&transaction, bot, id, false)?;
                    id
                };
                if let Some(request_id) = request_id {
                    transaction.execute(
                        "INSERT INTO message_requests (message_id, bot_id, request_id) VALUES (?1, ?2, ?3)",
                        params![message_id, bot.as_bytes(), request_id.as_bytes()],
                    )?;
                }
                attachments::submit_all(&transaction, bot, message_id, &attachments)?;
                let card_response = if let Some((request_id, resolved, revision, fingerprint)) = card {
                    let response = &resolved.response;
                    transaction.execute(
                        "INSERT INTO card_responses (message_id, bot_id, request_id, response, displayed_revision, request_fingerprint)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            message_id,
                            bot.as_bytes(),
                            request_id.as_bytes(),
                            serde_json::to_string(response)?,
                            revision,
                            fingerprint,
                        ],
                    )?;
                    timeline::answer_card(&transaction, bot, &resolved, message_id)?;
                    if question {
                        Some(resolved.response)
                    } else {
                        let message = Message::from_action(message_id, resolved.response);
                        events::append(&transaction, bot, "message", serde_json::to_string(&message)?)?;
                        message.card_response
                    }
                } else {
                    timeline::skip_cards(&transaction, bot)?;
                    collaboration::supersede_proposals(&transaction, bot)?;
                    None
                };
                work::admit(&transaction, UserMessageSource { bot, message_id })?;
                if let Some(sender) = desktop {
                    transaction.execute(
                        "INSERT INTO desktop_work (message_id, sender) VALUES (?1, ?2)",
                        params![message_id, sender.as_bytes()],
                    )?;
                }
                let execution = ActiveExecution::admit(&db.active_executions);
                transaction.commit()?;
                if !attachments.is_empty() {
                    index.publish_submissions(&db.connection, &mut db.library);
                }
                let attachments = db.library.prompt_attachments(&db.connection, bot, attachments);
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

    /// The committed event doubles as the durable receipt for this accepted assistant entry.
    pub(crate) async fn commit_interim_reply(
        &self,
        bot: Uuid,
        position: ReplySegment,
        entry: ReplyEntryId,
        mut reply: Reply,
    ) -> Result<(ConversationEvent, i64)> {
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
                reply
                    .parts
                    .evidence
                    .bind(&mut reply.text, bot, &tx, &mut db.library)?;
                let committed = settle_reply(
                    &tx,
                    &mut db.library,
                    bot,
                    &reply,
                    ReplyOrigin::Interim(position, entry),
                )?
                .context("interim reply has no text")?;
                tx.commit()?;
                knowledge::assets::StagedFile::publish(reply.parts.attachments, db);
                Ok(committed)
            })
            .await?;
        self.events_changed();
        Ok(committed)
    }

    pub async fn commit_reply(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        reply: Reply,
        duties: Option<crate::duties::Update>,
        work: work::Settlement,
    ) -> Result<(ConversationEvent, i64)> {
        anyhow::ensure!(
            !reply.is_update_only(),
            "updates alone have no new message ID"
        );
        let (event, id, _) = self
            .commit_turn(bot, turn_id, Some(reply), duties, work)
            .await?;
        Ok((event, id.context("expected a committed message")?))
    }

    pub(crate) async fn commit_turn(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        mut reply: Option<Reply>,
        duties: Option<crate::duties::Update>,
        work: work::Settlement,
    ) -> Result<(ConversationEvent, Option<i64>, Option<Option<String>>)> {
        let committed = self
            .run_turn_settlement(bot, turn_id, move |db| {
                let transaction = db.connection.transaction()?;
                let origin = if work.started.is_empty() && !work.reports.is_empty() {
                    ReplyOrigin::DelegatedReport(turn_id)
                } else {
                    ReplyOrigin::Chat(turn_id)
                };
                if let Some(reply) = &reply {
                    for update in &reply.parts.updates {
                        card_history::replace(&transaction, bot, update)?;
                    }
                }
                let (event, id) =
                    if let Some(reply) = reply.as_mut().filter(|reply| !reply.is_update_only()) {
                        reply.parts.evidence.bind(
                            &mut reply.text,
                            bot,
                            &transaction,
                            &mut db.library,
                        )?;
                        let (event, id) =
                            settle_reply(&transaction, &mut db.library, bot, reply, origin)?
                                .context("chat reply has no text or staged parts")?;
                        (event, Some(id))
                    } else {
                        let data = serde_json::json!({ "turnId": turn_id }).to_string();
                        (events::append(&transaction, bot, "settled", data)?, None)
                    };
                let committed_duties = if let Some(update) = duties {
                    autonomous_tasks::save_duties(&transaction, bot, update)?;
                    let profile = restore_conversation(&transaction, bot)?
                        .context("load Bot after saving duties")?;
                    events::append(
                        &transaction,
                        bot,
                        "bot",
                        serde_json::to_string(&profile.bot)?,
                    )?;
                    Some(profile.bot.duties)
                } else {
                    None
                };
                let finished = work::settle(&transaction, bot, work, Some(turn_id), Ok(()))?;
                transaction.commit()?;
                if let Some(reply) = reply {
                    knowledge::assets::StagedFile::publish(reply.parts.attachments, db);
                }
                Ok(((event, id, committed_duties), finished))
            })
            .await?;
        self.events_changed();
        Ok(committed)
    }

    #[cfg(test)]
    pub(crate) async fn settle_reply_without_message(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        duties: Option<crate::duties::Update>,
        work: work::Settlement,
    ) -> Result<ConversationEvent> {
        self.commit_turn(bot, turn_id, None, duties, work)
            .await
            .map(|(event, _, _)| event)
    }

    pub(crate) fn message_time_zone(&self) -> Option<Tz> {
        self.user_memory.time_zone()?.parse().ok()
    }

    pub fn user_memory(&self) -> &CurrentMemory {
        &self.user_memory
    }

    pub async fn remember(
        &self,
        source: UserMessageSource,
        proposal: Proposal,
    ) -> Result<MemoryWrite> {
        let current = self.user_memory.clone();
        self.run(move |db| user_memory::remember(&mut db.connection, &current, source, proposal))
            .await
    }

    pub async fn inspect_memory(&self, key: Option<String>) -> Result<serde_json::Value> {
        self.run(move |db| user_memory::inspect(&db.connection, key.as_deref()))
            .await
    }

    pub async fn forget_memory(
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
        operation: impl FnOnce(&mut Database) -> Result<(T, Vec<i64>)> + Send + 'static,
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
            let mut db = db.checkout()?;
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

pub(crate) fn user_message_text(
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

/// A change to the pin order independent of the Bot's list position.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PinPlacement {
    /// Insert before a current pin or append when the neighbor is absent.
    Pin { before: Option<Uuid> },
    /// Reveal the Bot at its stored list position.
    Unpin {},
}

#[derive(Debug)]
pub struct UnknownSpace;

impl std::fmt::Display for UnknownSpace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Unknown Space")
    }
}

impl std::error::Error for UnknownSpace {}

fn check_space(tx: &Transaction<'_>, space: Option<Uuid>) -> Result<()> {
    if let Some(id) = space {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM spaces WHERE id = ?1)",
            [id.as_bytes()],
            |row| row.get(0),
        )?;
        anyhow::ensure!(exists, UnknownSpace);
    }
    Ok(())
}

/// Place a Bot in the full order of a Space, including its Pinned Bots.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpacePlacement {
    Home { before: Option<Uuid> },
    Space { id: Uuid, before: Option<Uuid> },
}

fn insert_before(order: &mut Vec<Uuid>, bot: Uuid, before: Option<Uuid>) {
    let index = before
        .and_then(|neighbor| order.iter().position(|id| *id == neighbor))
        .unwrap_or(order.len());
    order.insert(index, bot);
}

fn place_in_space(
    tx: &Transaction<'_>,
    bot: Uuid,
    placement: SpacePlacement,
) -> Result<Option<Uuid>> {
    let (space, before) = match placement {
        SpacePlacement::Home { before } => (None, before),
        SpacePlacement::Space { id, before } => (Some(id), before),
    };
    check_space(tx, space)?;
    let key = space.as_ref().map(Uuid::as_bytes);
    let mut order = tx
        .prepare_cached("SELECT id FROM bots WHERE space IS ?1 AND id != ?2 ORDER BY position")?
        .query_map(params![key, bot.as_bytes()], |row| {
            Ok(Uuid::from_bytes(row.get(0)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    insert_before(&mut order, bot, before);
    let mut update =
        tx.prepare_cached("UPDATE bots SET position = ?2, space = ?3 WHERE id = ?1")?;
    for (index, id) in order.iter().enumerate() {
        update.execute(params![id.as_bytes(), index + 1, key])?;
    }
    Ok(space)
}

fn place_pin(tx: &Transaction<'_>, bot: Uuid, placement: PinPlacement) -> Result<()> {
    let mut pins = tx
        .prepare_cached(
            "SELECT id FROM bots WHERE pin_position IS NOT NULL AND id != ?1 ORDER BY pin_position",
        )?
        .query_map([bot.as_bytes()], |row| Ok(Uuid::from_bytes(row.get(0)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match placement {
        PinPlacement::Pin { before } => insert_before(&mut pins, bot, before),
        PinPlacement::Unpin {} => {
            tx.execute(
                "UPDATE bots SET pin_position = NULL WHERE id = ?1",
                [bot.as_bytes()],
            )?;
        }
    }
    let mut update = tx.prepare_cached("UPDATE bots SET pin_position = ?2 WHERE id = ?1")?;
    for (index, id) in pins.iter().enumerate() {
        update.execute(params![id.as_bytes(), index + 1])?;
    }
    Ok(())
}

pub struct BotUpdate {
    pub pin: Option<PinPlacement>,
    pub space: Option<SpacePlacement>,
    pub name: Option<String>,
    pub avatar: Option<BotAvatar>,
    pub allow_autonomous_task_creation: Option<bool>,
}

const BOT_COLUMNS: &str = "id, name, duties, NOT EXISTS (
    SELECT 1 FROM bot_autonomous_tasks_disabled WHERE bot_id = bots.id), avatar, pin_position IS NOT NULL, space";

fn read_bot(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bot> {
    Ok(Bot {
        id: Uuid::from_bytes(row.get(0)?),
        name: row.get(1)?,
        duties: row.get(2)?,
        allow_autonomous_task_creation: row.get(3)?,
        avatar: card_responses::read_json(row, 4)?,
        pinned: row.get(5)?,
        space: row.get::<_, Option<_>>(6)?.map(Uuid::from_bytes),
    })
}

enum ReplyOrigin {
    Chat(Uuid),
    Interim(ReplySegment, ReplyEntryId),
    DelegatedReport(Uuid),
    CollaborationReport(Uuid),
    ScheduledTask,
}

fn settle_reply(
    tx: &Transaction<'_>,
    library: &mut library::Library,
    bot: Uuid,
    reply: &Reply,
    origin: ReplyOrigin,
) -> Result<Option<(ConversationEvent, i64)>> {
    if reply.is_empty() {
        return Ok(None);
    }
    let id = insert_message(tx, bot, Role::Assistant, &reply.text)?;
    let position = timeline::insert_message(tx, bot, id, !reply.parts.has_blocking_card())?;
    let references = reply
        .parts
        .attachments
        .iter()
        .map(|file| Submission::Reference { id: file.id() })
        .collect();
    let metadata = library
        .resolve_submissions(tx, bot, references)?
        .context("Workspace stage is unavailable for this Bot")?;
    attachments::submit_all(tx, bot, id, &metadata)?;
    if !reply.parts.evidence.bound.is_empty() {
        tx.execute(
            "INSERT INTO message_citations (message_id, citations) VALUES (?1, ?2)",
            params![id, serde_json::to_string(&reply.parts.evidence.bound)?],
        )?;
    }
    if !reply.parts.cards.is_empty() {
        tx.execute(
            "INSERT INTO message_cards (message_id, cards) VALUES (?1, ?2)",
            params![id, serde_json::to_string(&reply.parts.cards)?],
        )?;
        let mut insert = tx.prepare_cached(
            "INSERT INTO card_requests (message_id, card_id, group_id, item_key, blocking, repeatable) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for card in &reply.parts.cards {
            for request in card.requests() {
                insert.execute(params![
                    id,
                    card.id().as_bytes(),
                    request.group_id.unwrap_or_default(),
                    request.item_key.unwrap_or_default(),
                    request.blocking,
                    request.repeatable
                ])?;
            }
        }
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
        ReplyOrigin::DelegatedReport(id) | ReplyOrigin::CollaborationReport(id) => {
            (id, None, Some(true))
        }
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
        ReplyOrigin::ScheduledTask
        | ReplyOrigin::DelegatedReport(_)
        | ReplyOrigin::CollaborationReport(_) => {
            notifications::append_background_result(tx, bot, reply.parts.background_summary())?;
        }
    }
    Ok(Some((event, id)))
}

fn message_time(row: &Row<'_>, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    let millis = row.get(index)?;
    DateTime::from_timestamp_millis(millis)
        .ok_or(rusqlite::Error::IntegralValueOutOfRange(index, millis))
}

pub(crate) fn local_time(time: DateTime<Utc>, zone: Option<Tz>) -> String {
    match zone {
        Some(zone) => time.with_timezone(&zone).to_rfc3339(),
        None => time.with_timezone(&Local).to_rfc3339(),
    }
}

fn insert_message(
    connection: &Connection,
    bot: Uuid,
    role: Role,
    text: &str,
) -> rusqlite::Result<i64> {
    insert_input(connection, bot, role as i64, text)
}

// Internal inbox entry, deliberately outside the public chat Role enum.
const QUESTION_INPUT: i64 = 2;

fn insert_input(
    connection: &Connection,
    bot: Uuid,
    kind: i64,
    text: &str,
) -> rusqlite::Result<i64> {
    connection.query_row(
        "INSERT INTO messages (id, bot_id, role, text, created_at)
         VALUES ((SELECT high_water + 1 FROM message_order WHERE one = 1), ?1, ?2, ?3, ?4)
         RETURNING id",
        params![
            bot.as_bytes().as_slice(),
            kind,
            text,
            Utc::now().timestamp_millis()
        ],
        |row| row.get(0),
    )
}
