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

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Default)]
pub enum BotComputer {
    #[default]
    Unsupported,
    Official {
        socket: Option<PathBuf>,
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
    Paused,
    Available {
        revision: Uuid,
        windows: Option<Vec<String>>,
    },
}

const VERSION: u32 = 1;

impl BotComputer {
    pub fn from_env() -> Self {
        if std::env::var("METHEUS_BOT_COMPUTER").as_deref() != Ok("official") {
            return Self::Unsupported;
        }
        Self::Official {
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
            .map(|(revision, _)| revision)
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
        let (current, windows) = self.request(bot, request).await?;
        windows
            .filter(|_| current == revision)
            .ok_or(BotComputerStatus::TemporarilyUnavailable)
    }

    async fn request(
        &self,
        bot: Uuid,
        request: serde_json::Value,
    ) -> Result<(Uuid, Option<Vec<String>>), BotComputerStatus> {
        let Self::Official { socket } = self else {
            return Err(BotComputerStatus::Unsupported);
        };
        let unavailable = BotComputerStatus::TemporarilyUnavailable;
        let socket = socket.as_deref().ok_or(unavailable)?;
        let reply = exchange(socket, request).await.ok_or(unavailable)?;
        if reply.version != VERSION || reply.bot != bot {
            return Err(unavailable);
        }
        match reply.state {
            State::TemporarilyUnavailable => Err(unavailable),
            State::Paused => Err(BotComputerStatus::Paused),
            State::Available { revision, windows } => Ok((revision, windows)),
        }
    }
}

#[cfg(unix)]
async fn exchange(socket: &std::path::Path, request: serde_json::Value) -> Option<Reply> {
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    // Bound the entire exchange, including connect and partial or unterminated responses.
    tokio::time::timeout(Duration::from_secs(1), async {
        let mut stream = UnixStream::connect(socket).await.ok()?;
        stream
            .write_all(format!("{request}\n").as_bytes())
            .await
            .ok()?;
        let mut bytes = Vec::new();
        BufReader::new(stream.take(64 * 1024))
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
