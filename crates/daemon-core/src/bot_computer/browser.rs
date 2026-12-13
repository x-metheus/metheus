//! Structured browser protocol. Page and element handles belong to one screen revision.

use super::{BotComputer, BotComputerStatus, ScreenState, VERSION};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

pub const PAGES: &str = "bot_computer_browser_pages";
pub const OPEN: &str = "bot_computer_browser_open";
pub const READ: &str = "bot_computer_browser_read";
pub const CLICK: &str = "bot_computer_browser_click";
pub const DOWNLOAD: &str = "bot_computer_browser_download";
pub const FILL: &str = "bot_computer_browser_fill";
pub const UPLOAD: &str = "bot_computer_browser_upload";

#[derive(Serialize)]
pub struct Document {
    pub page: Uuid,
    pub url: String,
    pub account: String,
    pub identity_path: String,
}

/// Only a signed-in read may yield controls for a subsequent action.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Inspection {
    Anonymous { page: Uuid, url: String },
    SignedIn(Document),
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Action {
    WebPages,
    WebOpen {
        url: String,
    },
    WebRead(Inspection),
    WebClick {
        #[serde(flatten)]
        document: Document,
        element: Uuid,
    },
    WebDownload {
        #[serde(flatten)]
        document: Document,
        element: Uuid,
    },
    WebFill {
        #[serde(flatten)]
        document: Document,
        element: Uuid,
        text: String,
    },
    WebUpload {
        #[serde(flatten)]
        document: Document,
        element: Uuid,
        path: String,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    page: Uuid,
    url: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Element {
    element: Uuid,
    kind: String,
    label: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Verified,
    Stale,
    Human,
    IdentityChanged,
    Uncertain,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Output {
    Open(Page),
    Pages {
        pages: Vec<Page>,
    },
    Read {
        text: String,
        elements: Vec<Element>,
    },
    Download {
        path: String,
    },
    Result {
        effect: Effect,
    },
}

impl BotComputer {
    /// Capabilities from one probe, including peers that only support windows.
    pub async fn probe_tools(&self, bot: Uuid) -> Result<(Uuid, bool, bool), BotComputerStatus> {
        let request = json!({"version": VERSION, "op":"probe", "bot":bot});
        self.request(bot, request)
            .await
            .map(|(revision, obs)| (revision, obs.screenshots, obs.browser_actions))
    }

    pub async fn browser(&self, bot: Uuid, revision: Uuid, action: &Action) -> Option<Output> {
        self.tools(bot, revision).browser(action).await
    }
}

impl super::ToolSession<'_> {
    pub async fn browser(&self, action: &Action) -> Option<Output> {
        let (bot, revision) = (self.bot, self.revision);
        let mut request = serde_json::to_value(action).ok()?;
        request["version"] = json!(VERSION);
        request["bot"] = json!(bot);
        request["revision"] = json!(revision);
        let (actual, observation) = self.request(request).await.ok()?;
        if actual != revision
            || !observation.browser_actions
            || (!matches!(action, Action::WebPages)
                && observation.screen != Some(ScreenState::Active))
        {
            return None;
        }
        let output = observation.web?;
        match (action, &output) {
            (Action::WebPages, Output::Pages { pages }) if pages.len() <= 64 => Some(output),
            (Action::WebOpen { .. }, Output::Open(_)) => Some(output),
            (Action::WebRead(inspection), Output::Read { text, elements })
                if text.len() <= 32000
                    && elements.len() <= 64
                    && (elements.is_empty() || matches!(inspection, Inspection::SignedIn(_))) =>
            {
                Some(output)
            }
            (Action::WebDownload { .. }, Output::Download { path })
                if owned_download(bot, path) =>
            {
                Some(output)
            }
            (
                Action::WebFill { .. } | Action::WebUpload { .. },
                Output::Result {
                    effect: Effect::Verified,
                },
            ) => Some(output),
            (
                _,
                Output::Result {
                    effect:
                        Effect::Stale | Effect::Human | Effect::IdentityChanged | Effect::Uncertain,
                },
            ) => Some(output),
            _ => None,
        }
    }
}

pub fn owned_download(bot: Uuid, path: &str) -> bool {
    path.strip_prefix(&format!("Downloads/{bot}/"))
        .is_some_and(|name| !name.contains('/') && crate::workspace_path::validate(name).is_ok())
}
