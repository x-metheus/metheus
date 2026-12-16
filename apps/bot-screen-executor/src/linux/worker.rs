//! The reader retains the cancellation handle, never the busy Session. A
//! persistent worker per live desktop also keeps Linux's parent-death signal
//! tied to the thread that actually spawned the X server and its clients.
use super::{
    control::Control,
    display::Display,
    session::{Desktop, Session},
};
use metheus_bot_screen_protocol::{Observation, Operation, Request, ScreenState, State};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};
use uuid::Uuid;

pub(super) struct Job {
    session: Session,
    request: Arc<Request>,
    start: bool,
    done: mpsc::Sender<(Session, State)>,
}

pub(super) struct InFlight {
    pub request: Arc<Request>,
    pub waiting: VecDeque<Request>,
    pub done: mpsc::Receiver<(Session, State)>,
    pub cancelled: Arc<AtomicBool>,
    // The desktop the worker borrowed, if it was already running.
    group: Option<Pid>,
    pub revision: Uuid,
    pub control: Control,
    pub status: Observation,
}

impl InFlight {
    pub fn start(mut session: Session, request: Request, start: bool) -> io::Result<Self> {
        let worker = match session.worker.clone() {
            Some(worker) => worker,
            None => {
                let (send, jobs) = mpsc::channel::<Job>();
                thread::Builder::new()
                    .name("bot-screen".into())
                    .spawn(move || {
                        for Job {
                            mut session,
                            request,
                            start,
                            done,
                        } in jobs
                        {
                            let state = session.execute(&request, start);
                            if session.state() != ScreenState::Active {
                                session.worker = None;
                            }
                            let _ = done.send((session, state));
                        }
                    })?;
                session.worker = Some(send.clone());
                send
            }
        };
        session.cancelled = Arc::default();
        let (send, done) = mpsc::channel();
        let request = Arc::new(request);
        let work = Self {
            request: Arc::clone(&request),
            waiting: VecDeque::new(),
            done,
            cancelled: Arc::clone(&session.cancelled),
            group: match &session.desktop {
                Desktop::Active(display) => Some(display.group()),
                _ => None,
            },
            revision: session.revision,
            control: session.control,
            status: session.observation(),
        };
        worker
            .send(Job {
                session,
                request,
                start,
                done: send,
            })
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(work)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Cancel and end the desktop's processes. A worker blocked on a frozen X
    /// server ignores cancellation until that connection closes. The ID
    /// is still this desktop's, because the worker owns the Display that reaps it.
    /// A desktop that is still starting isn't covered: it only polls for `cancel`.
    pub fn abandon(&self) {
        self.cancel();
        if let Some(group) = self.group {
            let _ = killpg(group, Signal::SIGKILL);
        }
    }

    pub fn transitioning(&self) -> bool {
        matches!(
            self.request.operation,
            Operation::Stop { .. } | Operation::Resume { .. }
        )
    }

    pub fn fencing(&self) -> bool {
        self.transitioning()
            || self.waiting.front().is_some_and(|r| {
                matches!(
                    r.operation,
                    Operation::Stop { .. } | Operation::Resume { .. }
                )
            })
    }

    pub fn probe(&self) -> State {
        if self.fencing() || self.control != Control::Running {
            State::Paused {
                revision: self.revision,
                screen: self.status.screen,
            }
        } else {
            State::Available {
                revision: self.revision,
                observation: Observation {
                    screen: self.status.screen,
                    screenshots: self.status.screenshots,
                    browser_actions: self.status.browser_actions,
                    ..Default::default()
                },
            }
        }
    }
}

impl Session {
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn execute(&mut self, request: &Request, start: bool) -> State {
        if start {
            let Ok(display) = Display::start(&self.cancelled) else {
                return self.unavailable();
            };
            self.desktop = Desktop::Active(Box::new(display));
        }
        if self.cancelled() {
            return self.unavailable();
        }
        match &request.operation {
            Operation::Open { .. } if self.control != Control::Running => {
                // A recovered desktop needs a visible browser, but still requires
                // a fresh Stop before it accepts input. Never reopen a closed
                // window on an existing desktop under human control.
                if start && super::browser::Browser::configured() {
                    self.start_browser(request.bot);
                    if self.browser.is_none() {
                        self.desktop = Desktop::Lost;
                        return self.unavailable();
                    }
                }
                self.paused()
            }
            Operation::Open { .. } => {
                self.start_browser(request.bot);
                self.last_used = Instant::now();
                State::Available {
                    revision: self.revision,
                    observation: self.observation(),
                }
            }
            Operation::Browser { action, .. } => self.browser(request.bot, action),
            Operation::Stop { .. } | Operation::Resume { .. } => self.control(request),
            op => self.observe(op),
        }
    }
}
