//! Browser actions must stay disabled in probes until a per-Bot CDP client
//! is available. Launch clients through `Display::clients` on this session.
use metheus_bot_screen_protocol::{State, browser::Action};
use uuid::Uuid;

use super::session::Session;

impl Session {
    pub fn browser(&mut self, _bot: Uuid, _action: &Action) -> State {
        self.unavailable()
    }
}
