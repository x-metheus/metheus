//! A connection can disappear at any await. Fence synchronously, then let a detached
//! transition finish persistence and executor cleanup even if the requester goes away.

mod help;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::{Stream, stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    sync::watch,
    time::{Duration, Instant, sleep_until},
};
use uuid::Uuid;

use super::{BotComputer, ScreenState, State, VERSION};
use crate::{store::Store, stream_event::StreamEvent};

#[derive(Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    rename = "ScreenCommand",
    tag = "action",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Action {
    Takeover,
    Assist { request: Uuid },
    Reopen,
    Handback,
    Input { text: String },
    Event { event: InputEvent },
}

/// Coordinates are native Bot Screen pixels. Wheel deltas are signed steps.
#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    rename = "ScreenInputEvent",
    tag = "kind",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum InputEvent {
    Move {
        x: u16,
        y: u16,
    },
    Button {
        x: u16,
        y: u16,
        button: u8,
        pressed: bool,
    },
    Wheel {
        x: u16,
        y: u16,
        dx: i8,
        dy: i8,
    },
    Key {
        code: String,
        pressed: bool,
    },
}

impl InputEvent {
    fn valid(&self) -> bool {
        let on_screen = |x: u16, y: u16| x < 1280 && y < 800;
        match *self {
            Self::Move { x, y } => on_screen(x, y),
            Self::Button { x, y, button, .. } => on_screen(x, y) && (1..=3).contains(&button),
            Self::Wheel { x, y, dx, dy } => {
                on_screen(x, y)
                    && (dx != 0 || dy != 0)
                    && dx.unsigned_abs() <= 4
                    && dy.unsigned_abs() <= 4
            }
            Self::Key { ref code, .. } => {
                (1..=32).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric())
            }
        }
    }
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "ScreenControlStatus", rename_all = "snake_case")]
enum Status {
    Running,
    Stopping,
    Controlled,
    Paused,
    FailedToStop,
    HandingBack,
}

#[derive(Clone, Copy, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "ScreenControlFailure", rename_all = "snake_case")]
enum Failure {
    Storage,
    ExecutorUnavailable,
    ScreenLost,
    ScreenLimit,
    StopUnconfirmed,
    HandbackUnconfirmed,
}

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ScreenControl {
    connection: Uuid,
    revision: Uuid,
    controller: bool,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Failure>,
}

#[derive(Clone, Copy)]
struct Snapshot {
    status: Status,
    revision: Uuid,
    reason: Option<Failure>,
    owner: Option<Uuid>,
}

impl Snapshot {
    fn new(status: Status, owner: Option<Uuid>) -> Self {
        Self {
            status,
            revision: Uuid::new_v4(),
            reason: None,
            owner,
        }
    }
}

struct Screen {
    state: watch::Sender<Snapshot>,
    connections: HashMap<Uuid, Uuid>,
    help: HashMap<Uuid, help::Pending>,
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            state: watch::Sender::new(Snapshot::new(Status::Running, None)),
            connections: HashMap::new(),
            help: HashMap::new(),
        }
    }
}

#[derive(Clone, Default)]
pub struct Controls {
    screens: Arc<Mutex<HashMap<Uuid, Screen>>>,
    store: Option<Store>,
}

impl Controls {
    fn screen<T>(&self, bot: Uuid, f: impl FnOnce(&mut Screen) -> T) -> T {
        let mut screens = self.screens.lock().expect("computer controls poisoned");
        f(screens.entry(bot).or_default())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ControlFeed {
    Status,
    WithFrames,
}

struct Connection {
    computer: BotComputer,
    bot: Uuid,
    id: Uuid,
    feed: ControlFeed,
    previous: Option<String>,
    due: Instant,
}

impl Connection {
    async fn frame(&mut self, revision: Uuid) -> Option<StreamEvent> {
        sleep_until(self.due).await;
        self.due = Instant::now() + Duration::from_millis(250);
        let request =
            json!({"version":VERSION,"op":"control_frame","bot":self.bot,"revision":revision});
        let State::ControlFrame {
            revision: ack,
            jpeg,
        } = self.computer.exchange(self.bot, request).await?
        else {
            return None;
        };
        if revision != ack {
            return None;
        }
        if self.previous.as_ref() == Some(&jpeg) {
            return Some(StreamEvent::json("unchanged", json!({})));
        }
        if jpeg.len() > 1_398_104 || super::jpeg_dimensions(&jpeg) != Some((1280, 800)) {
            return None;
        }
        self.previous = Some(jpeg);
        Some(StreamEvent::json("frame", json!({"jpeg": self.previous})))
    }

    async fn next(&mut self, events: &mut watch::Receiver<Snapshot>) -> Option<StreamEvent> {
        // Deliver a grant before sampling. A control change cancels even an
        // in-flight frame and the next grant always starts with a full frame.
        let state = *events.borrow();
        if self.feed == ControlFeed::WithFrames
            && state.status == Status::Controlled
            && state.owner == Some(self.id)
        {
            tokio::select! {
                biased;
                result = events.changed() => result.ok()?,
                frame = self.frame(state.revision) => {
                    if !events.has_changed().ok()? { return frame; }
                }
            }
        } else {
            events.changed().await.ok()?;
        }
        self.previous = None;
        let state = *events.borrow_and_update();
        let control = ScreenControl {
            connection: self.id,
            revision: state.revision,
            controller: state.owner == Some(self.id),
            status: state.status,
            reason: state.reason,
        };
        Some(StreamEvent::json("control", control))
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.computer.disconnect(self.bot, self.id);
    }
}

pub enum ControlError {
    Conflict,
    Unavailable,
}

impl BotComputer {
    /// Install all pause fences before recovery starts. Never restore a human grant.
    /// A surviving executor still needs to release any old input and confirm cleanup.
    pub async fn restore(mut self, store: &Store) -> anyhow::Result<Self> {
        let Self::Official { controls, .. } = &mut self else {
            return Ok(self);
        };
        let paused = store
            .with_connection(|db| {
                let mut query =
                    db.prepare("SELECT bot_id FROM bot_computer_pauses WHERE handed_back = 0")?;
                Ok(query
                    .query_map([], |row| Ok(Uuid::from_bytes(row.get(0)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        controls.store = Some(store.clone());
        let controls = controls.clone();
        for bot in paused {
            store.scheduled_pauses.restore(bot);
            let state = controls.screen(bot, |screen| {
                screen
                    .state
                    .send_replace(Snapshot::new(Status::Stopping, None));
                screen.state.clone()
            });
            let computer = self.clone();
            tokio::spawn(async move { computer.stop(bot, state).await });
        }
        Ok(self)
    }

    fn controls(&self) -> Option<&Controls> {
        match self {
            Self::Official {
                socket: Some(_),
                controls,
            } if controls.store.is_some() => Some(controls),
            _ => None,
        }
    }

    fn watch(&self, bot: Uuid) -> Option<watch::Receiver<Snapshot>> {
        let Self::Official { controls, .. } = self else {
            return None;
        };
        Some(controls.screen(bot, |screen| screen.state.subscribe()))
    }

    /// Capture before discovery or queueing. This changes even if a restarted
    /// executor reports the same screen revision after a complete handback.
    pub fn automation_revision(&self, bot: Uuid) -> Option<Uuid> {
        let state = *self.watch(bot)?.borrow();
        (state.status == Status::Running).then_some(state.revision)
    }

    /// Cancel queued work on takeover and discard results from a past grant.
    pub async fn while_running<T>(
        &self,
        bot: Uuid,
        revision: Uuid,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let mut state = self.watch(bot)?;
        let current = *state.borrow();
        if current.status != Status::Running || current.revision != revision {
            return None;
        }
        tokio::select! {
            biased;
            _ = state.changed() => None,
            result = work => (state.borrow().revision == revision).then_some(result),
        }
    }

    /// Preserve the caller's turn while paused. A dropped caller cancels the wait
    /// without leaving a retry in the executor or retaining an approval.
    pub async fn wait_for_handback(&self, bot: Uuid) {
        if let Some(mut state) = self.watch(bot) {
            let _ = state
                .wait_for(|snapshot| snapshot.status == Status::Running)
                .await;
        }
    }

    pub fn connect(
        &self,
        bot: Uuid,
        device: Uuid,
    ) -> Option<impl Stream<Item = StreamEvent> + use<>> {
        self.connect_feed(bot, device, ControlFeed::Status)
    }

    pub fn connect_feed(
        &self,
        bot: Uuid,
        device: Uuid,
        feed: ControlFeed,
    ) -> Option<impl Stream<Item = StreamEvent> + use<>> {
        let controls = self.controls()?;
        let id = Uuid::new_v4();
        let mut events = controls.screen(bot, |screen| {
            screen.connections.insert(id, device);
            screen.state.subscribe()
        });
        events.mark_changed();
        let connection = Connection {
            computer: self.clone(),
            bot,
            id,
            feed,
            previous: None,
            due: Instant::now(),
        };
        Some(stream::unfold(
            (connection, events),
            |(mut connection, mut events)| async move {
                let event = connection.next(&mut events).await?;
                Some((event, (connection, events)))
            },
        ))
    }

    pub async fn change(
        &self,
        bot: Uuid,
        device: Uuid,
        connection: Uuid,
        revision: Uuid,
        action: Action,
    ) -> Result<(), ControlError> {
        let controls = self.controls().ok_or(ControlError::Unavailable)?;
        let target = if let Action::Assist { request } = action {
            let live = controls.screen(bot, |screen| {
                screen.connections.get(&connection) == Some(&device)
                    && screen.state.borrow().revision == revision
                    && screen.help.contains_key(&request)
            });
            if !live {
                return Err(ControlError::Conflict);
            }
            let Ok((target, Some(ScreenState::Active))) = self.screen_state(bot).await else {
                return Err(ControlError::Unavailable);
            };
            Some(target)
        } else {
            None
        };
        let state = controls.screen(bot, |screen| {
            let current = *screen.state.borrow();
            if current.revision != revision || screen.connections.get(&connection) != Some(&device)
            {
                return Err(ControlError::Conflict);
            }
            let owner = current.owner == Some(connection);
            match &action {
                Action::Assist { request } if current.status == Status::Running => {
                    // Consume the exact live request under the same lock that fences
                    // automation. A duplicate click or a concurrent cancel cannot win twice.
                    let pending = screen.help.get(request).ok_or(ControlError::Conflict)?;
                    if !target.is_some_and(|target| pending.matches(revision, target)) {
                        return Err(ControlError::Conflict);
                    }
                    screen
                        .state
                        .send_replace(Snapshot::new(Status::Stopping, Some(connection)));
                }
                Action::Takeover | Action::Reopen
                    if matches!(
                        current.status,
                        Status::Running | Status::Paused | Status::FailedToStop
                    ) && (matches!(action, Action::Takeover)
                        || matches!(current.reason, Some(Failure::ScreenLost))) =>
                {
                    screen
                        .state
                        .send_replace(Snapshot::new(Status::Stopping, Some(connection)));
                }
                Action::Handback
                    if current.status == Status::Paused
                        || (owner && current.status == Status::Controlled) =>
                {
                    screen
                        .state
                        .send_replace(Snapshot::new(Status::HandingBack, None));
                }
                Action::Input { text }
                    if owner
                        && current.status == Status::Controlled
                        && !text.is_empty()
                        && !text.contains('\0') => {}
                Action::Event { event }
                    if owner && current.status == Status::Controlled && event.valid() => {}
                _ => return Err(ControlError::Conflict),
            }
            if matches!(
                action,
                Action::Assist { .. } | Action::Takeover | Action::Reopen
            ) {
                if let Some(store) = &controls.store {
                    store.scheduled_pauses.pause(bot);
                }
                // Both the drawer and a Conversation action invalidate the
                // whole Bot's control revision. No old request can grant input
                // again. Wake its caller only after explicit handback so it
                // can recheck what the user did, including unfinished steps.
                for (_, pending) in screen.help.drain() {
                    pending.takeover();
                }
            }
            Ok(screen.state.clone())
        })?;
        let computer = self.clone();
        match action {
            Action::Assist { .. } | Action::Takeover | Action::Reopen => tokio::spawn(async move {
                if computer.persist(bot, true).await.is_err() {
                    // Storage failure must never leave previously dispatched input running
                    // unchecked or turn a successful drain into a human grant.
                    let _ = computer.drain(bot).await;
                    failed(&state, Failure::Storage);
                    return Err(ControlError::Unavailable);
                }
                tokio::spawn(async move {
                    let target = if matches!(action, Action::Reopen) {
                        match computer.reopen_paused(bot, &state).await {
                            Ok(revision) => Some(revision),
                            Err(reason) => return failed(&state, reason),
                        }
                    } else {
                        target
                    };
                    computer.stop_target(bot, state, target).await;
                });
                Ok(())
            })
            .await
            .map_err(|_| ControlError::Unavailable)?,
            Action::Handback => {
                tokio::spawn(async move { computer.resume(bot, revision, state).await });
                Ok(())
            }
            Action::Input { .. } | Action::Event { .. } => {
                let mut changed = state.subscribe();
                if changed.borrow().revision != revision {
                    return Err(ControlError::Conflict);
                }
                let mut request =
                    json!({"version":VERSION,"op":"input","bot":bot,"revision":revision});
                if let Action::Input { text } = action {
                    request["text"] = json!(text);
                } else if let Action::Event { event } = action {
                    request["event"] = json!(event);
                }
                tokio::select! {
                    biased;
                    _ = changed.changed() => Err(ControlError::Conflict),
                    reply = self.exchange(bot, request) => match reply {
                        _ if changed.borrow().revision != revision => Err(ControlError::Conflict),
                        Some(State::Delivered {revision: ack}) if ack == revision => Ok(()),
                        _ => Err(ControlError::Unavailable),
                    }
                }
            }
        }
    }

    async fn persist(&self, bot: Uuid, paused: bool) -> anyhow::Result<()> {
        let store = self
            .controls()
            .and_then(|controls| controls.store.as_ref())
            .ok_or_else(|| anyhow::anyhow!("unsupported computer"))?;
        store
            .with_connection(move |db| {
                if paused {
                    db.execute(
                        "INSERT INTO bot_computer_pauses(bot_id) VALUES (?) ON CONFLICT DO UPDATE SET handed_back = 0",
                        [bot.as_bytes()],
                    )?;
                } else {
                    // A continuing Turn or Run keeps its owner across Takeover.
                    // Protect its completed work just like a recovered attempt,
                    // before making the handback visible to any waiting caller.
                    let tx = db.transaction()?;
                    crate::store::recovery::protect_computer_receipts(&tx, bot)?;
                    tx.execute(
                        "UPDATE bot_computer_pauses SET handed_back = 1 WHERE bot_id = ?",
                        [bot.as_bytes()],
                    )?;
                    tx.commit()?;
                }
                Ok(())
            })
            .await
    }

    // Replacing a lost desktop is explicit. An open is never proof that the
    // new desktop has stopped, even when its reply still reports a pause.
    async fn reopen_paused(
        &self,
        bot: Uuid,
        state: &watch::Sender<Snapshot>,
    ) -> Result<Uuid, Failure> {
        let probe = json!({"version":VERSION,"op":"probe","bot":bot});
        let Some(State::Paused {
            revision: Some(revision),
            ..
        }) = self.exchange(bot, probe.clone()).await
        else {
            return Err(Failure::ExecutorUnavailable);
        };
        if state.borrow().owner.is_none() {
            return Err(Failure::ScreenLost);
        }
        let open = json!({"version":VERSION,"op":"open","bot":bot,"revision":revision});
        let mut reply = self.exchange(bot, open).await;
        let mut changes = state.subscribe();
        // Bound even a half-open controller's place in the queue. Only the
        // executor admits the waiter. Never repeat the open or follow a new target.
        let deadline = Instant::now() + Duration::from_secs(60);
        while let Some(State::Paused {
            revision: Some(current),
            screen: Some(screen),
        }) = reply
        {
            if current != revision {
                return Err(Failure::ExecutorUnavailable);
            }
            match screen {
                ScreenState::Active => return Ok(revision),
                ScreenState::Lost | ScreenState::Idle => return Err(Failure::ScreenLost),
                ScreenState::Queued => {}
            }
            if state.borrow().reason.is_none() {
                state.send_modify(|s| s.reason = Some(Failure::ScreenLimit));
            }
            reply = tokio::select! {
                biased;
                _ = changes.wait_for(|s| s.owner.is_none()) => break,
                _ = sleep_until(deadline) => break,
                result = async {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    self.exchange(bot, probe.clone()).await
                } => result,
            };
        }

        // A disconnect, timeout or lost reply must not leave a queued open.
        // If admission won the race, finish the stop without granting input.
        state.send_if_modified(|s| s.owner.take().is_some());
        let cancel = json!({"version":VERSION,"op":"cancel","bot":bot,"revision":revision});
        match self.exchange(bot, cancel).await {
            Some(State::Paused {
                screen: Some(ScreenState::Idle | ScreenState::Lost),
                ..
            }) => Err(Failure::ScreenLost),
            Some(State::TemporarilyUnavailable { .. }) => Ok(revision),
            _ => Err(Failure::ExecutorUnavailable),
        }
    }

    async fn drain(&self, bot: Uuid) -> Result<Uuid, Failure> {
        let request = json!({"version":VERSION,"op":"probe","bot":bot});
        let Some(
            State::Available { revision, .. }
            | State::Paused {
                revision: Some(revision),
                ..
            },
        ) = self.exchange(bot, request).await
        else {
            return Err(Failure::ExecutorUnavailable);
        };
        self.drain_revision(bot, revision).await
    }

    async fn drain_revision(&self, bot: Uuid, revision: Uuid) -> Result<Uuid, Failure> {
        let next = Uuid::new_v4();
        let request = json!({"version":VERSION,"op":"stop","bot":bot,"revision":revision,"next_revision":next});
        match self.exchange(bot, request).await {
            Some(State::Stopped {
                revision,
                input_idle: true,
                observation_idle: true,
                cleanup_complete: true,
                target_verified: true,
            }) if revision == next => Ok(next),
            Some(State::TemporarilyUnavailable {
                screen: Some(ScreenState::Idle | ScreenState::Lost),
            }) => Err(Failure::ScreenLost),
            _ => Err(Failure::StopUnconfirmed),
        }
    }

    async fn stop(&self, bot: Uuid, state: watch::Sender<Snapshot>) {
        self.stop_target(bot, state, None).await;
    }

    async fn stop_target(&self, bot: Uuid, state: watch::Sender<Snapshot>, target: Option<Uuid>) {
        // Never upgrade an accepted help request to a replacement desktop.
        let drained = match target {
            Some(revision) => self.drain_revision(bot, revision).await,
            None => self.drain(bot).await,
        };
        match drained {
            Ok(next) => state.send_modify(|current| {
                current.revision = next;
                current.reason = None;
                current.status = if current.owner.is_some() {
                    Status::Controlled
                } else {
                    Status::Paused
                };
            }),
            Err(reason) => failed(&state, reason),
        }
    }

    async fn resume(&self, bot: Uuid, revision: Uuid, state: watch::Sender<Snapshot>) {
        let next = Uuid::new_v4();
        let request = json!({"version":VERSION,"op":"resume","bot":bot,"revision":revision,"next_revision":next});
        match self.exchange(bot, request).await {
            Some(State::TemporarilyUnavailable {
                screen: Some(ScreenState::Idle | ScreenState::Lost),
            }) => failed(&state, Failure::ScreenLost),
            Some(State::Available {
                revision,
                observation,
            }) if revision == next
                && matches!(observation.screen, None | Some(ScreenState::Active)) =>
            {
                if self.persist(bot, false).await.is_err() {
                    return failed(&state, Failure::Storage);
                }
                if let Some(controls) = self.controls() {
                    controls.screen(bot, |_| {
                        let running = Snapshot::new(Status::Running, None);
                        state.send_replace(running);
                        if let Some(store) = &controls.store {
                            store.scheduled_pauses.handback(bot, running.revision);
                        }
                    });
                }
            }
            _ => failed(&state, Failure::HandbackUnconfirmed),
        }
    }

    /// A stalled SSE reader might never poll the pairing revocation. Revoke
    /// control immediately, without waiting for the response body to be dropped.
    pub fn disconnect_device(&self, device: Uuid) {
        let Some(controls) = self.controls() else {
            return;
        };
        let mut expired = Vec::new();
        for (&bot, screen) in controls
            .screens
            .lock()
            .expect("computer controls poisoned")
            .iter()
        {
            for (&id, &owner) in &screen.connections {
                if owner == device {
                    expired.push((bot, id));
                }
            }
        }
        for (bot, id) in expired {
            self.disconnect(bot, id);
        }
    }

    fn disconnect(&self, bot: Uuid, id: Uuid) {
        let Some(controls) = self.controls() else {
            return;
        };
        controls.screen(bot, |screen| {
            screen.connections.remove(&id);
            let mut cleanup = false;
            screen.state.send_if_modified(|current| {
                if current.owner != Some(id) {
                    return false;
                }
                cleanup = current.status == Status::Controlled;
                if cleanup {
                    *current = Snapshot::new(Status::Stopping, None);
                } else {
                    current.owner = None;
                }
                true
            });
            if cleanup {
                let state = screen.state.clone();
                let computer = self.clone();
                tokio::spawn(async move { computer.stop(bot, state).await });
            }
        });
    }
}

fn failed(state: &watch::Sender<Snapshot>, reason: Failure) {
    state.send_replace(Snapshot {
        reason: Some(reason),
        ..Snapshot::new(Status::FailedToStop, None)
    });
}
