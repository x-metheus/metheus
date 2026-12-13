//! The daemon owns the durable pause and the controller identity. A local
//! grant applies only to a successfully drained desktop at one revision.
mod input;

use super::{
    display::Display,
    session::{Desktop, Session},
};
use metheus_bot_screen_protocol::{Operation, Request, State};
use std::time::Instant;
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{AtomEnum, BUTTON_RELEASE_EVENT, ConnectionExt, KEY_RELEASE_EVENT, KeyButMask},
        xtest::ConnectionExt as _,
    },
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Control {
    Running,
    Paused,
    Stopped,
}

impl Display {
    fn window_property(&self, window: u32, name: &[u8]) -> Result<Option<u32>> {
        let conn = &self.connection;
        let atom = conn.intern_atom(false, name)?.reply()?.atom;
        let reply = conn
            .get_property(false, window, atom, AtomEnum::WINDOW, 0, 1)?
            .reply()?;
        Ok(reply
            .value32()
            .and_then(|mut values| values.next())
            .filter(|id| *id > 1))
    }

    // The authenticated connection selects the Bot. Require the actual focus
    // to belong to Openbox's active top-level window on this screen, including
    // the case where a child widget owns keyboard focus.
    fn foreground(&self) -> Result<u32> {
        let conn = &self.connection;
        let root = conn.setup().roots[0].root;
        let mut window = conn.get_input_focus()?.reply()?.focus;
        let Some(active) = self.window_property(root, b"_NET_ACTIVE_WINDOW")? else {
            // Before the first client maps (or after the last closes),
            // Openbox focuses its own EWMH supporting window. Check both
            // sides of the EWMH handshake and reject absent focus.
            let check = b"_NET_SUPPORTING_WM_CHECK";
            if self.window_property(root, b"_NET_CLIENT_LIST")?.is_none()
                && self.window_property(root, check)? == Some(window)
                && self.window_property(window, check)? == Some(window)
                && conn.query_tree(window)?.reply()?.root == root
            {
                return Ok(window);
            }
            return Err("no active window".into());
        };
        for _ in 0..64 {
            if window <= 1 || window == root {
                break;
            }
            let tree = conn.query_tree(window)?.reply()?;
            if tree.root != root {
                break;
            }
            if window == active {
                return Ok(active);
            }
            window = tree.parent;
        }
        Err("unverified input focus".into())
    }

    fn held(&self) -> Result<Vec<(u8, u8)>> {
        let conn = &self.connection;
        let mut held = Vec::new();
        let keys = conn.query_keymap()?.reply()?.keys;
        for key in conn.setup().min_keycode..=conn.setup().max_keycode {
            if keys[usize::from(key / 8)] & (1 << (key % 8)) != 0 {
                held.push((KEY_RELEASE_EVENT, key));
            }
        }
        let buttons = conn
            .query_pointer(conn.setup().roots[0].root)?
            .reply()?
            .mask;
        for button in 1..=5 {
            if u16::from(buttons) & (u16::from(KeyButMask::BUTTON1) << (button - 1)) != 0 {
                held.push((BUTTON_RELEASE_EVENT, button));
            }
        }
        Ok(held)
    }

    fn drain(&self) -> Result<()> {
        // Even if the initial focus is missing, release all held input.
        let before = self.foreground();
        for (event, detail) in self.held()? {
            self.connection
                .xtest_fake_input(event, detail, 0, 0, 0, 0, 0)?
                .check()?;
        }
        if !self.held()?.is_empty() || before? != self.foreground()? {
            return Err("input cleanup unconfirmed".into());
        }
        Ok(())
    }
}

impl Session {
    pub fn paused(&self) -> State {
        State::Paused {
            revision: self.revision,
            screen: Some(self.state()),
        }
    }

    pub fn control(&mut self, request: &Request) -> State {
        match request.operation {
            Operation::Stop { next_revision, .. } => {
                self.control = Control::Paused;
                self.revision = next_revision;
                if let Some(browser) = &mut self.browser
                    && !browser.drained()
                {
                    return self.unavailable();
                }
                let Desktop::Active(display) = &mut self.desktop else {
                    return self.unavailable();
                };
                if display.drain().is_err() || !self.display_alive() {
                    return self.unavailable();
                }
                self.control = Control::Stopped;
                State::Stopped {
                    revision: self.revision,
                    input_idle: true,
                    observation_idle: true,
                    cleanup_complete: true,
                    target_verified: true,
                }
            }
            Operation::Resume { next_revision, .. } if self.control == Control::Stopped => {
                let Desktop::Active(display) = &mut self.desktop else {
                    return self.unavailable();
                };
                self.control = Control::Paused;
                if display.drain().is_err() || !self.display_alive() {
                    return self.unavailable();
                }
                if let Some(browser) = &mut self.browser {
                    browser.handback(&self.cancelled);
                }
                self.revision = next_revision;
                self.control = Control::Running;
                self.last_used = Instant::now();
                State::Available {
                    revision: self.revision,
                    observation: self.observation(),
                }
            }
            Operation::Input {
                revision,
                ref input,
            } if self.control == Control::Stopped => {
                let Desktop::Active(display) = &self.desktop else {
                    return self.unavailable();
                };
                match display.input(input, &self.cancelled) {
                    Ok(()) => State::Delivered { revision },
                    Err(_) => self.unavailable(),
                }
            }
            Operation::ControlFrame { revision } if self.control == Control::Stopped => {
                let Desktop::Active(display) = &self.desktop else {
                    return self.unavailable();
                };
                match display.frame() {
                    Ok(jpeg) => State::ControlFrame { revision, jpeg },
                    Err(_) => self.unavailable(),
                }
            }
            _ => self.unavailable(),
        }
    }
}
