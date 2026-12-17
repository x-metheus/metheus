//! Ordered Conversation events in the same database as Message History.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use metheus_protocol::conversation::AttachmentWarning;
pub use metheus_protocol::conversation::{
    ActivityKind, ActivityStatus, ActivityStatusUpdate, ActivityStep, ReplyFragment, ReplySegment,
};
use metheus_protocol::{Problem, ProblemBody};
use rusqlite::{Connection, params};
use serde::Serialize;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

mod root_wait_owners;
use super::Store;
use crate::stream_event::StreamEvent;
pub(crate) use root_wait_owners::RootWait;
pub use root_wait_owners::{
    RootApprovalInput, RootBlockerKind, RootBlockingRequest, RootToolCall, RootWaitOwner,
};

pub struct ConversationEvent {
    pub id: i64,
    pub name: String,
    pub data: String,
}

impl From<ConversationEvent> for StreamEvent {
    fn from(event: ConversationEvent) -> Self {
        Self {
            id: Some(event.id),
            name: event.name.into(),
            data: event.data,
        }
    }
}

/// The running replies at subscription time and subsequent live replies.
#[derive(Debug)]
pub struct ReplySubscription {
    pub snapshot: LiveSnapshot,
    pub replies: broadcast::Receiver<LiveReply>,
}

#[derive(Debug, Default)]
pub struct LiveSnapshot {
    pub current_activity: Option<ActivityStatusUpdate>,
    pub native_desktop_consent_pending: bool,
}

#[derive(Debug, Clone)]
pub enum LiveReply {
    ActivityStatus(ActivityStatusUpdate),
    NativeDesktopConsent(bool),
    Unsaved(TurnEvent<ProblemBody>),
}

impl From<LiveReply> for StreamEvent {
    fn from(reply: LiveReply) -> Self {
        match reply {
            LiveReply::ActivityStatus(status) => Self::json(ActivityStatusUpdate::NAME, status),
            LiveReply::NativeDesktopConsent(pending) => {
                Self::json("native_desktop_consent", pending)
            }
            LiveReply::Unsaved(problem) => Self::json("error", problem),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEvent<T> {
    pub(crate) turn_id: Uuid,
    #[serde(flatten)]
    pub(crate) data: T,
}

impl TurnEvent<ProblemBody> {
    pub(crate) fn unsaved(turn_id: Uuid) -> Self {
        Self {
            turn_id,
            data: ProblemBody::new(
                Problem::TurnResultUnsaved,
                "the Agent Daemon could not store the Turn result".into(),
            ),
        }
    }
}

const LIVE_BUFFER: usize = 128;

pub(super) struct LiveReplies {
    bots: Mutex<HashMap<Uuid, BotReplies>>,
}

#[derive(Default)]
struct BotReplies {
    root_waits: root_wait_owners::RootWaits,
    activity: Option<ActivityTurn>,
    pending_desktop_consents: usize,
    replies: Option<broadcast::Sender<LiveReply>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Activity {
    pub kind: ActivityKind,
    pub app: Option<String>,
    pub text: Option<String>,
}

struct ActivityTurn {
    id: Uuid,
    status: Option<Activity>,
    sources: Vec<i64>,
    waiting: bool,
}

impl ActivityTurn {
    fn update(&self) -> ActivityStatusUpdate {
        ActivityStatusUpdate {
            turn_id: self.id,
            text: self.status.as_ref().and_then(|status| status.text.clone()),
            kind: self.status.as_ref().map(|status| status.kind),
            app: self.status.as_ref().and_then(|status| status.app.clone()),
        }
    }
}

impl BotReplies {
    fn snapshot(&self) -> LiveSnapshot {
        LiveSnapshot {
            current_activity: self
                .activity
                .as_ref()
                .filter(|turn| turn.status.is_some())
                .map(ActivityTurn::update),
            native_desktop_consent_pending: self.pending_desktop_consents != 0,
        }
    }

    fn send(&self, frame: LiveReply) {
        if let Some(sender) = &self.replies {
            let _ = sender.send(frame);
        }
    }

    fn clear_activity(&mut self) {
        if let Some(mut turn) = self.activity.take()
            && turn.status.take().is_some()
        {
            self.send(LiveReply::ActivityStatus(turn.update()));
        }
    }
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

    pub(super) fn snapshot(&self, bot: Uuid) -> LiveSnapshot {
        self.bots
            .lock()
            .expect("live replies lock poisoned")
            .get(&bot)
            .map_or_else(LiveSnapshot::default, BotReplies::snapshot)
    }

    pub(super) fn report_consumed(&self, bot: Uuid, finished: &[i64]) {
        if finished.is_empty() {
            return;
        }
        let mut bots = self.bots.lock().expect("live replies lock poisoned");
        if let Some(replies) = bots.get_mut(&bot)
            && let Some(turn) = &mut replies.activity
        {
            turn.sources.retain(|id| !finished.contains(id));
            if turn.waiting && turn.sources.is_empty() {
                replies.clear_activity();
            }
        }
    }

    pub(super) fn settle<T>(&self, bot: Uuid, turn_id: Uuid, result: &Result<(T, Vec<i64>)>) {
        if let Some(replies) = self
            .bots
            .lock()
            .expect("live replies lock poisoned")
            .get_mut(&bot)
        {
            replies.root_waits.settle(turn_id);
            if let Some(turn) = &mut replies.activity
                && turn.id == turn_id
            {
                if let Ok((_, finished)) = result {
                    turn.sources.retain(|id| !finished.contains(id));
                    turn.waiting = true;
                    if turn.sources.is_empty() {
                        replies.clear_activity();
                    }
                } else {
                    replies.clear_activity();
                }
            }
            // Report the failure to active subscribers before they reconnect for a new snapshot.
            if result.is_err()
                && let Some(sender) = replies.replies.take()
            {
                let _ = sender.send(LiveReply::Unsaved(TurnEvent::unsaved(turn_id)));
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

/// How an interactive turn first entered model work.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ActivityStart {
    Message,
    DelegatedReport,
}

/// Tracks native consent for one dispatched desktop request until it is approved or dropped.
pub(crate) struct PendingDesktopConsent {
    changes: watch::Sender<u64>,
    live: Arc<LiveReplies>,
    bot: Uuid,
}

impl Drop for PendingDesktopConsent {
    fn drop(&mut self) {
        let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
        if let Some(replies) = bots.get_mut(&self.bot) {
            replies.pending_desktop_consents -= 1;
            if replies.pending_desktop_consents == 0 {
                replies.send(LiveReply::NativeDesktopConsent(false));
                self.changes.send_modify(|_| {});
            }
        }
    }
}

pub(crate) fn bot_exists(db: &Connection, bot: Uuid) -> rusqlite::Result<bool> {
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
    pub fn watch_events(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub(super) fn events_changed(&self) {
        self.changes.send_modify(|_| {});
    }

    pub async fn bot_exists(&self, bot: Uuid) -> Result<bool> {
        self.run(move |db| Ok(bot_exists(&db.connection, bot)?))
            .await
    }

    /// Capture ephemeral Conversation state and subscribe to changes under the same lock.
    pub fn subscribe_replies(&self, bot: Uuid) -> Option<ReplySubscription> {
        let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
        let replies = bots.get_mut(&bot)?;
        Some(ReplySubscription {
            snapshot: replies.snapshot(),
            replies: replies
                .replies
                .get_or_insert_with(|| broadcast::Sender::new(LIVE_BUFFER))
                .subscribe(),
        })
    }

    /// A new authored turn supersedes the slot. A related report carries the phrase forward.
    pub fn begin_activity(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        sources: Vec<i64>,
        start: ActivityStart,
    ) {
        if sources.is_empty() {
            return;
        }
        let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
        let Some(replies) = bots.get_mut(&bot) else {
            return;
        };
        if let Some(turn) = &mut replies.activity {
            if turn.id == turn_id {
                turn.sources.extend(sources);
                return;
            }
            if start == ActivityStart::DelegatedReport {
                if turn.sources.iter().any(|source| sources.contains(source)) {
                    turn.id = turn_id;
                    turn.waiting = false;
                    turn.sources.extend(sources);
                    if turn.status.is_some() {
                        let update = turn.update();
                        replies.send(LiveReply::ActivityStatus(update));
                    }
                }
                return;
            }
        }
        replies.clear_activity();
        replies.activity = Some(ActivityTurn {
            id: turn_id,
            status: None,
            sources,
            waiting: false,
        });
    }

    pub fn publish_activity_status(&self, bot: Uuid, turn_id: Uuid, status: Activity) -> bool {
        let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
        let Some(replies) = bots.get_mut(&bot) else {
            return false;
        };
        let Some(turn) = replies
            .activity
            .as_mut()
            .filter(|turn| turn.id == turn_id && !turn.waiting)
        else {
            return false;
        };
        if turn.status.as_ref() != Some(&status) {
            turn.status = Some(status);
            let update = turn.update();
            replies.send(LiveReply::ActivityStatus(update));
        }
        true
    }

    pub(crate) fn begin_desktop_consent(&self, bot: Uuid) -> Option<PendingDesktopConsent> {
        let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
        let replies = bots.get_mut(&bot)?;
        replies.pending_desktop_consents += 1;
        if replies.pending_desktop_consents == 1 {
            replies.send(LiveReply::NativeDesktopConsent(true));
            self.events_changed();
        }
        Some(PendingDesktopConsent {
            changes: self.changes.clone(),
            live: self.live.clone(),
            bot,
        })
    }

    pub async fn events_after(&self, bot: Uuid, after: i64) -> Result<Vec<ConversationEvent>> {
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

    pub(crate) async fn record_attachment_warning(
        &self,
        bot: Uuid,
        warning: AttachmentWarning,
    ) -> Result<ConversationEvent> {
        let data = serde_json::to_string(&warning)?;
        let event = self
            .run(move |db| append(&db.connection, bot, AttachmentWarning::NAME, data))
            .await?;
        self.events_changed();
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::reply_entry_id::ReplyEntryId;
    use crate::store::{
        Role, timeline,
        work::{DelegationId, Report, ReportCoverage, Settlement, SubagentId, UserMessageSource},
    };

    #[tokio::test]
    async fn parallel_root_approvals_release_only_their_own_call() {
        use crate::approvals::{
            Check, Decision, Mode, Proposal, ReviewArguments, Settings, Target, authorize_repeat,
        };
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let mut changes = store.watch_root_waits(bot).unwrap();
        let owner = |turn_id| RootWaitOwner {
            bot_id: bot,
            turn_id,
            call_id: Uuid::new_v4(),
        };
        let first = owner(Uuid::new_v4());
        let second = owner(first.turn_id);
        let newer = owner(Uuid::new_v4());
        let ask = |owner| {
            let store = store.clone();
            let call = store.root_tool_call(owner);
            tokio::spawn(call.scope(async move {
                let proposal = Proposal {
                    bot,
                    source: None,
                    target: Target::daemon_host(Uuid::new_v4()),
                    tool: "read".into(),
                    operation: "notes.txt".into(),
                    display: None,
                    arguments: ReviewArguments::WorkspaceRead(
                        metheus_protocol::operation::ReadArgs {
                            path: "notes.txt".into(),
                            offset: None,
                            limit: None,
                        },
                    ),
                };
                authorize_repeat(&store, proposal, Check::bot_exists(bot))
                    .await
                    .unwrap()
                    .is_some()
            }))
        };
        async fn changed(changes: &mut watch::Receiver<()>) {
            tokio::time::timeout(std::time::Duration::from_secs(5), changes.changed())
                .await
                .unwrap()
                .unwrap();
        }
        let a = ask(first);
        changed(&mut changes).await;
        let request = store.root_waits(bot)[&first];
        assert_eq!(request.kind, RootBlockerKind::Approval);
        let b = ask(second);
        changed(&mut changes).await;
        assert_eq!(store.root_waits(bot).len(), 2);
        assert!(
            store
                .resolve_approval(bot, request.request_id, Decision::Deny, None)
                .await
                .unwrap()
        );
        assert!(!a.await.unwrap());
        changed(&mut changes).await;
        assert_eq!(store.root_waits(bot).keys().collect::<Vec<_>>(), [&second]);
        let c = ask(newer);
        changed(&mut changes).await;
        store.live.settle(bot, first.turn_id, &Ok(((), vec![])));
        changed(&mut changes).await;
        b.abort();
        assert!(b.await.unwrap_err().is_cancelled());
        assert!(!changes.has_changed().unwrap());
        assert_eq!(store.root_waits(bot).keys().collect::<Vec<_>>(), [&newer]);
        c.abort();
        assert!(c.await.unwrap_err().is_cancelled());
        changed(&mut changes).await;
        assert!(store.root_waits(bot).is_empty());

        let expired = ask(owner(newer.turn_id));
        changed(&mut changes).await;
        store
            .save_bot_permissions(Settings::new(Mode::RunAll, vec![], vec![]))
            .await
            .unwrap();
        assert!(!expired.await.unwrap());
        changed(&mut changes).await;
        assert!(store.root_waits(bot).is_empty());

        let deleted = ask(owner(newer.turn_id));
        changed(&mut changes).await;
        assert!(store.delete_bot(bot).await.unwrap());
        assert!(store.root_waits(bot).is_empty());
        assert!(changes.changed().await.is_err());
        deleted.abort();
        let _ = deleted.await;
    }

    #[tokio::test]
    async fn interactive_status_survives_waiting_and_only_the_owner_can_update_or_clear_it() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let source = store
            .run(move |db| {
                let message_id = super::super::insert_message(
                    &db.connection,
                    bot,
                    Role::User,
                    "Review the report",
                )?;
                let source = UserMessageSource { bot, message_id };
                timeline::insert_message(&db.connection, bot, message_id, false)?;
                super::super::work::admit(&db.connection, source)?;
                Ok(source)
            })
            .await
            .unwrap();
        let first = Uuid::new_v4();
        store
            .start_work(bot, first, vec![source], vec![])
            .await
            .unwrap();
        let report = Report {
            agent: SubagentId(Uuid::new_v4()),
            request: DelegationId(Uuid::new_v4()),
        };
        store.add_delegation(source, first, report).await.unwrap();

        let scheduled = Uuid::new_v4();
        let report_turn = Uuid::new_v4();
        let latest = Uuid::new_v4();
        let mut subscription = store.subscribe_replies(bot).unwrap();
        let phrase = "Reviewing the report";
        store.begin_activity(bot, first, vec![source.message_id], ActivityStart::Message);
        assert!(store.publish_activity_status(bot, first, reading(phrase)));
        expect_status(&mut subscription, first, Some(phrase));
        assert!(!store.publish_activity_status(bot, scheduled, reading("Background run")));
        store.live.settle(bot, scheduled, &Ok(((), vec![])));
        store
            .commit_reply(
                bot,
                first,
                "I asked for a second review.".into(),
                None,
                Settlement {
                    started: vec![source.message_id],
                    ..Settlement::default()
                },
            )
            .await
            .unwrap();
        let waiting =
            serde_json::to_value(store.conversation_snapshot(bot).await.unwrap()).unwrap();
        assert_eq!(waiting["work"][0]["status"], "waiting");
        assert_eq!(
            waiting["activityStatus"],
            json!({"turnId": first, "text": phrase, "kind":"reading"})
        );
        assert!(matches!(
            subscription.replies.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        assert!(!store.publish_activity_status(bot, first, reading("Turn already waiting")));

        let report = ReportCoverage {
            named: report,
            additional: vec![],
        };
        let started = store
            .start_work(bot, report_turn, vec![], vec![report.clone()])
            .await
            .unwrap();
        store.begin_activity(bot, report_turn, started, ActivityStart::DelegatedReport);
        expect_status(&mut subscription, report_turn, Some(phrase));
        let joined = store.subscribe_replies(bot).unwrap();
        assert_eq!(
            joined.snapshot.current_activity,
            Some(ActivityStatusUpdate {
                turn_id: report_turn,
                kind: Some(ActivityKind::Reading),
                app: None,
                text: Some(phrase.into())
            })
        );
        store
            .commit_reply(
                bot,
                report_turn,
                "Review complete.".into(),
                None,
                Settlement {
                    reports: vec![report],
                    ..Settlement::default()
                },
            )
            .await
            .unwrap();
        expect_status(&mut subscription, report_turn, None);

        store.begin_activity(
            bot,
            latest,
            vec![source.message_id + 1],
            ActivityStart::Message,
        );
        assert!(store.publish_activity_status(bot, latest, reading("Checking references")));
        expect_status(&mut subscription, latest, Some("Checking references"));
        store.live.settle(bot, first, &Ok(((), vec![])));
        assert!(matches!(
            subscription.replies.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        assert_eq!(
            store.live.snapshot(bot).current_activity.unwrap().turn_id,
            latest
        );
    }

    fn reading(text: &str) -> Activity {
        Activity {
            kind: ActivityKind::Reading,
            text: Some(text.to_owned()),
            app: None,
        }
    }

    fn expect_status(subscription: &mut ReplySubscription, turn_id: Uuid, text: Option<&str>) {
        let LiveReply::ActivityStatus(status) = subscription.replies.try_recv().unwrap() else {
            panic!("expected an Activity Status update");
        };
        assert_eq!(status.turn_id, turn_id);
        assert_eq!(status.text.as_deref(), text);
    }

    #[tokio::test]
    async fn snapshot_and_replay_project_one_step_and_deduplicate_the_whole_status() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let turn = Uuid::new_v4();
        let mut live = store.subscribe_replies(bot).unwrap();
        store.begin_activity(bot, turn, vec![1], ActivityStart::Message);
        let mut status = Activity {
            kind: ActivityKind::Thinking,
            app: None,
            text: None,
        };
        for (kind, app, text) in [
            (ActivityKind::Thinking, None, None),
            (ActivityKind::UsingApp, None, None),
            (ActivityKind::UsingApp, Some("Calendar"), None),
            (
                ActivityKind::UsingApp,
                Some("Calendar"),
                Some("Finding a meeting"),
            ),
        ] {
            status.kind = kind;
            status.app = app.map(str::to_owned);
            status.text = text.map(str::to_owned);
            for _ in 0..2 {
                assert!(store.publish_activity_status(bot, turn, status.clone()));
            }
            let LiveReply::ActivityStatus(update) = live.replies.try_recv().unwrap() else {
                panic!("expected a status")
            };
            assert!(live.replies.is_empty());
            assert_eq!(
                store
                    .subscribe_replies(bot)
                    .unwrap()
                    .snapshot
                    .current_activity
                    .as_ref(),
                Some(&update)
            );
            let snapshot =
                serde_json::to_value(store.conversation_snapshot(bot).await.unwrap()).unwrap();
            if text.is_some() {
                assert!(snapshot.get("activityStep").is_none());
                assert_eq!(snapshot["activityStatus"], json!(update));
            } else {
                assert!(snapshot["activityStatus"].is_null());
                let mut step = json!(update);
                assert_eq!(
                    step.as_object_mut().unwrap().remove("text"),
                    Some(json!(null))
                );
                assert_eq!(snapshot["activityStep"], step);
            }
        }
    }

    #[tokio::test]
    async fn overlapping_native_consent_gates_pause_without_replacing_the_phrase() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let turn = Uuid::new_v4();
        store.begin_activity(bot, turn, vec![1], ActivityStart::Message);
        assert!(store.publish_activity_status(bot, turn, reading("Reviewing")));
        let mut subscription = store.subscribe_replies(bot).unwrap();
        let waits = store.watch_root_waits(bot).unwrap();
        let first = store.begin_desktop_consent(bot).unwrap();
        assert!(matches!(
            subscription.replies.try_recv(),
            Ok(LiveReply::NativeDesktopConsent(true))
        ));
        let second = store.begin_desktop_consent(bot).unwrap();
        drop(first);
        let snapshot = store.subscribe_replies(bot).unwrap().snapshot;
        assert!(snapshot.native_desktop_consent_pending);
        assert_eq!(
            snapshot.current_activity,
            subscription.snapshot.current_activity
        );
        assert!(matches!(
            subscription.replies.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        drop(second);
        assert!(!waits.has_changed().unwrap());
        assert!(store.root_waits(bot).is_empty());
        assert!(matches!(
            subscription.replies.try_recv(),
            Ok(LiveReply::NativeDesktopConsent(false))
        ));
    }

    #[tokio::test]
    async fn an_interim_receipt_survives_failure_and_reopen_without_republishing_the_message() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Streamer".into()).await.unwrap().id;
        let position = ReplySegment {
            turn_id: Uuid::new_v4(),
            segment: 0,
        };
        let entry = ReplyEntryId(4);
        store.begin_activity(bot, position.turn_id, vec![1], ActivityStart::Message);
        assert!(store.publish_activity_status(bot, position.turn_id, reading("Working")));
        let (event, id) = store
            .commit_interim_reply(bot, position, entry, "Progress".into())
            .await
            .unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&event.data).unwrap();
        assert_eq!(receipt["replyEntryId"], "m4");
        let live = store.live.snapshot(bot);
        assert_eq!(
            live.current_activity.unwrap().text.as_deref(),
            Some("Working")
        );
        let snapshot =
            serde_json::to_value(store.conversation_snapshot(bot).await.unwrap()).unwrap();
        assert_eq!(snapshot["provisional"], json!([]));

        store
            .fail_work(
                bot,
                position.turn_id,
                Settlement::default(),
                super::super::work::TurnFailure::ProviderUnavailable,
            )
            .await
            .unwrap();
        drop(store);
        let store = Store::open(database.path()).unwrap();
        let (repeat, repeated_id) = store
            .commit_interim_reply(bot, position, entry, "Duplicate".into())
            .await
            .unwrap();
        assert_eq!((repeat.id, repeated_id), (event.id, id));
        let snapshot =
            serde_json::to_value(store.conversation_snapshot(bot).await.unwrap()).unwrap();
        let items = snapshot["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["message"]["text"], "Progress");
        assert_eq!(items[0]["settled"], true);
        assert_eq!(snapshot["provisional"], json!([]));
    }
}
