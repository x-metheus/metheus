use super::{
    display::Display,
    session::{Desktop, Session},
};
use metheus_bot_screen_protocol::{Operation, Request, ScreenState, State, browser::Action};
use std::{
    collections::HashMap,
    env,
    io::{self, Write},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(super) struct Screens {
    sessions: HashMap<Uuid, Session>,
    limit: usize,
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
            limit: setting("METHEUS_BOT_SCREEN_LIMIT", 2)? as usize,
            idle: Duration::from_secs(setting("METHEUS_BOT_SCREEN_IDLE_SECONDS", 900)?.into()),
        })
    }

    pub fn maintain(&mut self, writer: &mut impl Write) -> io::Result<()> {
        for session in self.sessions.values_mut() {
            let Desktop::Active(display) = &mut session.desktop else {
                continue;
            };
            if !display.alive(|pid| {
                // A closed browser ends only its page handles. Keep the desktop,
                // revision, leases and any Takeover until explicit Handback.
                if session.browser.as_ref().is_some_and(|b| b.exited(pid)) {
                    session.browser = None;
                }
            }) {
                session.release_all(writer)?;
                *session = Session {
                    desktop: Desktop::Lost,
                    ..Session::default()
                };
            } else if !session.pinned() && session.last_used.elapsed() >= self.idle {
                *session = Session::default();
            }
        }
        Ok(())
    }

    fn make_room(&mut self) -> bool {
        let active = |s: &&Session| s.state() == ScreenState::Active;
        if self.sessions.values().filter(active).count() < self.limit {
            return true;
        }
        let victim = self
            .sessions
            .values_mut()
            .filter(|s| s.state() == ScreenState::Active && !s.pinned())
            .min_by_key(|s| s.last_used);
        if let Some(session) = victim {
            *session = Session::default();
            return true;
        }
        false
    }

    pub fn dispatch(&mut self, request: &Request) -> Option<State> {
        let op = &request.operation;
        if let Operation::Release { revision, lease } = op {
            if let Some(session) = self.sessions.get_mut(&request.bot)
                && session.revision == *revision
                && session.leases.remove(lease).is_some()
            {
                session.last_used = Instant::now();
            }
            return None;
        }
        if let Operation::Cancel { target } = op {
            if let Some(session) = self.sessions.get_mut(&request.bot) {
                session.cancel(*target);
            }
            return None;
        }
        let session = self.sessions.entry(request.bot).or_default();
        let revision = session.revision;
        if op.revision().is_some_and(|r| r != revision) {
            return Some(session.unavailable());
        }
        let lazy = matches!(
            op,
            Operation::Windows { .. }
                | Operation::Screenshot { .. }
                | Operation::Browser {
                    action: Action::WebOpen { .. },
                    ..
                }
        ) && session.state() == ScreenState::Idle;
        if lazy || (matches!(op, Operation::Open { .. }) && session.state() != ScreenState::Active)
        {
            if !self.make_room() {
                return Some(State::Busy { revision });
            }
            let session = self.sessions.get_mut(&request.bot)?;
            let Ok(display) = Display::start() else {
                return Some(session.unavailable());
            };
            session.desktop = Desktop::Active(Box::new(display));
        }
        let session = self.sessions.get_mut(&request.bot)?;
        match *op {
            Operation::Probe {} => (),
            Operation::Stop { .. }
            | Operation::Resume { .. }
            | Operation::ControlFrame { .. }
            | Operation::Input { .. } => return Some(session.control(request)),
            Operation::Browser { ref action, .. } => {
                return Some(session.browser(request.bot, action));
            }
            Operation::Open { .. } => {
                session.start_browser(request.bot);
                session.last_used = Instant::now();
            }
            Operation::Windows { .. }
            | Operation::Screenshot { .. }
            | Operation::Thumbnail { .. }
            | Operation::Frame { .. } => return Some(session.observe(op)),
            Operation::Retain { lease, .. }
                if session.state() == ScreenState::Active
                    && !session.leases.contains_key(&lease) =>
            {
                session.leases.insert(lease, request.clone());
            }
            Operation::Close { .. } if session.pinned() => return Some(State::Busy { revision }),
            // Acknowledge the old revision. Only a fresh probe can obtain the new one.
            Operation::Close { .. } => *session = Session::default(),
            _ => return Some(session.unavailable()),
        }
        Some(State::Available {
            revision,
            observation: session.observation(),
        })
    }
}
