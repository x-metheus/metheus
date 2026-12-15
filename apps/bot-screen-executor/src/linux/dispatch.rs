use super::{
    control::Control,
    session::{Desktop, Session},
    worker::InFlight,
};
use metheus_bot_screen_protocol::{
    LeaseKind, Operation, Request, ScreenState, State, browser::Action,
};
use std::{
    collections::{HashMap, HashSet},
    env,
    io::{self, Write},
    sync::{atomic::Ordering, mpsc::TryRecvError},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(super) struct Screens {
    sessions: HashMap<Uuid, Session>,
    busy: HashMap<Uuid, InFlight>,
    // Never reactivate a control revision, even after desktop loss or idle reclamation.
    control_revisions: HashSet<Uuid>,
    idle: Duration,
}

fn setting(name: &str, default: u32) -> io::Result<u32> {
    let Some(raw) = env::var_os(name) else {
        return Ok(default);
    };
    raw.to_str()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|v| (1..=i32::MAX as u32).contains(v))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, name.to_owned()))
}

impl Screens {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            sessions: HashMap::new(),
            busy: HashMap::new(),
            control_revisions: HashSet::new(),
            idle: Duration::from_secs(setting("METHEUS_BOT_SCREEN_IDLE_SECONDS", 900)?.into()),
        })
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(if self.busy.is_empty() { 100 } else { 5 })
    }

    pub fn maintain(&mut self, writer: &mut impl Write) -> io::Result<()> {
        let mut completed = Vec::new();
        for (&bot, work) in &self.busy {
            match work.done.try_recv() {
                Ok(result) => completed.push((bot, result)),
                Err(TryRecvError::Empty) => (),
                Err(TryRecvError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
        for (bot, (session, mut state)) in completed {
            let work = self.busy.remove(&bot).expect("completed worker");
            // Do not publish a late result after cancellation. No transition
            // runs until this worker has returned ownership of the desktop.
            if !work.transitioning()
                && (work.cancelled.load(Ordering::Acquire) || session.revision != work.revision)
            {
                state = State::Interrupted {
                    revision: work.revision,
                };
            }
            writer.write_all(&work.request.reply(state)?)?;
            self.sessions.insert(bot, session);
            for request in work.waiting {
                self.dispatch(request, writer)?;
            }
        }
        for session in self.sessions.values_mut() {
            if session.state() != ScreenState::Active {
                continue;
            }
            if !session.display_alive() {
                session.release_all(writer)?;
                *session = Session {
                    desktop: Desktop::Lost,
                    control: if session.control == Control::Running {
                        Control::Running
                    } else {
                        Control::Paused
                    },
                    ..Session::default()
                };
            } else if !session.pinned() && session.last_used.elapsed() >= self.idle {
                *session = Session::default();
            }
        }
        Ok(())
    }

    pub fn dispatch(&mut self, request: Request, writer: &mut impl Write) -> io::Result<()> {
        let bot = request.bot;
        if let Operation::Stop { next_revision, .. } | Operation::Resume { next_revision, .. } =
            request.operation
            && self.control_revisions.contains(&next_revision)
        {
            return writer
                .write_all(&request.reply(State::TemporarilyUnavailable { screen: None })?);
        }
        if matches!(request.operation, Operation::Delete {}) {
            if let Some(work) = self.busy.get_mut(&bot) {
                // The worker owns the desktop. Reclaim it before acknowledging
                // deletion, ahead of every queued (revision-bound) operation.
                work.abandon();
                work.waiting.push_front(request);
                return Ok(());
            }
            if let Some(mut session) = self.sessions.remove(&bot) {
                session.release_all(writer)?;
                // Dropping Display terminates and waits for its process group.
                drop(session);
            }
            return writer.write_all(&request.reply(State::Deleted {})?);
        }
        if let Some(work) = self.busy.get_mut(&bot) {
            return work.enqueue(request, writer);
        }
        let op = &request.operation;
        if let Operation::Release { revision, lease } = op {
            if let Some(session) = self.sessions.get_mut(&bot)
                && session.revision == *revision
                && session.leases.remove(lease).is_some()
            {
                session.last_used = Instant::now();
            }
            return Ok(());
        }
        if matches!(op, Operation::Cancel { .. }) {
            return Ok(());
        }
        let session = self.sessions.entry(bot).or_default();
        let revision = session.revision;
        let state = match *op {
            _ if op.revision().is_some_and(|r| r != revision) => session.unavailable(),
            Operation::Resume { .. } if session.control != Control::Stopped => {
                session.unavailable()
            }
            Operation::Stop { next_revision, .. } | Operation::Resume { next_revision, .. } => {
                self.control_revisions.extend([revision, next_revision]);
                session.release_all(writer)?;
                if session.state() == ScreenState::Active {
                    let session = self.sessions.remove(&bot).expect("ready session");
                    self.busy
                        .insert(bot, InFlight::start(session, request, false)?);
                    return Ok(());
                }
                session.control(&request)
            }
            Operation::Retain {
                kind: LeaseKind::Controller,
                ..
            } if session.control != Control::Stopped => session.unavailable(),
            _ if session.control != Control::Running
                && !matches!(
                    op,
                    Operation::Open { .. }
                        | Operation::Retain {
                            kind: LeaseKind::Controller,
                            ..
                        }
                ) =>
            {
                session.paused()
            }
            Operation::Probe {} => State::Available {
                revision,
                observation: session.observation(),
            },
            Operation::Retain { lease, kind, .. }
                if let Desktop::Active(display) = &session.desktop
                    && !session.leases.contains_key(&lease) =>
            {
                let mut observation = session.observation();
                if matches!(kind, LeaseKind::Viewer | LeaseKind::Controller) {
                    observation.rfb_socket = Some(display.rfb_socket());
                }
                session.leases.insert(lease, request.clone());
                State::Available {
                    revision,
                    observation,
                }
            }
            Operation::Retain { .. } => session.unavailable(),
            Operation::Close { .. } if session.pinned() => State::Pinned { revision },
            Operation::Close { .. } => {
                *session = Session::default();
                State::Available {
                    revision,
                    observation: session.observation(),
                }
            }
            _ => {
                let start = match op {
                    Operation::Windows { .. }
                    | Operation::Screenshot { .. }
                    | Operation::Browser {
                        action: Action::WebOpen { .. },
                        ..
                    } => session.state() == ScreenState::Idle,
                    Operation::Open { .. } => session.state() != ScreenState::Active,
                    _ => false,
                };
                let session = self.sessions.remove(&bot).expect("ready session");
                self.busy
                    .insert(bot, InFlight::start(session, request, start)?);
                return Ok(());
            }
        };
        writer.write_all(&request.reply(state)?)
    }
}

impl InFlight {
    fn enqueue(&mut self, request: Request, writer: &mut impl Write) -> io::Result<()> {
        let revision = self.revision;
        let state = match request.operation {
            Operation::Cancel { target } => {
                // A dropped caller must not undo an admitted pause fence.
                if target == self.request.id && !self.transitioning() {
                    self.cancel();
                }
                self.waiting.retain(|r| {
                    r.id != target
                        || matches!(
                            r.operation,
                            Operation::Stop { .. }
                                | Operation::Resume { .. }
                                | Operation::Delete {}
                        )
                });
                return Ok(());
            }
            Operation::Probe {} => self.probe(),
            Operation::Release { revision: r, .. } if r != revision => return Ok(()),
            _ if request.operation.revision() != Some(revision) => State::TemporarilyUnavailable {
                screen: self.status.screen,
            },
            Operation::Stop { .. } | Operation::Resume { .. } if self.fencing() => {
                State::TransitionInProgress { revision }
            }
            Operation::Resume { .. } if self.control != Control::Stopped => {
                State::TemporarilyUnavailable {
                    screen: self.status.screen,
                }
            }
            Operation::Stop { .. } | Operation::Resume { .. } => {
                self.cancel();
                self.waiting.push_front(request);
                return Ok(());
            }
            _ if self.waiting.len() >= 128
                && !matches!(request.operation, Operation::Release { .. }) =>
            {
                State::QueueFull { revision }
            }
            _ => {
                self.waiting.push_back(request);
                return Ok(());
            }
        };
        writer.write_all(&request.reply(state)?)
    }
}

impl Drop for Screens {
    fn drop(&mut self) {
        for work in self.busy.values() {
            work.cancel();
        }
        for work in self.busy.values() {
            let _ = work.done.recv();
        }
    }
}
