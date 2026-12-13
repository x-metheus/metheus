//! Structured browser tools. The shared protocol validates the action, Bot,
//! revision and corresponding result before any output can reach the model.

use super::{BotComputer, BotComputerStatus, Operation};
pub use metheus_bot_screen_protocol::browser::*;
use uuid::Uuid;

pub const PAGES: &str = "bot_computer_browser_pages";
pub const OPEN: &str = "bot_computer_browser_open";
pub const READ: &str = "bot_computer_browser_read";
pub const CLICK: &str = "bot_computer_browser_click";
pub const DOWNLOAD: &str = "bot_computer_browser_download";
pub const FILL: &str = "bot_computer_browser_fill";
pub const UPLOAD: &str = "bot_computer_browser_upload";

impl BotComputer {
    pub async fn probe_tools(&self, bot: Uuid) -> Result<(Uuid, bool, bool), BotComputerStatus> {
        self.request(bot, Operation::Probe {})
            .await
            .map(|(revision, obs)| (revision, obs.screenshots, obs.browser_actions))
    }

    pub async fn browser(&self, bot: Uuid, revision: Uuid, action: &Action) -> Option<Output> {
        self.tools(bot, revision).browser(action).await
    }
}

impl super::ToolSession<'_> {
    pub async fn browser(&self, action: &Action) -> Option<Output> {
        let request = Operation::Browser {
            revision: self.revision,
            action: action.clone(),
        };
        self.request(request).await.ok()?.1.web
    }
}
