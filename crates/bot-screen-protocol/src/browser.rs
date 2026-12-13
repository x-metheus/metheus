//! Page and element handles belong to one Bot and screen revision.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub page: Uuid,
    pub url: String,
    pub account: String,
    pub identity_path: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Inspection {
    Anonymous { page: Uuid, url: String },
    SignedIn(Document),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    WebPages {},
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
    pub page: Uuid,
    pub url: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Element {
    pub element: Uuid,
    pub kind: String,
    pub label: String,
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

/// Validate browser destinations before approval and again at the wire boundary.
pub fn valid_url(value: &str) -> bool {
    value.len() <= 8192
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
        && url::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        })
}

fn valid_path(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'))
}

pub fn owned_download(bot: Uuid, path: &str) -> bool {
    valid_path(path)
        && path
            .strip_prefix(&format!("Downloads/{bot}/"))
            .is_some_and(|name| !name.contains('/'))
}

impl Document {
    pub fn valid(&self) -> bool {
        !self.page.is_nil()
            && valid_url(&self.url)
            && !self.account.trim().is_empty()
            && self.account.len() <= 256
            && !self.account.contains('\0')
            && self.identity_path.starts_with('/')
            && !self.identity_path.starts_with("//")
            && !self.identity_path.contains('\\')
            && self.identity_path.len() <= 512
            && !self.identity_path.chars().any(char::is_control)
    }
}

impl Action {
    pub(crate) fn valid(&self, bot: Uuid) -> bool {
        match self {
            Self::WebPages {} => true,
            Self::WebOpen { url } => valid_url(url),
            Self::WebRead(Inspection::Anonymous { page, url }) => !page.is_nil() && valid_url(url),
            Self::WebRead(Inspection::SignedIn(document)) => document.valid(),
            Self::WebClick { document, element } | Self::WebDownload { document, element } => {
                document.valid() && !element.is_nil()
            }
            Self::WebFill {
                document,
                element,
                text,
            } => {
                document.valid() && !element.is_nil() && text.len() <= 4096 && !text.contains('\0')
            }
            Self::WebUpload {
                document,
                element,
                path,
            } => {
                document.valid()
                    && !element.is_nil()
                    && valid_path(path)
                    && (path
                        .strip_prefix("projects/")
                        .is_some_and(|p| p.contains('/'))
                        || owned_download(bot, path))
            }
        }
    }
}

impl Page {
    pub fn valid(&self) -> bool {
        !self.page.is_nil() && self.url.len() <= 2048 && valid_url(&self.url)
    }
}

impl Output {
    pub(crate) fn matches(&self, bot: Uuid, action: &Action) -> bool {
        match (action, self) {
            (Action::WebPages {}, Self::Pages { pages }) => {
                pages.len() <= 64 && pages.iter().all(Page::valid)
            }
            (Action::WebOpen { .. }, Self::Open(page)) => page.valid(),
            (Action::WebRead(inspection), Self::Read { text, elements }) => {
                text.len() <= 32000
                    && elements.len() <= 64
                    && (elements.is_empty() || matches!(inspection, Inspection::SignedIn(_)))
                    && elements
                        .iter()
                        .all(|e| !e.element.is_nil() && e.kind.len() <= 64 && e.label.len() <= 4096)
            }
            (Action::WebDownload { .. }, Self::Download { path }) => owned_download(bot, path),
            (
                Action::WebFill { .. } | Action::WebUpload { .. },
                Self::Result {
                    effect: Effect::Verified,
                },
            ) => true,
            (
                _,
                Self::Result {
                    effect:
                        Effect::Stale | Effect::Human | Effect::IdentityChanged | Effect::Uncertain,
                },
            ) => true,
            _ => false,
        }
    }
}
