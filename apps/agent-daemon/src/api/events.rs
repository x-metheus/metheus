//! Conversation SSE replay and live reply fragments.

use std::convert::Infallible;
use std::time::Duration;
use std::vec::IntoIter;

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Sse};
use futures::{StreamExt, stream};
use tokio::sync::{broadcast, watch};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::pairing::PairedDevice;
use super::{ApiError, BOT_NOT_FOUND, Daemon, Problem, store_error};
use crate::store::{ConversationEvent, LiveEvent, ReplyFragment, SharedMessage, Store};

// WebKitGTK can hold the tail of an SSE burst until the next network read.
// Send a comment in a separate write after the burst, then resume the idle heartbeat.
const BURST_FLUSH_DELAY: Duration = Duration::from_millis(100);

pub(super) async fn read(
    State(daemon): State<Daemon>,
    Path(bot): Path<Uuid>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let after = event_cursor(&headers)?;
    let store = daemon.store;
    // Subscribe before reading SQLite so a commit at the end of replay wakes the stream.
    let changes = store.watch_events();
    // The watch value advances on deletion. Ordinary event commits only wake the stream.
    let deletions = *changes.borrow();
    let fragments = store
        .subscribe_fragments(bot)
        .await
        .map_err(store_error)?
        .ok_or(BOT_NOT_FOUND)?;
    let page = Vec::<ConversationEvent>::new().into_iter();
    let durable = stream::unfold(
        (store, changes, deletions, after, page),
        move |(store, mut changes, mut deletions, mut after, mut page)| async move {
            loop {
                let current_deletions = *changes.borrow();
                if current_deletions != deletions {
                    deletions = current_deletions;
                    if !store.bot_exists(bot).await.map_err(store_error).ok()? {
                        return None;
                    }
                }
                if let Some(event) = page.next() {
                    after = event.id;
                    return Some((event.sse(), (store, changes, deletions, after, page)));
                }
                match store.events_after(bot, after).await {
                    Ok(events) if events.is_empty() => {
                        changes.changed().await.ok()?;
                    }
                    Ok(events) => page = events.into_iter(),
                    Err(error) => {
                        store_error(error);
                        return None;
                    }
                }
            }
        },
    );
    let events = stream::unfold(
        (Box::pin(durable), fragments, None),
        |(mut durable, mut fragments, flush_at)| async move {
            let next = async {
                loop {
                    // Poll live fragments independently of the durable stream's SQLite read.
                    tokio::select! {
                        event = durable.next() => return event,
                        fragment = fragments.recv() => match fragment {
                            Ok(fragment) => return Some(fragment.sse()),
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => return None,
                        },
                    }
                }
            };
            let next = match flush_at {
                Some(deadline) => timeout_at(deadline, next).await,
                None => Ok(next.await),
            };
            let (event, flush_at) = match next {
                Ok(event) => (event?, Some(Instant::now() + BURST_FLUSH_DELAY)),
                Err(_) => (Event::DEFAULT_KEEP_ALIVE, None),
            };
            Some((Ok::<_, Infallible>(event), (durable, fragments, flush_at)))
        },
    );
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

/// Send Message History, followed by live messages and paired-client events.
pub(super) async fn sync(
    State(daemon): State<Daemon>,
    device: Option<Extension<PairedDevice>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    message_history(daemon.store, event_cursor(&headers)?, device.is_some())
        .await
        .map_err(store_error)
}

async fn message_history(
    store: Store,
    after: i64,
    paired: bool,
) -> anyhow::Result<impl IntoResponse> {
    let changes = store.watch_events();
    let deletions = *changes.borrow();
    // The watch is active before the replay boundary is captured. Commits after it
    // stay available in SQLite and are delivered after the catch-up marker.
    let (replay_through, live_boundary) = store.conversation_sync_boundary().await?;
    let history = MessageHistory {
        store,
        changes,
        deletions,
        after,
        replay_through: Some(replay_through),
        page: IntoIter::default(),
        live_after: paired.then_some(live_boundary),
        live: IntoIter::default(),
        flush_at: None,
    };
    let events = stream::unfold(history, |mut history| async move {
        let event = history.next().await?;
        Some((Ok::<_, Infallible>(event), history))
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

struct MessageHistory {
    store: Store,
    changes: watch::Receiver<u64>,
    deletions: u64,
    after: i64,
    replay_through: Option<i64>,
    page: IntoIter<SharedMessage>,
    live_after: Option<i64>,
    live: IntoIter<LiveEvent>,
    flush_at: Option<Instant>,
}

impl MessageHistory {
    async fn next(&mut self) -> Option<Event> {
        loop {
            let deletions = *self.changes.borrow();
            if deletions != self.deletions {
                self.deletions = deletions;
                self.page = IntoIter::default();
                self.live = IntoIter::default();
            }
            if let Some(entry) = self.page.next() {
                self.after = entry.message.id;
                self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                return Some(
                    Event::default()
                        .id(self.after.to_string())
                        .event("message")
                        .json_data(entry)
                        .expect("serialize shared Message History entry"),
                );
            }
            if let Some(entry) = self.live.next() {
                self.live_after = Some(entry.sequence());
                self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                // Keep Last-Event-ID reserved for committed messages.
                return Some(match entry {
                    LiveEvent::Notification(notification) => {
                        let mut data = serde_json::json!({
                            "sequence": notification.sequence.to_string(),
                            "bot": notification.bot,
                            "botName": notification.bot_name,
                            "kind": notification.kind,
                        });
                        if let Some(request_id) = notification.request_id {
                            data["requestId"] = serde_json::json!(request_id);
                        }
                        if let Some(tool_id) = notification.tool_id {
                            data["toolId"] = serde_json::json!(tool_id);
                        }
                        Event::default()
                            .event("device_notification")
                            .data(data.to_string())
                    }
                    LiveEvent::CredentialRequest(event) => {
                        Event::default().event(event.name).data(event.data)
                    }
                });
            }
            let (messages, live) = self
                .store
                .conversation_sync_page(self.after, self.replay_through, self.live_after)
                .await
                .map_err(store_error)
                .ok()?;
            if !messages.is_empty() || !live.is_empty() {
                self.page = messages.into_iter();
                self.live = live.into_iter();
            } else if self.replay_through.take().is_some() {
                self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                return Some(Event::default().event("caught_up").data("null"));
            } else if let WakeUp::Flush = wait_for_events(&mut self.changes, self.flush_at).await? {
                self.flush_at = None;
                return Some(Event::DEFAULT_KEEP_ALIVE);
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
        .ok_or(ApiError(
            StatusCode::BAD_REQUEST,
            Problem::new(
                "invalid_event_cursor",
                "expected a nonnegative SSE event ID",
            ),
        ))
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
    pub(super) fn sse(self) -> Event {
        Event::default()
            .id(self.id.to_string())
            .event(self.name)
            .data(self.data)
    }
}

#[cfg(test)]
mod tests {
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
    async fn a_commit_during_catch_up_is_delivered_after_the_marker() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let first = store.create_bot("First".into()).await.unwrap().id;
        let second = store.create_bot("Second".into()).await.unwrap().id;
        let (_, replayed) = store
            .commit_reply(
                first,
                Uuid::new_v4(),
                "Already committed".into(),
                None,
                Settlement::default(),
            )
            .await
            .unwrap();
        let mut response = message_history(store.clone(), 0, true)
            .await
            .unwrap()
            .into_response()
            .into_body()
            .into_data_stream();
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
        let (_, live) = store
            .commit_reply(
                second,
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
            "id": live,
            "role": "assistant",
            "text": "",
            "attachments": [{
                "id": attachment, "name": "draft.txt", "mediaType": "text/plain", "available": true,
            }],
            "cards": [question, {"kind": "bot_card", "id": display, "summary": "The draft is ready.", "catalogVersion": 1, "messages": messages}],
        });
        let events = store.events_after(second, 0).await.unwrap();
        assert_eq!(events[0].name, "committed");
        let mut committed = serde_json::from_str::<Value>(&events[0].data).unwrap();
        assert_eq!(
            committed.as_object_mut().unwrap().remove("turnId"),
            Some(json!(turn_id))
        );
        assert_eq!(committed, expected);
        let snapshot = store.conversation(second).await.unwrap().unwrap();
        let snapshot = serde_json::to_value(snapshot).unwrap();
        assert_eq!(snapshot["messages"], json!([expected]));

        let memory = store
            .memory_snapshot(second, &Default::default(), |_| None)
            .unwrap();
        let cards = memory.messages[0].text.strip_prefix("Reply cards: ").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(cards).unwrap(),
            json!([question])
        );

        let mut frames = Vec::new();
        for index in 0..3 {
            let frame = next_frame(&mut response).await;
            let (headers, data) = frame.split_once("\ndata: ").unwrap();
            frames.push(headers.to_owned());
            if index == 2 {
                assert_eq!(
                    serde_json::from_str::<Value>(data).unwrap(),
                    json!({"botId": second, "message": expected}),
                );
            }
        }
        assert_eq!(
            frames,
            [
                format!("id: {replayed}\nevent: message"),
                "event: caught_up".to_owned(),
                format!("id: {live}\nevent: message"),
            ]
        );
    }

    #[tokio::test]
    async fn pending_approval_during_replay_reaches_each_online_paired_stream_once() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let (_, replayed) = store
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
                message_history(store, 0, paired)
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
                        reason: "Requires approval".into(),
                        credential_detail: None,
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
            assert!(
                next_frame(connection)
                    .await
                    .starts_with(&format!("id: {replayed}\nevent: message\n"))
            );
            assert!(
                next_frame(connection)
                    .await
                    .starts_with("event: caught_up\n")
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
