//! Takeover and Handback must remain unavailable until the executor can
//! attest to quiescence, release leases and verify the focused target.
use metheus_bot_screen_protocol::{Request, State};
use uuid::Uuid;

use super::session::Session;

impl Session {
    pub fn control(&mut self, _request: &Request) -> State {
        self.unavailable()
    }

    pub fn cancel(&mut self, _target: Uuid) {
        // Synchronous observations have already completed at dispatch.
    }
}
