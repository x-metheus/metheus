//! Conversation SSE replay. SQLite remains the source of truth when subscribers fall behind.

use std::convert::Infallible;
use std::time::Duration;
use std::vec::IntoIter;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Sse};
use futures::stream;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::{ApiError, BOT_NOT_FOUND, Daemon, Problem, store_error};
use crate::store::{ConversationEvent, SharedMessage, Store};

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
    if !store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let page = Vec::<ConversationEvent>::new().into_iter();
    let events = stream::unfold(
        (store, changes, deletions, after, page, None),
        move |(store, mut changes, mut deletions, mut after, mut page, mut flush_at)| async move {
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
                    flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                    return Some((
                        Ok::<_, Infallible>(event.sse()),
                        (store, changes, deletions, after, page, flush_at),
                    ));
                }
                match store.events_after(bot, after).await {
                    Ok(events) if events.is_empty() => {
                        if let WakeUp::Flush = wait_for_events(&mut changes, flush_at).await? {
                            return Some((
                                Ok(Event::DEFAULT_KEEP_ALIVE),
                                (store, changes, deletions, after, page, None),
                            ));
                        }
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
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

/// Send committed Message History for all Bots, followed by live messages.
pub(super) async fn sync(
    State(daemon): State<Daemon>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    message_history(daemon.store, event_cursor(&headers)?)
        .await
        .map_err(store_error)
}

async fn message_history(store: Store, after: i64) -> anyhow::Result<impl IntoResponse> {
    let changes = store.watch_events();
    let deletions = *changes.borrow();
    // The watch is active before the replay boundary is captured. Commits after it
    // stay available in SQLite and are delivered after the catch-up marker.
    let replay_through = store.message_history_through().await?;
    let history = MessageHistory {
        store,
        changes,
        deletions,
        after,
        replay_through: Some(replay_through),
        page: IntoIter::default(),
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
    flush_at: Option<Instant>,
}

impl MessageHistory {
    async fn next(&mut self) -> Option<Event> {
        loop {
            let deletions = *self.changes.borrow();
            if deletions != self.deletions {
                self.deletions = deletions;
                self.page = IntoIter::default();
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
            match self
                .store
                .shared_messages_after(self.after, self.replay_through.unwrap_or(i64::MAX))
                .await
            {
                Ok(entries) if !entries.is_empty() => self.page = entries.into_iter(),
                Ok(_) if self.replay_through.take().is_some() => {
                    self.flush_at = Some(Instant::now() + BURST_FLUSH_DELAY);
                    return Some(Event::default().event("caught_up").data("null"));
                }
                Ok(_) => {
                    if let WakeUp::Flush = wait_for_events(&mut self.changes, self.flush_at).await?
                    {
                        self.flush_at = None;
                        return Some(Event::DEFAULT_KEEP_ALIVE);
                    }
                }
                Err(error) => {
                    store_error(error);
                    return None;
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
    use futures::StreamExt;
    use tokio::time::timeout;

    use super::*;
    use crate::store::work::Settlement;

    #[tokio::test]
    async fn a_commit_during_catch_up_is_delivered_after_the_marker() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path(), &[0; 32]).unwrap();
        let first = store.create_bot("First".into()).await.unwrap().id;
        let second = store.create_bot("Second".into()).await.unwrap().id;
        let (_, replayed) = store
            .commit_reply(
                first,
                "Already committed".into(),
                None,
                Settlement::default(),
            )
            .await
            .unwrap();
        let mut response = message_history(store.clone(), 0)
            .await
            .unwrap()
            .into_response()
            .into_body()
            .into_data_stream();
        let (_, live) = store
            .commit_reply(
                second,
                "Committed during replay".into(),
                None,
                Settlement::default(),
            )
            .await
            .unwrap();

        let mut frames = Vec::new();
        for _ in 0..3 {
            let frame = timeout(Duration::from_secs(5), response.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let frame = str::from_utf8(&frame).unwrap();
            frames.push(
                frame
                    .lines()
                    .take_while(|line| !line.starts_with("data: "))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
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
}
