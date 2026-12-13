use super::{browser::Browser, display::Display};
use metheus_bot_screen_protocol::{LeaseKind, Observation, Operation, Request, ScreenState, State};
use std::{
    collections::HashMap,
    io::{self, Write},
    time::Instant,
};
use uuid::Uuid;

#[derive(Default)]
pub(super) enum Desktop {
    #[default]
    Idle,
    Active(Box<Display>),
    Lost,
}

pub(super) struct Session {
    pub revision: Uuid,
    pub browser: Option<Browser>,
    pub desktop: Desktop,
    pub leases: HashMap<Uuid, Request>,
    pub last_used: Instant,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            revision: Uuid::new_v4(),
            browser: None,
            desktop: Desktop::Idle,
            leases: HashMap::new(),
            last_used: Instant::now(),
        }
    }
}

impl Session {
    pub fn state(&self) -> ScreenState {
        match self.desktop {
            Desktop::Idle => ScreenState::Idle,
            Desktop::Active(_) => ScreenState::Active,
            Desktop::Lost => ScreenState::Lost,
        }
    }

    pub fn pinned(&self) -> bool {
        !self.leases.is_empty()
    }

    pub fn observation(&self) -> Observation {
        Observation {
            screen: Some(self.state()),
            screenshots: true,
            browser_actions: Browser::configured(),
            ..Default::default()
        }
    }

    pub fn observe(&mut self, op: &Operation) -> State {
        let Desktop::Active(display) = &self.desktop else {
            return self.unavailable();
        };
        let mut observation = self.observation();
        let result = match op {
            Operation::Thumbnail { .. } => display
                .thumbnail()
                .map(|jpeg| observation.jpeg = Some(jpeg)),
            Operation::Frame { lease, .. }
                if self.leases.get(lease).is_some_and(|request| {
                    matches!(
                        request.operation,
                        Operation::Retain {
                            kind: LeaseKind::Viewer,
                            ..
                        }
                    )
                }) =>
            {
                display.frame().map(|jpeg| observation.jpeg = Some(jpeg))
            }
            Operation::Windows { .. } => display
                .windows()
                .map(|titles| observation.windows = Some(titles)),
            Operation::Screenshot { .. } => display
                .screenshot()
                .map(|png| observation.screenshot = Some(png)),
            _ => return self.unavailable(),
        };
        if result.is_err() {
            return self.unavailable();
        }
        if !matches!(op, Operation::Thumbnail { .. }) {
            self.last_used = Instant::now();
        }
        State::Available {
            revision: self.revision,
            observation,
        }
    }

    pub fn unavailable(&self) -> State {
        State::TemporarilyUnavailable {
            screen: Some(self.state()),
        }
    }

    pub fn release_all(&mut self, writer: &mut impl Write) -> io::Result<()> {
        for (lease, request) in self.leases.drain() {
            let state = State::Released {
                revision: self.revision,
                lease,
            };
            writer.write_all(&request.reply(state)?)?;
        }
        Ok(())
    }
}
