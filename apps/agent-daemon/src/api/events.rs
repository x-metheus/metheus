//! Conversation SSE replay and ephemeral live state.

use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;
use std::vec::IntoIter;

use axum::Extension;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Sse};
use futures::{StreamExt, stream};
use metheus_protocol::conversation::ActivityStatusUpdate;
use metheus_protocol::library::LibraryChanged;
use tokio::sync::{broadcast, watch};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::pairing::PairedDevice;
use super::request::RequestPath;
use super::{ApiError, BOT_NOT_FOUND, Daemon, DaemonProblem, event, sse_frame, store_error};
use crate::store::{ConversationEvent, ConversationPreview, LiveEvent, Store};

// WebKitGTK can hold the tail of an SSE burst until the next network read.
// Send a comment in a separate write after the burst, then resume the idle heartbeat.
const BURST_FLUSH_DELAY: Duration = Duration::from_millis(100);

pub(super) async fn read(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let after = event_cursor(&headers)?;
    let catch_up = headers
        .get(metheus_protocol::conversation::CATCH_UP_HEADER)
        .is_some_and(|value| value == "1");
    let store = daemon.store;
    // Subscribe before reading SQLite so a commit at the end of replay wakes the stream.
    let changes = store.watch_events();
    // A list change may have removed this Bot. Ordinary events only wake the stream.
    let list_version = *changes.borrow();
    let subscription = store.subscribe_replies(bot).ok_or(BOT_NOT_FOUND)?;
    let page = Vec::<ConversationEvent>::new().into_iter();
    let durable = stream::try_unfold(
        (store, changes, list_version, after, page, catch_up),
        move |(store, mut changes, mut list_version, mut after, mut page, catch_up)| async move {
            loop {
                let current = *changes.borrow();
                if current != list_version {
                    list_version = current;
                    if !store.bot_exists(bot).await.map_err(store_error)? {
                        return Ok::<_, ApiError>(None);
                    }
                }
                if let Some(event) = page.next() {
                    after = event.id;
                    return Ok(Some((
                        sse_frame(event.into()),
                        (store, changes, list_version, after, page, catch_up),
                    )));
                }
                let events = store.events_after(bot, after).await.map_err(store_error)?;
                if !events.is_empty() {
                    page = events.into_iter();
                } else if catch_up {
                    // Only an empty durable read proves that every replay page has drained.
                    return Ok(Some((
                        event("caught_up", ()),
                        (store, changes, list_version, after, page, false),
                    )));
                } else if changes.changed().await.is_err() {
                    return Ok(None);
                }
            }
        },
    );
    let snapshot = subscription.snapshot;
    let initial = [
        event(ActivityStatusUpdate::NAME, snapshot.current_activity),
        event(
            "native_desktop_consent",
            snapshot.native_desktop_consent_pending,
        ),
    ]
    .into_iter();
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
                        Ok(reply) => Some(Ok(sse_frame(reply.into()))),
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
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    conversation_sync(daemon.store, device.is_some(), headers)
        .await
        .map_err(store_error)
}

async fn conversation_sync(
    store: Store,
    paired: bool,
    headers: HeaderMap,
) -> anyhow::Result<impl IntoResponse> {
    let previews = headers
        .get(metheus_protocol::conversation::PREVIEWS_HEADER)
        .is_some_and(|value| value == "1");
    let changes = store.watch_events();
    let list_version = *changes.borrow();
    // Subscribe before capturing the boundary so commits after it wake the stream.
    let library = paired.then(|| store.subscribe_library_changes());
    let after = if paired {
        Some(store.live_event_boundary().await?)
    } else {
        None
    };
    let live = LiveEvents {
        store,
        library,
        changes,
        list_version,
        after,
        previews: (paired && previews).then(HashMap::new),
        refresh_previews: true,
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
    library: Option<broadcast::Receiver<LibraryChanged>>,
    changes: watch::Receiver<u64>,
    list_version: u64,
    after: Option<i64>,
    previews: Option<HashMap<Uuid, ConversationPreview>>,
    refresh_previews: bool,
    page: IntoIter<LiveEvent>,
    flush_at: Option<Instant>,
}

impl LiveEvents {
    async fn next(&mut self) -> Option<Result<Event, ApiError>> {
        loop {
            let current = *self.changes.borrow();
            if current != self.list_version {
                self.list_version = current;
                // Reread from the last delivered event in case a Bot was deleted.
                self.page = IntoIter::default();
                if self.after.is_some() {
                    self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                    return Some(Ok(event("bot_list_changed", ())));
                }
            }
            if let Some(entry) = self.page.next() {
                self.after = Some(entry.sequence());
                self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                return Some(Ok(match entry {
                    LiveEvent::Notification(notification) => {
                        event("device_notification", notification)
                    }
                    LiveEvent::CredentialRequest(event) => {
                        Event::default().event(event.name).data(event.data)
                    }
                    LiveEvent::BotProfileChanged { bot, .. } => event("bot_profile_changed", bot),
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
            if self.refresh_previews
                && let Some(previous) = &mut self.previews
            {
                self.refresh_previews = false;
                let current = match self.store.conversation_previews().await {
                    Ok(rows) => rows,
                    Err(error) => return Some(Err(store_error(error))),
                };
                let changed: Vec<_> = current
                    .iter()
                    .filter(|row| previous.get(&row.bot) != Some(row))
                    .collect();
                let update = (!changed.is_empty()).then(|| event("conversation_previews", changed));
                *previous = current.into_iter().map(|row| (row.bot, row)).collect();
                if let Some(update) = update {
                    self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                    return Some(Ok(update));
                }
            }
            match wait_for_events(&mut self.changes, self.library.as_mut(), self.flush_at).await? {
                WakeUp::Change => self.refresh_previews = true,
                WakeUp::Library(change) => {
                    self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                    return Some(Ok(event(LibraryChanged::NAME, change)));
                }
                WakeUp::Flush => {
                    self.flush_at = None;
                    return Some(Ok(Event::DEFAULT_KEEP_ALIVE));
                }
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
    Library(LibraryChanged),
    Flush,
}

async fn wait_for_events(
    changes: &mut watch::Receiver<u64>,
    library: Option<&mut broadcast::Receiver<LibraryChanged>>,
    flush_at: Option<Instant>,
) -> Option<WakeUp> {
    let next = async {
        let Some(library) = library else {
            return changes.changed().await.ok().map(|()| WakeUp::Change);
        };
        tokio::select! {
            changed = changes.changed() => changed.ok().map(|()| WakeUp::Change),
            // On lag, end the stream so caught_up repairs every open Library.
            change = library.recv() => change.ok().map(WakeUp::Library),
        }
    };
    match flush_at {
        Some(deadline) => timeout_at(deadline, next)
            .await
            .unwrap_or(Some(WakeUp::Flush)),
        None => next.await,
    }
}

#[cfg(test)]
mod tests {
    use crate::approvals::Reason as ApprovalReason;

    use axum::body::BodyDataStream;
    use futures::StreamExt;
    use serde_json::{Value, json};
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    use super::*;
    use crate::approvals::{self, Status};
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
        let directory = tempfile::tempdir().unwrap();
        let home = metheus_daemon_instance::DaemonHome::at(directory.path())
            .unwrap()
            .lock()
            .unwrap();
        store.recover_library_deletions(&home).await.unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("draft.txt"), "A draft").unwrap();
        let staged = store
            .knowledge_index(bot)
            .stage_workspace_file(
                home.directory().open_dir("workspace").unwrap(),
                "draft.txt".into(),
            )
            .await
            .unwrap();
        let attachment = staged.id();
        let question = json!({
            "kind": "question", "id": Uuid::new_v4(), "blocking": true, "question": {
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
                        evidence: Default::default(),
                        updates: Vec::new(),
                        attachments: vec![staged],
                        cards: vec![
                            serde_json::from_value::<CardPart>(question.clone()).unwrap(),
                            CardPart::BotCard {
                                id: display,
                                summary: "The draft is ready.".into(),
                                catalog_version: 1,
                                revision: 1,
                                responses: Vec::new(),
                                messages: serde_json::from_value(json!(messages)).unwrap(),
                            },
                        ],
                    },
                },
                None,
                Settlement::default(),
            )
            .await
            .unwrap();
        let preview = store.conversation_previews().await.unwrap().pop().unwrap();
        assert_eq!(preview.text, "Which draft is ready?");
        assert_eq!(preview.status, Some(crate::store::PreviewStatus::Input));
        let expected = json!({
            "id": message_id,
            "role": "assistant",
            "text": "",
            "attachments": [{
                "id": attachment, "name": "draft.txt", "mediaType": "text/plain", "available": true,
            }],
            "cards": [question, {"kind": "bot_card", "id": display, "summary": "The draft is ready.", "catalogVersion": 1, "revision": 1, "messages": messages}],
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
        assert_eq!(
            store
                .message_attachment(bot, attachment)
                .await
                .unwrap()
                .unwrap()
                .content,
            b"A draft"
        );

        let memory = store
            .memory_snapshot(bot, &Default::default(), &[], |_| None)
            .unwrap();
        let cards = memory.messages[0]
            .text
            .strip_prefix("Reply cards: ")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(cards).unwrap(),
            json!([question, {
                "kind": "bot_card", "id": display, "revision": 1, "summary": "The draft is ready."
            }])
        );
    }

    fn preview_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            metheus_protocol::conversation::PREVIEWS_HEADER,
            "1".parse().unwrap(),
        );
        headers
    }

    #[tokio::test]
    async fn paired_previews_send_initial_rows_then_only_changed_conversations() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let first = store.create_bot("First".into()).await.unwrap().id;
        store.create_bot("Second".into()).await.unwrap();
        let mut stream = conversation_sync(store.clone(), true, preview_headers())
            .await
            .unwrap()
            .into_response()
            .into_body()
            .into_data_stream();
        assert!(
            next_frame(&mut stream)
                .await
                .starts_with("event: caught_up")
        );
        let previews = |frame: String| -> Vec<Value> {
            serde_json::from_str(
                frame
                    .strip_prefix("event: conversation_previews\ndata: ")
                    .unwrap(),
            )
            .unwrap()
        };
        let initial = previews(next_frame(&mut stream).await);
        assert_eq!(initial.len(), 2);
        assert!(
            initial
                .iter()
                .all(|row| row["position"] == "0" && row["status"].is_null())
        );
        let new_bot = store.create_bot("New".into()).await.unwrap().id;
        assert!(
            next_frame(&mut stream)
                .await
                .starts_with("event: bot_list_changed")
        );
        let created = previews(next_frame(&mut stream).await);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0]["bot"], json!(new_bot));
        assert_eq!(created[0]["position"], "0");
        store
            .commit_reply(
                first,
                Uuid::new_v4(),
                "一".repeat(200).into(),
                None,
                Settlement::default(),
            )
            .await
            .unwrap();
        let changed = previews(next_frame(&mut stream).await);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0]["bot"], json!(first));
        assert_eq!(changed[0]["role"], "assistant");
        assert_eq!(changed[0]["text"], "一".repeat(48));
        assert_ne!(changed[0]["position"], "0");
    }

    #[tokio::test]
    async fn library_removal_only_reaches_online_paired_streams() -> anyhow::Result<()> {
        use crate::store::knowledge::{DocumentSource, KnowledgeIndex, NewDocument, ParseStatus};

        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Research".into()).await?.id;
        let library = store.knowledge_index(bot);
        let id = Uuid::new_v4();
        library
            .add(NewDocument {
                id,
                title: "Catalog".into(),
                kind: "file".into(),
                caption: None,
                source_uri: None,
                source: DocumentSource::WorkspaceLink {
                    root_id: "inventory".into(),
                    relative_path: "catalog.md".into(),
                    authorized_at: 1,
                },
                parse_status: ParseStatus::Pending,
                parser_version: "v1".into(),
            })
            .await?;
        let connect = async |paired| {
            let mut stream = conversation_sync(store.clone(), paired, HeaderMap::new())
                .await
                .unwrap()
                .into_response()
                .into_body()
                .into_data_stream();
            assert!(
                next_frame(&mut stream)
                    .await
                    .starts_with("event: caught_up")
            );
            stream
        };
        // Leave one stream unread across a burst larger than the live buffer.
        let mut slow = connect(true).await;
        for revision in 2..=257 {
            library
                .update_metadata(id, format!("Catalog {revision}"), None, None)
                .await?;
        }
        let mut writer = connect(true).await;
        let reader = connect(true).await;
        let mut operator = connect(false).await;
        drop(reader);
        assert_eq!(library.remove(id).await?, Some(258));
        assert!(
            timeout(Duration::from_secs(5), slow.next())
                .await?
                .is_none()
        );
        let mut returning = connect(true).await;
        let changed = next_frame(&mut writer).await;
        let data = changed
            .strip_prefix("event: library_changed\ndata: ")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(data)?,
            json!({"bot_id": bot, "library_revision": 258})
        );
        for stream in [&mut returning, &mut operator] {
            assert!(next_frame(stream).await.starts_with(':'));
        }
        let page = library.search("", 10).await?;
        assert_eq!(page.library_revision, 258);
        assert!(page.documents.is_empty());
        Ok(())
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
        let stream = |paired, headers| {
            let store = store.clone();
            async move {
                conversation_sync(store, paired, headers)
                    .await
                    .unwrap()
                    .into_response()
                    .into_body()
                    .into_data_stream()
            }
        };
        let mut first = stream(true, HeaderMap::new()).await;
        let mut second = stream(true, HeaderMap::new()).await;
        // Even an explicit preview opt-in must not expose messages to an operator.
        let mut operator = stream(false, preview_headers()).await;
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
                        display: None,
                        credential_detail: None,
                        outcome_unknown: None,
                    },
                    None,
                    crate::approvals::Check::database(|_| Ok(true)),
                    send,
                )
                .await
                .unwrap()
        );
        let mut returning = stream(true, HeaderMap::new()).await;
        let preview = store.conversation_previews().await.unwrap().pop().unwrap();
        assert_eq!(preview.text, "History");
        assert_eq!(preview.status, Some(crate::store::PreviewStatus::Approval));

        for connection in [&mut first, &mut second, &mut operator, &mut returning] {
            assert_eq!(
                next_frame(connection).await,
                "event: caught_up\ndata: null\n\n"
            );
        }
        let expected = next_frame(&mut first).await;
        assert!(expected.starts_with("event: device_notification\n"));
        let data = expected
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("Device Notification frame includes data");
        let notification: Value = serde_json::from_str(data).unwrap();
        assert!(notification["sequence"].as_str().is_some());
        assert_eq!(
            notification,
            json!({
                "sequence": notification["sequence"],
                "bot": bot,
                "botName": "Reviewer",
                "kind": "approval_required",
                "destination": "conversation",
            }),
        );
        assert_eq!(next_frame(&mut second).await, expected);
        for connection in [&mut first, &mut second, &mut operator, &mut returning] {
            assert!(next_frame(connection).await.starts_with(':'));
        }
    }
}
