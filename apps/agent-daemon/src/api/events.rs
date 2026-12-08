//! Conversation SSE replay and ephemeral live state.

use std::convert::Infallible;
use std::time::Duration;
use std::vec::IntoIter;

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Sse};
use futures::{StreamExt, stream};
use tokio::sync::{broadcast, watch};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::pairing::PairedDevice;
use super::request::RequestPath;
use super::{ApiError, BOT_NOT_FOUND, Daemon, DaemonProblem, event, store_error};
use crate::store::{ConversationEvent, LiveEvent, LiveReply, ReplyFragment, Store};

// WebKitGTK can hold the tail of an SSE burst until the next network read.
// Send a comment in a separate write after the burst, then resume the idle heartbeat.
const BURST_FLUSH_DELAY: Duration = Duration::from_millis(100);

pub(super) async fn read(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let after = event_cursor(&headers)?;
    let store = daemon.store;
    // Subscribe before reading SQLite so a commit at the end of replay wakes the stream.
    let changes = store.watch_events();
    // The watch value advances on deletion. Ordinary event commits only wake the stream.
    let deletions = *changes.borrow();
    let subscription = store.subscribe_replies(bot).ok_or(BOT_NOT_FOUND)?;
    let page = Vec::<ConversationEvent>::new().into_iter();
    let durable = stream::try_unfold(
        (store, changes, deletions, after, page),
        move |(store, mut changes, mut deletions, mut after, mut page)| async move {
            loop {
                let current_deletions = *changes.borrow();
                if current_deletions != deletions {
                    deletions = current_deletions;
                    if !store.bot_exists(bot).await.map_err(store_error)? {
                        return Ok::<_, ApiError>(None);
                    }
                }
                if let Some(event) = page.next() {
                    after = event.id;
                    return Ok(Some((
                        event.sse(),
                        (store, changes, deletions, after, page),
                    )));
                }
                let events = store.events_after(bot, after).await.map_err(store_error)?;
                if !events.is_empty() {
                    page = events.into_iter();
                } else if changes.changed().await.is_err() {
                    return Ok(None);
                }
            }
        },
    );
    let snapshot = subscription.snapshot;
    let initial = snapshot.closed_segments.into_iter()
        .map(|position| event("fragment_discarded", position))
        .chain(snapshot.provisional.into_iter().map(|fragment| event("fragment_snapshot", fragment)))
        .chain([
            event("activity_status", snapshot.activity_status),
            event(
                "native_desktop_consent",
                snapshot.native_desktop_consent_pending,
            ),
        ]);
    let events = stream::unfold(
        Some((Box::pin(durable), initial, subscription.replies, None)),
        |state| async move {
            let (mut durable, mut initial, mut replies, flush_at) = state?;
            let next = async {
                if let Some(frame) = initial.next() {
                    return Some(Ok(frame));
                }
                // Poll live frames independently of the durable stream's SQLite read.
                tokio::select! {
                    event = durable.next() => event,
                    reply = replies.recv() => match reply {
                        Ok(LiveReply::Fragment(fragment)) => Some(Ok(fragment.sse())),
                        Ok(LiveReply::SegmentDiscarded(position)) => {
                            Some(Ok(event("fragment_discarded", position)))
                        }
                        Ok(LiveReply::ActivityStatus(status)) => {
                            Some(Ok(event("activity_status", status)))
                        }
                        Ok(LiveReply::NativeDesktopConsent(pending)) => {
                            Some(Ok(event("native_desktop_consent", pending)))
                        }
                        Ok(LiveReply::Unsaved(problem)) => Some(Ok(event("error", problem))),
                        // A gap in live state requires a fresh snapshot on reconnect.
                        Err(broadcast::error::RecvError::Lagged(_) | broadcast::error::RecvError::Closed) => None,
                    },
                }
            };
            let next = match flush_at {
                Some(deadline) => timeout_at(deadline, next).await,
                None => Ok(next.await),
            };
            let (event, flush_at) = match next {
                Ok(Some(Err(error))) => return Some((Ok(event("error", error.1)), None)),
                Ok(Some(Ok(event))) => (event, Some(Instant::now() + BURST_FLUSH_DELAY)),
                Ok(None) => return None,
                Err(_) => (Event::DEFAULT_KEEP_ALIVE, None),
            };
            Some((
                Ok::<_, Infallible>(event),
                Some((durable, initial, replies, flush_at)),
            ))
        },
    );
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

/// Send an empty catch-up marker, then live events for paired clients.
pub(super) async fn sync(
    State(daemon): State<Daemon>,
    device: Option<Extension<PairedDevice>>,
) -> Result<impl IntoResponse, ApiError> {
    conversation_sync(daemon.store, device.is_some())
        .await
        .map_err(store_error)
}

async fn conversation_sync(store: Store, paired: bool) -> anyhow::Result<impl IntoResponse> {
    let changes = store.watch_events();
    let deletions = *changes.borrow();
    // Subscribe before capturing the boundary so commits after it wake the stream.
    let after = if paired {
        Some(store.live_event_boundary().await?)
    } else {
        None
    };
    let live = LiveEvents {
        store,
        changes,
        deletions,
        after,
        page: IntoIter::default(),
        flush_at: Some(Instant::now() + BURST_FLUSH_DELAY),
    };
    let marker = stream::once(async { Ok(Event::default().event("caught_up").data("null")) });
    let events = stream::unfold(Some(live), |state| async move {
        let mut live = state?;
        Some(match live.next().await? {
            Ok(event) => (Ok::<_, Infallible>(event), Some(live)),
            Err(error) => (Ok(event("error", error.1)), None),
        })
    });
    Ok(Sse::new(marker.chain(events)).keep_alive(KeepAlive::default()))
}

struct LiveEvents {
    store: Store,
    changes: watch::Receiver<u64>,
    deletions: u64,
    after: Option<i64>,
    page: IntoIter<LiveEvent>,
    flush_at: Option<Instant>,
}

impl LiveEvents {
    async fn next(&mut self) -> Option<Result<Event, ApiError>> {
        loop {
            let deletions = *self.changes.borrow();
            if deletions != self.deletions {
                self.deletions = deletions;
                self.page = IntoIter::default();
            }
            if let Some(entry) = self.page.next() {
                self.after = Some(entry.sequence());
                self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                return Some(Ok(match entry {
                    LiveEvent::Notification(notification) => {
                        let mut data = serde_json::json!({
                            "sequence": notification.sequence.to_string(),
                            "bot": notification.bot,
                            "botName": notification.bot_name,
                            "kind": notification.kind,
                        });
                        if let Some(destination) = notification.destination {
                            data["destination"] = serde_json::json!(destination);
                        }
                        if let Some(request_id) = notification.request_id {
                            data["requestId"] = serde_json::json!(request_id);
                        }
                        if let Some(tool_id) = notification.tool_id {
                            data["toolId"] = serde_json::json!(tool_id);
                        }
                        if let Some(summary) = notification.summary {
                            data["summary"] = serde_json::json!(summary);
                        }
                        Event::default()
                            .event("device_notification")
                            .data(data.to_string())
                    }
                    LiveEvent::CredentialRequest(event) => {
                        Event::default().event(event.name).data(event.data)
                    }
                }));
            }
            if let Some(after) = self.after {
                let page = match self.store.live_events_after(after).await {
                    Ok(page) => page,
                    Err(error) => return Some(Err(store_error(error))),
                };
                if !page.is_empty() {
                    self.page = page.into_iter();
                    continue;
                }
            }
            if let WakeUp::Flush = wait_for_events(&mut self.changes, self.flush_at).await? {
                self.flush_at = None;
                return Some(Ok(Event::DEFAULT_KEEP_ALIVE));
            }
        }
    }
}

fn event_cursor(headers: &HeaderMap) -> Result<i64, ApiError> {
    let Some(value) = headers.get("Last-Event-ID") else {
        return Ok(0);
    };
    value
        .to_str()
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|id| *id >= 0)
        .ok_or_else(|| {
            ApiError::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::EventCursorInvalid,
                "expected a nonnegative SSE event ID",
                "Last-Event-ID",
            )
        })
}

enum WakeUp {
    Change,
    Flush,
}

async fn wait_for_events(
    changes: &mut watch::Receiver<u64>,
    flush_at: Option<Instant>,
) -> Option<WakeUp> {
    match flush_at {
        Some(deadline) => match timeout_at(deadline, changes.changed()).await {
            Ok(changed) => changed.ok()?,
            Err(_) => return Some(WakeUp::Flush),
        },
        None => changes.changed().await.ok()?,
    }
    Some(WakeUp::Change)
}

impl ReplyFragment {
    pub(crate) fn sse(&self) -> Event {
        Event::default()
            .event("fragment")
            .json_data(self)
            .expect("serialize reply fragment")
    }
}

impl ConversationEvent {
    pub(crate) fn sse(self) -> Event {
        Event::default()
            .id(self.id.to_string())
            .event(self.name)
            .data(self.data)
    }
}

#[cfg(test)]
mod tests {
    use crate::approvals::Reason as ApprovalReason;
    use std::sync::Arc;

    use axum::body::BodyDataStream;
    use futures::StreamExt;
    use serde_json::{Value, json};
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    use super::*;
    use crate::approvals::{self, Status};
    use crate::attachments::{Metadata, Stored};
    use crate::cards::CardPart;
    use crate::store::work::Settlement;
    use crate::store::{Reply, ReplyParts};

    async fn next_frame(stream: &mut BodyDataStream) -> String {
        let bytes = timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        str::from_utf8(&bytes).unwrap().to_owned()
    }

    #[tokio::test]
    async fn committed_reply_keeps_attachments_and_cards_in_the_conversation() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let attachment = Uuid::new_v4();
        let question = json!({
            "kind": "question", "id": Uuid::new_v4(), "question": {
                "id": "draft", "prompt": "Which draft is ready?", "kind": "single", "required": true,
                "options": [{"id": "first", "label": "First draft"}]
            }
        });
        let display = Uuid::new_v4();
        let messages = [
            json!({"version": "1.0", "createSurface": {"surfaceId": display, "catalogId": "https://metheus.app/bot-card/v1"}}),
            json!({"version": "1.0", "updateComponents": {"surfaceId": display, "components": [{"id": "root", "component": "Text", "text": "The draft is ready."}]}}),
            json!({"version": "1.0", "updateDataModel": {"surfaceId": display, "path": "/", "value": {}}}),
        ];
        let turn_id = Uuid::new_v4();
        let (_, message_id) = store
            .commit_reply(
                bot,
                turn_id,
                Reply {
                    text: String::new(),
                    parts: ReplyParts {
                        attachments: vec![Stored {
                            metadata: Metadata {
                                id: attachment,
                                name: "draft.txt".into(),
                                media_type: "text/plain".into(),
                                available: true,
                            },
                            content: Some(b"A draft".to_vec()),
                        }],
                        cards: vec![
                            serde_json::from_value::<CardPart>(question.clone()).unwrap(),
                            CardPart::BotCard {
                                id: display,
                                summary: "The draft is ready.".into(),
                                catalog_version: 1,
                                messages: messages.clone(),
                            },
                        ],
                    },
                },
                None,
                Settlement::default(),
            )
            .await
            .unwrap();
        let expected = json!({
            "id": message_id,
            "role": "assistant",
            "text": "",
            "attachments": [{
                "id": attachment, "name": "draft.txt", "mediaType": "text/plain", "available": true,
            }],
            "cards": [question, {"kind": "bot_card", "id": display, "summary": "The draft is ready.", "catalogVersion": 1, "messages": messages}],
        });
        let events = store.events_after(bot, 0).await.unwrap();
        assert_eq!(events[0].name, "committed");
        let mut committed = serde_json::from_str::<Value>(&events[0].data).unwrap();
        assert_eq!(
            committed.as_object_mut().unwrap().remove("turnId"),
            Some(json!(turn_id))
        );
        assert_eq!(committed, expected);
        let snapshot = store.conversation(bot).await.unwrap().unwrap();
        let snapshot = serde_json::to_value(snapshot).unwrap();
        assert_eq!(snapshot["messages"], json!([expected]));

        let memory = store
            .memory_snapshot(bot, &Default::default(), &[], |_| None)
            .unwrap();
        let cards = memory.messages[0]
            .text
            .strip_prefix("Reply cards: ")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(cards).unwrap(),
            json!([question])
        );
    }

    #[tokio::test]
    async fn pending_approval_reaches_each_online_paired_stream_once() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        store
            .commit_reply(
                bot,
                Uuid::new_v4(),
                "History".into(),
                None,
                Settlement::default(),
            )
            .await
            .unwrap();
        let stream = |paired| {
            let store = store.clone();
            async move {
                conversation_sync(store, paired)
                    .await
                    .unwrap()
                    .into_response()
                    .into_body()
                    .into_data_stream()
            }
        };
        let (mut first, mut second, mut operator) =
            (stream(true).await, stream(true).await, stream(false).await);
        let (send, _decision) = oneshot::channel();
        assert!(
            store
                .record_pending_approval(
                    approvals::Event {
                        id: Uuid::new_v4(),
                        bot,
                        bot_name: "Reviewer".into(),
                        target: "Workspace".into(),
                        tool: "write".into(),
                        operation: "Change a file".into(),
                        status: Status::Pending,
                        reason: ApprovalReason::Legacy("Requires approval".to_owned()),
                        resolution: None,
                        credential_detail: None,
                        outcome_unknown: None,
                    },
                    None,
                    Arc::new(|_| Ok(true)),
                    send,
                )
                .await
                .unwrap()
        );
        let mut returning = stream(true).await;

        for connection in [&mut first, &mut second, &mut operator, &mut returning] {
            assert_eq!(
                next_frame(connection).await,
                "event: caught_up\ndata: null\n\n"
            );
        }
        let expected = next_frame(&mut first).await;
        assert!(expected.starts_with("event: device_notification\n"));
        assert!(expected.contains("\"kind\":\"approval_required\""));
        assert!(expected.contains("\"botName\":\"Reviewer\""));
        assert_eq!(next_frame(&mut second).await, expected);
        for connection in [&mut first, &mut second, &mut operator, &mut returning] {
            assert!(next_frame(connection).await.starts_with(':'));
        }
    }
}
