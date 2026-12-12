//! Private, local Bot Computer executor. A deployment declaration enables probing only.
//! With `METHEUS_BOT_COMPUTER=official`, `METHEUS_BOT_COMPUTER_SOCKET` names an
//! absolute Unix socket in a daemon-owned directory inaccessible to desktop processes.
//! Each connection exchanges one newline-delimited JSON request and reply. Both carry
//! `version: 1` and the daemon-selected `bot` UUID. `op: "probe"` must never start or
//! observe a desktop. Reply with `status: "paused"`, `"temporarily_unavailable"` or
//! `"available"`. Available replies must include a `revision` UUID unique to the
//! executor lifetime, screen owner and control session. Rotate it on any change.
//!
//! `op: "windows"` includes the discovered `revision`. Only return `windows` (an array
//! of titles) while the requested Bot owns the screen and the revision still matches.
//! The daemon never passes device credentials, paths or display selectors to this API.

//! For `stop` and `resume`, compare `revision` at dispatch, fence old requests
//! including queued input, and install `next_revision`. Probe a paused screen with
//! `status:paused` and its revision. A `stopped` reply must attest that input and
//! observation are idle, cleanup (including child automation and held keys) is
//! complete, and screen ownership and focus are verified. `input` carries text
//! and requires the stopped revision. Return `delivered` with the same revision.
//! On resume drain human input before replying `available` with the new revision.

mod application;
pub use application::{ApplicationAction, ApplicationResult, InputEffect};
mod control;
pub use control::{Action, ControlError, Controls};

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Default)]
pub enum BotComputer {
    #[default]
    Unsupported,
    Official {
        socket: Option<PathBuf>,
        controls: Controls,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum BotComputerStatus {
    Unsupported,
    TemporarilyUnavailable,
    Paused,
    Available,
}

#[derive(Deserialize)]
struct Reply {
    version: u32,
    bot: Uuid,
    #[serde(flatten)]
    state: State,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum State {
    TemporarilyUnavailable,
    Paused {
        revision: Option<Uuid>,
    },
    Stopped {
        revision: Uuid,
        input_idle: bool,
        observation_idle: bool,
        cleanup_complete: bool,
        target_verified: bool,
    },
    Delivered {
        revision: Uuid,
    },
    Available {
        revision: Uuid,
        windows: Option<Vec<String>>,
        #[serde(default)]
        application: bool,
        controls: Option<Vec<serde_json::Value>>,
        screenshot: Option<String>,
        effect: Option<InputEffect>,
    },
}

const VERSION: u32 = 1;

impl BotComputer {
    pub fn from_env() -> Self {
        if std::env::var("METHEUS_BOT_COMPUTER").as_deref() != Ok("official") {
            return Self::Unsupported;
        }
        Self::Official {
            controls: Controls::default(),
            socket: std::env::var_os("METHEUS_BOT_COMPUTER_SOCKET")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
        }
    }

    /// Check readiness without allocating or observing a desktop. The revision identifies
    /// the current executor, screen ownership and control session for this Bot.
    pub async fn probe(&self, bot: Uuid) -> Result<Uuid, BotComputerStatus> {
        let request = serde_json::json!({"version": VERSION, "op":"probe", "bot":bot});
        self.request(bot, request)
            .await
            .map(|(revision, ..)| revision)
    }

    /// The executor must atomically check the supplied revision before observing the
    /// screen. A response for another Bot or session must never reach the model.
    pub async fn windows(
        &self,
        bot: Uuid,
        revision: Uuid,
    ) -> Result<Vec<String>, BotComputerStatus> {
        let request =
            serde_json::json!({"version":VERSION, "op":"windows", "bot":bot, "revision":revision});
        let (current, windows, _) = self.request(bot, request).await?;
        windows
            .filter(|_| current == revision)
            .ok_or(BotComputerStatus::TemporarilyUnavailable)
    }

    async fn request(
        &self,
        bot: Uuid,
        request: serde_json::Value,
    ) -> Result<(Uuid, Option<Vec<String>>, bool), BotComputerStatus> {
        if matches!(self, Self::Unsupported) {
            return Err(BotComputerStatus::Unsupported);
        }
        let control = self
            .automation_revision(bot)
            .ok_or(BotComputerStatus::Paused)?;
        let reply = self
            .while_running(bot, control, self.exchange(bot, request))
            .await
            .ok_or(BotComputerStatus::Paused)?;
        match reply {
            Some(State::Paused { .. }) => Err(BotComputerStatus::Paused),
            Some(State::Available {
                revision,
                windows,
                application,
                ..
            }) => Ok((revision, windows, application)),
            _ => Err(BotComputerStatus::TemporarilyUnavailable),
        }
    }

    async fn exchange(&self, bot: Uuid, request: serde_json::Value) -> Option<State> {
        let Self::Official { socket, .. } = self else {
            return None;
        };
        let reply = exchange(socket.as_deref()?, request).await?;
        (reply.version == VERSION && reply.bot == bot).then_some(reply.state)
    }
}

#[cfg(unix)]
async fn exchange(socket: &std::path::Path, request: serde_json::Value) -> Option<Reply> {
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    // Bound the entire exchange, including connect and partial or unterminated responses.
    let (seconds, limit) = match request["op"].as_str() {
        Some("screenshot") => (6, 5 * 1024 * 1024),
        Some("controls" | "type_text" | "click") => (6, 1024 * 1024),
        _ => (1, 64 * 1024),
    };
    tokio::time::timeout(Duration::from_secs(seconds), async {
        let mut stream = UnixStream::connect(socket).await.ok()?;
        stream
            .write_all(format!("{request}\n").as_bytes())
            .await
            .ok()?;
        let mut bytes = Vec::new();
        BufReader::new(stream.take(limit))
            .read_until(b'\n', &mut bytes)
            .await
            .ok()?;
        serde_json::from_slice(bytes.strip_suffix(b"\n")?).ok()
    })
    .await
    .ok()?
}

#[cfg(not(unix))]
async fn exchange(_: &std::path::Path, _: serde_json::Value) -> Option<Reply> {
    None
}
