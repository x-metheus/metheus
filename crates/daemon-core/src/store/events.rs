//! Ordered Conversation events in the same database as Message History.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use metheus_protocol::conversation::AttachmentWarning;
pub use metheus_protocol::conversation::{
    ActivityStatus, ActivityStatusUpdate, ReplyFragment, ReplySegment,
};
use metheus_protocol::{Problem, ProblemBody};
use rusqlite::{Connection, params};
use serde::Serialize;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use super::Store;
use crate::conversation_writer::ReplySink;
use crate::stream_event::StreamEvent;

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
    pub provisional: Vec<ReplyFragment>,
    pub closed_segments: Vec<ReplySegment>,
    pub activity_status: Option<ActivityStatus>,
    pub native_desktop_consent_pending: bool,
}

#[derive(Debug, Clone)]
pub enum LiveReply {
    Fragment(ReplyFragment),
    SegmentDiscarded(ReplySegment),
    ActivityStatus(ActivityStatusUpdate),
    NativeDesktopConsent(bool),
    Unsaved(TurnEvent<ProblemBody>),
}

impl From<LiveReply> for StreamEvent {
    fn from(reply: LiveReply) -> Self {
        match reply {
            LiveReply::Fragment(fragment) => Self::json(ReplyFragment::NAME, fragment),
            LiveReply::SegmentDiscarded(position) => {
                Self::json(ReplySegment::DISCARDED_NAME, position)
            }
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

// A slow subscriber can miss fragments while the durable reply remains available.
const FRAGMENT_BUFFER: usize = 128;

pub(super) struct LiveReplies {
    bots: Mutex<HashMap<Uuid, BotReplies>>,
}

#[derive(Default)]
struct BotReplies {
    provisional: Vec<ReplyFragment>,
    closed_segments: HashMap<Uuid, u32>,
    activity: Option<ActivityTurn>,
    pending_desktop_consents: usize,
    replies: Option<broadcast::Sender<LiveReply>>,
}

struct ActivityTurn {
    id: Uuid,
    text: Option<String>,
    sources: Vec<i64>,
    waiting: bool,
}

impl BotReplies {
    fn snapshot(&self) -> LiveSnapshot {
        LiveSnapshot {
            provisional: self.provisional.clone(),
            closed_segments: self
                .closed_segments
                .iter()
                .map(|(&turn_id, &segment)| ReplySegment { turn_id, segment })
                .collect(),
            activity_status: self.activity.as_ref().and_then(|turn| {
                Some(ActivityStatus {
                    turn_id: turn.id,
                    text: turn.text.clone()?,
                })
            }),
            native_desktop_consent_pending: self.pending_desktop_consents != 0,
        }
    }

    fn close_segment(&mut self, position: ReplySegment) {
        let closed = self
            .closed_segments
            .entry(position.turn_id)
            .or_insert(position.segment);
        *closed = (*closed).max(position.segment);
        let through = *closed;
        self.provisional
            .retain(|reply| reply.turn_id != position.turn_id || reply.segment > through);
    }

    fn send(&self, frame: LiveReply) {
        if let Some(sender) = &self.replies {
            let _ = sender.send(frame);
        }
    }

    fn send_status(&self, turn_id: Uuid, text: Option<String>) {
        self.send(LiveReply::ActivityStatus(ActivityStatusUpdate {
            turn_id,
            text,
        }));
    }

    fn clear_activity(&mut self) {
        if let Some(turn) = self.activity.take()
            && turn.text.is_some()
        {
            self.send_status(turn.id, None);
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

    pub(super) fn settle<T>(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        result: &Result<(T, ActivitySettlement)>,
    ) {
        if let Some(replies) = self
            .bots
            .lock()
            .expect("live replies lock poisoned")
            .get_mut(&bot)
        {
            replies.provisional.retain(|reply| reply.turn_id != turn_id);
            replies.closed_segments.remove(&turn_id);
            if let Some(turn) = &mut replies.activity
                && turn.id == turn_id
            {
                if let Ok((_, ActivitySettlement::WorkFinished(finished))) = result {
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

    pub(super) fn commit_segment(&self, bot: Uuid, position: ReplySegment) {
        if let Some(replies) = self
            .bots
            .lock()
            .expect("live replies lock poisoned")
            .get_mut(&bot)
        {
            replies.close_segment(position);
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

pub(super) enum ActivitySettlement {
    WorkFinished(Vec<i64>),
    Clear,
}

/// Tracks native consent for one dispatched desktop request until it is approved or dropped.
pub(crate) struct PendingDesktopConsent {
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
                .get_or_insert_with(|| broadcast::Sender::new(FRAGMENT_BUFFER))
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
                    let text = turn.text.clone();
                    if text.is_some() {
                        replies.send_status(turn_id, text);
                    }
                }
                return;
            }
        }
        replies.clear_activity();
        replies.activity = Some(ActivityTurn {
            id: turn_id,
            text: None,
            sources,
            waiting: false,
        });
    }

    pub fn publish_activity_status(&self, bot: Uuid, turn_id: Uuid, text: String) -> bool {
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
        if turn.text.as_ref() != Some(&text) {
            turn.text = Some(text.clone());
            replies.send_status(turn_id, Some(text));
        }
        true
    }

    pub(crate) fn begin_desktop_consent(&self, bot: Uuid) -> Option<PendingDesktopConsent> {
        let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
        let replies = bots.get_mut(&bot)?;
        replies.pending_desktop_consents += 1;
        if replies.pending_desktop_consents == 1 {
            replies.send(LiveReply::NativeDesktopConsent(true));
        }
        Some(PendingDesktopConsent {
            live: self.live.clone(),
            bot,
        })
    }

    /// Append provisional text and fan out a fragment with only the in-memory lock.
    pub fn publish_fragment(&self, bot: Uuid, fragment: ReplyFragment, streams: &[ReplySink]) {
        let mut live = self.live.bots.lock().expect("live replies lock poisoned");
        let Some(replies) = live.get_mut(&bot) else {
            return;
        };
        let position = fragment.position();
        if replies
            .closed_segments
            .get(&position.turn_id)
            .is_some_and(|closed| position.segment <= *closed)
        {
            return;
        }
        if let Some(reply) = replies
            .provisional
            .iter_mut()
            .find(|reply| reply.turn_id == position.turn_id && reply.segment == position.segment)
        {
            reply.text.push_str(&fragment.text);
        } else {
            replies.provisional.push(fragment.clone());
        }
        let reply = LiveReply::Fragment(fragment);
        if streams.is_empty() {
            replies.send(reply);
        } else {
            replies.send(reply.clone());
            drop(live);
            ReplySink::send_all(streams, reply.into());
        }
    }

    /// Clear suppressed model text without settling its Turn.
    pub fn discard_reply_segment(
        &self,
        bot: Uuid,
        position: ReplySegment,
        streams: &[ReplySink],
    ) -> bool {
        let mut live = self.live.bots.lock().expect("live replies lock poisoned");
        let Some(replies) = live.get_mut(&bot) else {
            return false;
        };
        if !replies
            .provisional
            .iter()
            .any(|reply| reply.turn_id == position.turn_id && reply.segment <= position.segment)
        {
            return false;
        }
        replies.close_segment(position);
        let reply = LiveReply::SegmentDiscarded(position);
        replies.send(reply.clone());
        drop(live);
        if !streams.is_empty() {
            ReplySink::send_all(streams, reply.into());
        }
        true
    }

    /// Clear provisional text for a Turn that settled without a reply or work to report.
    pub(crate) async fn settle_provisional(&self, bot: Uuid, turn_id: Uuid) -> Result<()> {
        self.run_turn_settlement(bot, turn_id, move |db| {
            let data = serde_json::json!({ "turnId": turn_id }).to_string();
            append(&db.connection, bot, "settled", data)?;
            Ok(((), ActivitySettlement::Clear))
        })
        .await?;
        self.events_changed();
        Ok(())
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
        assert!(store.publish_activity_status(bot, first, phrase.into()));
        expect_status(&mut subscription, first, Some(phrase));
        assert!(!store.publish_activity_status(bot, scheduled, "Background run".into()));
        store.settle_provisional(bot, scheduled).await.unwrap();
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
            json!({"turnId": first, "text": phrase})
        );
        assert!(matches!(
            subscription.replies.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        assert!(!store.publish_activity_status(bot, first, "Turn already waiting".into()));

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
            joined.snapshot.activity_status,
            Some(ActivityStatus {
                turn_id: report_turn,
                text: phrase.into()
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
        assert!(store.publish_activity_status(bot, latest, "Checking references".into()));
        expect_status(&mut subscription, latest, Some("Checking references"));
        store.settle_provisional(bot, first).await.unwrap();
        assert!(matches!(
            subscription.replies.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        assert_eq!(
            store.live.snapshot(bot).activity_status.unwrap().turn_id,
            latest
        );
    }

    fn expect_status(subscription: &mut ReplySubscription, turn_id: Uuid, text: Option<&str>) {
        let LiveReply::ActivityStatus(status) = subscription.replies.try_recv().unwrap() else {
            panic!("expected an Activity Status update");
        };
        assert_eq!(status.turn_id, turn_id);
        assert_eq!(status.text.as_deref(), text);
    }

    #[tokio::test]
    async fn overlapping_native_consent_gates_pause_without_replacing_the_phrase() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let turn = Uuid::new_v4();
        store.begin_activity(bot, turn, vec![1], ActivityStart::Message);
        assert!(store.publish_activity_status(bot, turn, "Reviewing".into()));
        let mut subscription = store.subscribe_replies(bot).unwrap();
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
            snapshot.activity_status,
            subscription.snapshot.activity_status
        );
        assert!(matches!(
            subscription.replies.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        drop(second);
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
        assert!(store.publish_activity_status(bot, position.turn_id, "Working".into()));
        let fragment = |segment, text: &str| ReplyFragment {
            turn_id: position.turn_id,
            segment,
            text: text.into(),
        };
        store.publish_fragment(bot, fragment(0, "Progress"), &[]);
        store.publish_fragment(bot, fragment(1, "Later"), &[]);
        let (event, id) = store
            .commit_interim_reply(bot, position, entry, "Progress".into())
            .await
            .unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&event.data).unwrap();
        assert_eq!(receipt["replyEntryId"], "m4");
        store.publish_fragment(bot, fragment(0, "Late fragment"), &[]);
        let live = store.live.snapshot(bot);
        assert_eq!(live.activity_status.unwrap().text, "Working");
        assert_eq!(live.provisional.len(), 1);
        assert_eq!(live.provisional[0].text, "Later");

        store
            .fail_work(
                bot,
                position.turn_id,
                Settlement::default(),
                super::super::work::TurnFailure::StreamTruncated,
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

    #[tokio::test]
    async fn late_fragments_do_not_recreate_reply_state_for_a_deleted_bot() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Streamer".into()).await.unwrap().id;
        drop(store);

        let store = Store::open(database.path()).unwrap();
        let fragment = ReplyFragment {
            turn_id: Uuid::new_v4(),
            segment: 0,
            text: "Partial reply".into(),
        };
        store.publish_fragment(bot, fragment.clone(), &[]);
        assert_eq!(store.live.snapshot(bot).provisional[0].text, fragment.text);
        assert!(store.delete_bot(bot).await.unwrap());

        store.publish_fragment(bot, fragment, &[]);
        assert!(!store.live.bots.lock().unwrap().contains_key(&bot));
    }
}
