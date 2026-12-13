//! Bot Screen v1. Each message is one bounded LF-terminated JSON record.
//! Read at most `MAX_REQUEST_BYTES` or `MAX_REPLY_BYTES` including LF, then decode.
//! Requests can complete out of order. Check the revision again at dispatch and
//! before delivery. A probe never allocates or observes a desktop.

pub mod browser;
mod input;
pub use input::{Input, InputEvent, valid_text};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::io::{self, ErrorKind::InvalidData};
use uuid::Uuid;

pub const VERSION: u8 = 1;
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_REPLY_BYTES: usize = 5 * 1024 * 1024;
const MAX_JPEG_BYTES: usize = 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    version: u8,
    pub id: Uuid,
    pub bot: Uuid,
    pub operation: Operation,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseKind {
    Viewer,
    Help,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Probe {},
    Browser {
        revision: Uuid,
        action: browser::Action,
    },
    Open {
        revision: Uuid,
    },
    Close {
        revision: Uuid,
    },
    Windows {
        revision: Uuid,
    },
    Thumbnail {
        revision: Uuid,
    },
    Screenshot {
        revision: Uuid,
    },
    Retain {
        revision: Uuid,
        lease: Uuid,
        kind: LeaseKind,
    },
    Frame {
        revision: Uuid,
        lease: Uuid,
    },
    /// One-way. Also sent if the retain acknowledgement has not arrived.
    Release {
        revision: Uuid,
        lease: Uuid,
    },
    Stop {
        revision: Uuid,
        next_revision: Uuid,
    },
    Resume {
        revision: Uuid,
        next_revision: Uuid,
    },
    ControlFrame {
        revision: Uuid,
    },
    Input {
        revision: Uuid,
        input: Input,
    },
    /// One-way. Cancel only this Bot's request with the given request ID.
    Cancel {
        target: Uuid,
    },
}

impl Operation {
    /// Maximum wire bytes including LF. Only screenshots use the full frame budget.
    pub fn reply_limit(&self) -> usize {
        match self {
            Self::Screenshot { .. } => MAX_REPLY_BYTES,
            Self::Frame { .. } | Self::ControlFrame { .. } => 1_400_000,
            Self::Browser { .. } => 1024 * 1024,
            _ => 64 * 1024,
        }
    }

    /// Revision required at dispatch. Probes and request cancellation are unversioned.
    pub fn revision(&self) -> Option<Uuid> {
        match *self {
            Self::Probe {} | Self::Cancel { .. } => None,
            Self::Browser { revision, .. }
            | Self::Open { revision }
            | Self::Close { revision }
            | Self::Windows { revision }
            | Self::Thumbnail { revision }
            | Self::Screenshot { revision }
            | Self::ControlFrame { revision }
            | Self::Retain { revision, .. }
            | Self::Frame { revision, .. }
            | Self::Release { revision, .. }
            | Self::Stop { revision, .. }
            | Self::Resume { revision, .. }
            | Self::Input { revision, .. } => Some(revision),
        }
    }
}

/// Lifecycle of one Bot Screen reported by the graphical executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ScreenState {
    Idle,
    Active,
    Lost,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Observation {
    pub screen: Option<ScreenState>,
    pub screenshots: bool,
    pub browser_actions: bool,
    /// Private Xvnc endpoint. Only a retained viewer may receive it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rfb_socket: Option<std::path::PathBuf>,
    pub jpeg: Option<String>,
    pub screenshot: Option<String>,
    pub windows: Option<Vec<String>>,
    pub web: Option<browser::Output>,
}

fn image(data: &str, limit: usize) -> bool {
    !data.is_empty()
        && data.len() <= limit.div_ceil(3) * 4
        && STANDARD
            .decode(data)
            .is_ok_and(|bytes| bytes.len() <= limit)
}

impl Observation {
    fn matches(&self, bot: Uuid, operation: &Operation) -> bool {
        let active = self.screen == Some(ScreenState::Active);
        let payloads = [
            self.rfb_socket.is_some(),
            self.web.is_some(),
            self.jpeg.is_some(),
            self.screenshot.is_some(),
            self.windows.is_some(),
        ]
        .into_iter()
        .filter(|v| *v)
        .count();
        match operation {
            Operation::Browser { action, .. } => {
                payloads == 1
                    && self.browser_actions
                    && (active || matches!(action, browser::Action::WebPages {}))
                    && self
                        .web
                        .as_ref()
                        .is_some_and(|web| web.matches(bot, action))
            }
            Operation::Probe {} | Operation::Resume { .. } => payloads == 0,
            Operation::Retain {
                kind: LeaseKind::Viewer,
                ..
            } => {
                active
                    && payloads == 1
                    && self.rfb_socket.as_ref().is_some_and(|path| {
                        path.is_absolute()
                            && path.file_name().is_some_and(|name| name == "rfb.sock")
                    })
            }
            Operation::Open { .. }
            | Operation::Retain {
                kind: LeaseKind::Help,
                ..
            } => active && payloads == 0,
            Operation::Close { .. } => self.screen == Some(ScreenState::Idle) && payloads == 0,
            Operation::Windows { .. } => {
                payloads == 1
                    && self.windows.as_ref().is_some_and(|titles| {
                        titles.len() <= 128
                            && titles
                                .iter()
                                .all(|title| title.len() <= 4096 && !title.contains('\0'))
                    })
            }
            Operation::Thumbnail { .. } | Operation::Frame { .. } => {
                let limit = if matches!(operation, Operation::Thumbnail { .. }) {
                    45 * 1024
                } else {
                    MAX_JPEG_BYTES
                };
                active && payloads == 1 && self.jpeg.as_ref().is_some_and(|s| image(s, limit))
            }
            Operation::Screenshot { .. } => {
                active
                    && payloads == 1
                    && self
                        .screenshot
                        .as_ref()
                        .is_some_and(|s| image(s, MAX_REPLY_BYTES * 3 / 4))
            }
            _ => false,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    version: u8,
    pub id: Uuid,
    pub bot: Uuid,
    pub state: State,
}

/// Keep the v1 wire fields private. An incomplete attestation must fail the
/// matching Stop without disconnecting other Bots on the shared transport.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopEvidence {
    revision: Uuid,
    input_idle: bool,
    observation_idle: bool,
    cleanup_complete: bool,
    target_verified: bool,
}

impl StopEvidence {
    /// Construct only after input, observation, cleanup and focus checks pass.
    pub fn verified(revision: Uuid) -> Self {
        Self {
            revision,
            input_idle: true,
            observation_idle: true,
            cleanup_complete: true,
            target_verified: true,
        }
    }

    pub fn confirms(&self, expected: Uuid) -> bool {
        self.revision == expected
            && !expected.is_nil()
            && self.input_idle
            && self.observation_idle
            && self.cleanup_complete
            && self.target_verified
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum State {
    Available {
        revision: Uuid,
        observation: Observation,
    },
    Pinned {
        revision: Uuid,
    },
    TransitionInProgress {
        revision: Uuid,
    },
    QueueFull {
        revision: Uuid,
    },
    TemporarilyUnavailable {
        screen: Option<ScreenState>,
    },
    /// A transient interruption of this operation. Only approved, verified
    /// reads can be retried and only after checking the original revision.
    Interrupted {
        revision: Uuid,
    },
    Paused {
        revision: Uuid,
        screen: Option<ScreenState>,
    },
    Stopped(StopEvidence),
    Delivered {
        revision: Uuid,
    },
    ControlFrame {
        revision: Uuid,
        jpeg: String,
    },
    /// A second reply to Retain means the original screen was lost.
    Released {
        revision: Uuid,
        lease: Uuid,
    },
}

impl Reply {
    /// Decode framing and routing fields. Always call `matches` before using the state.
    pub fn decode(line: &[u8]) -> io::Result<Self> {
        let reply: Self = decode(line, MAX_REPLY_BYTES)?;
        if reply.version != VERSION || reply.id.is_nil() || reply.bot.is_nil() {
            return Err(InvalidData.into());
        }
        Ok(reply)
    }

    pub fn matches(&self, request: &Request) -> bool {
        if self.id != request.id || self.bot != request.bot {
            return false;
        }
        let op = &request.operation;
        let current =
            |revision: &Uuid| !revision.is_nil() && op.revision().is_none_or(|r| r == *revision);
        match (op, &self.state) {
            (Operation::Cancel { .. } | Operation::Release { .. }, _) => false,
            (_, State::TemporarilyUnavailable { .. }) => true,
            (Operation::Close { .. }, State::Pinned { revision }) => current(revision),
            (
                Operation::Stop { .. } | Operation::Resume { .. },
                State::TransitionInProgress { revision },
            ) => current(revision),
            (Operation::Stop { .. } | Operation::Resume { .. }, State::QueueFull { .. }) => false,
            (_, State::QueueFull { revision } | State::Interrupted { revision }) => {
                op.revision() == Some(*revision)
            }
            (_, State::Paused { revision, .. }) => current(revision),
            (Operation::Stop { next_revision, .. }, State::Stopped(stop)) => {
                stop.confirms(*next_revision)
            }
            (Operation::Input { .. }, State::Delivered { revision }) => current(revision),
            (Operation::ControlFrame { .. }, State::ControlFrame { revision, jpeg }) => {
                current(revision) && image(jpeg, MAX_JPEG_BYTES)
            }
            (
                Operation::Retain { lease, .. },
                State::Released {
                    revision,
                    lease: ack,
                },
            ) => current(revision) && lease == ack,
            (
                _,
                State::Available {
                    revision,
                    observation,
                },
            ) => {
                let expected = match op {
                    Operation::Resume { next_revision, .. } => revision == next_revision,
                    _ => current(revision),
                };
                expected && observation.matches(self.bot, op)
            }
            _ => false,
        }
    }
}

impl Request {
    pub fn new(bot: Uuid, operation: Operation) -> Self {
        Self {
            version: VERSION,
            id: Uuid::new_v4(),
            bot,
            operation,
        }
    }

    fn valid(&self) -> bool {
        self.version == VERSION
            && !self.bot.is_nil()
            && !self.id.is_nil()
            && !self.operation.revision().is_some_and(|r| r.is_nil())
            && match &self.operation {
                Operation::Stop {
                    revision,
                    next_revision,
                }
                | Operation::Resume {
                    revision,
                    next_revision,
                } => !next_revision.is_nil() && revision != next_revision,
                Operation::Browser { action, .. } => action.valid(self.bot),
                Operation::Input { input, .. } => input.valid(),
                Operation::Retain { lease, .. }
                | Operation::Release { lease, .. }
                | Operation::Frame { lease, .. } => !lease.is_nil(),
                Operation::Cancel { target } => !target.is_nil() && *target != self.id,
                _ => true,
            }
    }

    /// Encode only responses consistent with this Bot, operation and revision.
    pub fn reply(&self, state: State) -> io::Result<Vec<u8>> {
        let reply = Reply {
            version: VERSION,
            bot: self.bot,
            id: self.id,
            state,
        };
        if !self.valid() || !reply.matches(self) {
            return Err(InvalidData.into());
        }
        encode(&reply, self.operation.reply_limit())
    }

    pub fn encode(&self) -> io::Result<Vec<u8>> {
        if !self.valid() {
            return Err(InvalidData.into());
        }
        encode(self, MAX_REQUEST_BYTES)
    }

    pub fn decode(line: &[u8]) -> io::Result<Self> {
        let request: Self = decode(line, MAX_REQUEST_BYTES)?;
        if !request.valid() {
            return Err(InvalidData.into());
        }
        Ok(request)
    }
}

fn encode(message: &impl Serialize, limit: usize) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    if line.len() > limit {
        return Err(InvalidData.into());
    }
    Ok(line)
}

fn decode<T: serde::de::DeserializeOwned>(line: &[u8], limit: usize) -> io::Result<T> {
    if line.len() > limit || !line.ends_with(b"\n") || line[..line.len() - 1].contains(&b'\n') {
        return Err(InvalidData.into());
    }
    serde_json::from_slice(line).map_err(|_| InvalidData.into())
}
