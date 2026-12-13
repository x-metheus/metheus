//! Private, local Bot Computer executor. A deployment declaration enables probing only.
//! With `METHEUS_BOT_COMPUTER=official`, `METHEUS_BOT_COMPUTER_SOCKET` names an
//! absolute Unix socket in a daemon-owned directory inaccessible to desktop processes.
//! Except for socket-bound viewers and help requests, each connection exchanges one
//! newline-delimited JSON request and reply. Both carry
//! `version: 1` and the daemon-selected `bot` UUID. `op: "probe"` must never start or
//! observe a desktop. Reply with `status: "paused"`, `"temporarily_unavailable"` or
//! `"available"`. Available replies must include a `revision` UUID unique to the
//! executor lifetime, screen owner and control session. Rotate it on any change.
//!
//! A graphical probe also reports `screen`: idle, active, queued or lost. `open` and
//! `thumbnail` require the probed revision. Only `open` may allocate a screen for
//! a viewer. An active `thumbnail` reply carries `jpeg` (base64, 320x200, <=45 KiB).
//!
//! `op: "windows"` includes the discovered `revision`. Only return `windows` (an array
//! of titles) while the requested Bot owns the screen and the revision still matches.
//! User work names paths on the Bot Computer only. Never pass daemon credentials,
//! daemon file handles or display selectors to this API.

//! For `stop` and `resume`, compare `revision` at dispatch, fence old requests
//! including queued input, and install `next_revision`. Probe a paused screen with
//! `status:paused` and its revision. A `stopped` reply must attest that input and
//! observation are idle, cleanup (including child automation and held keys) is
//! complete, and screen ownership and focus are verified. `input` carries text or
//! a bounded keyboard/pointer event. Return `delivered` with the same revision.
//! `control_frame` returns a full JPEG only for the stopped revision. Ordinary
//! `frame` and `thumbnail` stay unavailable throughout the pause.
//! On resume drain human input before replying `available` with the new revision.

mod application;
pub mod browser;
pub use application::{ApplicationAction, ApplicationResult, InputEffect};
mod control;
mod viewer;
pub mod work;
pub use control::{Action, ControlError, ControlFeed, Controls, ScreenControl};

use crate::{
    approvals::{Authorization, Check},
    read_retry::{ReadRetry, transient_io},
    store::Store,
};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};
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

/// Lifecycle of one Bot Screen reported by the graphical executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ScreenState {
    Idle,
    Active,
    Lost,
    Queued,
}

/// A single paired open waiting for capacity on a particular Bot Screen.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct QueuedOpen {
    pub request: Uuid,
    pub revision: Uuid,
}

#[derive(Deserialize)]
struct Observation {
    device: Option<Uuid>,
    request: Option<Uuid>,
    #[serde(default)]
    cancelled: bool,
    jpeg: Option<String>,
    screen: Option<ScreenState>,
    windows: Option<Vec<String>>,
    result: Option<work::Output>,
    #[serde(default)]
    application: bool,
    #[serde(default)]
    browser_actions: bool,
    web: Option<browser::Output>,
    controls: Option<Vec<serde_json::Value>>,
    screenshot: Option<String>,
    effect: Option<InputEffect>,
}

impl Observation {
    fn ticket(
        &self,
        revision: Uuid,
        device: Option<Uuid>,
        sent: Option<Uuid>,
    ) -> Option<QueuedOpen> {
        let device = device?;
        let request = self.request?;
        // Earlier executors echo only the nonce from this exact open. A
        // recovered ticket must also identify the authenticated paired device.
        let owned = match self.device {
            Some(owner) => owner == device,
            None => sent == Some(request),
        };
        (owned && self.screen == Some(ScreenState::Queued))
            .then_some(QueuedOpen { request, revision })
    }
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
    TemporarilyUnavailable {
        screen: Option<ScreenState>,
    },
    Paused {
        revision: Option<Uuid>,
        screen: Option<ScreenState>,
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
    ControlFrame {
        revision: Uuid,
        jpeg: String,
    },
    Available {
        revision: Uuid,
        #[serde(flatten)]
        observation: Observation,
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
        self.screen_state(bot).await.map(|(revision, _)| revision)
    }

    /// Earlier executors may be available without reporting a graphical session.
    pub async fn screen_state(
        &self,
        bot: Uuid,
    ) -> Result<(Uuid, Option<ScreenState>), BotComputerStatus> {
        let request = serde_json::json!({"version": VERSION, "op":"probe", "bot":bot});
        self.request(bot, request)
            .await
            .map(|(revision, observation)| (revision, observation.screen))
    }

    /// Recover an accepted open without registering another owner or starting a screen.
    pub async fn screen_for_device(
        &self,
        bot: Uuid,
        device: Option<Uuid>,
    ) -> Result<(Option<ScreenState>, Option<QueuedOpen>), BotComputerStatus> {
        let mut probe = serde_json::json!({"version": VERSION, "op":"probe", "bot":bot});
        if let Some(device) = device {
            probe["device"] = serde_json::json!(device);
        }
        let (revision, report) = self.request(bot, probe).await?;
        Ok((report.screen, report.ticket(revision, device, None)))
    }

    /// Explicitly start or reuse this Bot's desktop, including recovery after loss.
    pub async fn open_screen(&self, bot: Uuid) -> Result<ScreenState, BotComputerStatus> {
        self.open_for(bot, None).await.map(|(screen, _)| screen)
    }

    pub async fn open_for_device(
        &self,
        bot: Uuid,
        device: Uuid,
    ) -> Result<(ScreenState, Option<QueuedOpen>), BotComputerStatus> {
        self.open_for(bot, Some(device)).await
    }

    async fn open_for(
        &self,
        bot: Uuid,
        device: Option<Uuid>,
    ) -> Result<(ScreenState, Option<QueuedOpen>), BotComputerStatus> {
        let owner = device.map(|device| (device, Uuid::new_v4()));
        let (revision, report) = self.screen_request(bot, "open", owner).await?;
        let screen = report
            .screen
            .filter(|state| matches!(state, ScreenState::Active | ScreenState::Queued))
            .ok_or(BotComputerStatus::TemporarilyUnavailable)?;
        let queue = report.ticket(revision, device, owner.map(|(_, request)| request));
        Ok((screen, queue))
    }

    pub async fn cancel_open(
        &self,
        bot: Uuid,
        device: Uuid,
        ticket: QueuedOpen,
    ) -> Result<(), ControlError> {
        let request = serde_json::json!({"version": VERSION, "op":"cancel_open", "bot":bot,
            "revision":ticket.revision, "request":ticket.request, "device":device});
        match self.request(bot, request).await {
            Ok((_, report)) if report.cancelled => Ok(()),
            _ => Err(ControlError::Conflict),
        }
    }

    /// Read one bounded frame. A preview must never create or recover a screen.
    pub async fn thumbnail(&self, bot: Uuid) -> Result<String, BotComputerStatus> {
        let unavailable = BotComputerStatus::TemporarilyUnavailable;
        let (_, observation) = self.screen_request(bot, "thumbnail", None).await?;
        let jpeg = observation
            .jpeg
            .filter(|jpeg| {
                observation.screen == Some(ScreenState::Active) && jpeg.len() <= 60 * 1024
            })
            .ok_or(unavailable)?;
        if jpeg_dimensions(&jpeg) != Some((320, 200)) {
            return Err(unavailable);
        }
        Ok(jpeg)
    }

    async fn screen_request(
        &self,
        bot: Uuid,
        op: &str,
        owner: Option<(Uuid, Uuid)>,
    ) -> Result<(Uuid, Observation), BotComputerStatus> {
        let (revision, screen) = self.screen_state(bot).await?;
        let screen = screen.ok_or(BotComputerStatus::Unsupported)?;
        if op == "thumbnail" && screen != ScreenState::Active {
            return Err(BotComputerStatus::TemporarilyUnavailable);
        }
        let mut request =
            serde_json::json!({"version":VERSION, "op":op, "bot":bot, "revision":revision});
        if let Some((device, id)) = owner {
            request["device"] = serde_json::json!(device);
            request["request"] = serde_json::json!(id);
        }
        let (current, observation) = self.request(bot, request).await?;
        if current != revision {
            return Err(BotComputerStatus::TemporarilyUnavailable);
        }
        Ok((revision, observation))
    }

    /// The executor must atomically check the supplied revision before observing the
    /// screen. A response for another Bot or session must never reach the model.
    pub async fn windows(
        &self,
        bot: Uuid,
        revision: Uuid,
    ) -> Result<Vec<String>, BotComputerStatus> {
        self.tools(bot, revision).windows().await
    }

    pub fn tools(&self, bot: Uuid, revision: Uuid) -> ToolSession<'_> {
        ToolSession {
            computer: self,
            bot,
            revision,
            approval: None,
        }
    }

    async fn request(
        &self,
        bot: Uuid,
        request: serde_json::Value,
    ) -> Result<(Uuid, Observation), BotComputerStatus> {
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
                observation,
            }) => Ok((revision, observation)),
            _ => Err(BotComputerStatus::TemporarilyUnavailable),
        }
    }

    async fn exchange(&self, bot: Uuid, request: serde_json::Value) -> Option<State> {
        self.try_exchange(bot, &request).await.ok().flatten()
    }

    async fn try_exchange(
        &self,
        bot: Uuid,
        request: &serde_json::Value,
    ) -> io::Result<Option<State>> {
        let Self::Official {
            socket: Some(socket),
            ..
        } = self
        else {
            return Ok(None);
        };
        let reply = exchange(socket, request).await?;
        Ok(reply
            .filter(|reply| reply.version == VERSION && reply.bot == bot)
            .map(|reply| reply.state))
    }
}

/// A tool call bound to its original Bot and executor revision. Only a call
/// with a live approval can repeat a verified read after transport loss.
pub struct ToolSession<'a> {
    computer: &'a BotComputer,
    bot: Uuid,
    revision: Uuid,
    approval: Option<(&'a Store, Authorization, Check)>,
}

impl<'a> ToolSession<'a> {
    pub fn approved(mut self, store: &'a Store, approval: Authorization, check: Check) -> Self {
        self.approval = Some((store, approval, check));
        self
    }

    pub async fn approval_is_current(&self) -> bool {
        let Some((store, approval, check)) = &self.approval else {
            return false;
        };
        store
            .approval_is_current(Some(approval.revision()), check.clone())
            .await
            .unwrap_or(false)
    }

    pub async fn windows(&self) -> Result<Vec<String>, BotComputerStatus> {
        let request = serde_json::json!({"version":VERSION, "op":"windows", "bot":self.bot, "revision":self.revision});
        let (current, observation) = self.request(request).await?;
        observation
            .windows
            .filter(|_| current == self.revision)
            .ok_or(BotComputerStatus::TemporarilyUnavailable)
    }

    async fn request(
        &self,
        request: serde_json::Value,
    ) -> Result<(Uuid, Observation), BotComputerStatus> {
        let op = request["op"].as_str().unwrap_or_default();
        if self.approval.is_none()
            || !matches!(
                op,
                "windows"
                    | "controls"
                    | "screenshot"
                    | "read"
                    | "attach"
                    | "web_read"
                    | "web_pages"
            )
        {
            return self.computer.request(self.bot, request).await;
        }
        let control = self
            .computer
            .automation_revision(self.bot)
            .ok_or(BotComputerStatus::Paused)?;
        // A graphical read can itself create a desktop. Only retry an already
        // active screen, checking it before the first request and every retry.
        let graphical = matches!(op, "windows" | "controls" | "screenshot");
        let eligible = || async {
            let probe = serde_json::json!({"version":VERSION,"op":"probe","bot":self.bot});
            let (revision, state) = self.computer.request(self.bot, probe).await?;
            if revision != self.revision
                || (matches!(op, "controls" | "screenshot") && !state.application)
                || (matches!(op, "web_read" | "web_pages") && !state.browser_actions)
                || (op == "web_read" && state.screen != Some(ScreenState::Active))
            {
                return Err(BotComputerStatus::TemporarilyUnavailable);
            }
            Ok(!graphical || state.screen == Some(ScreenState::Active))
        };
        let retryable = !graphical || eligible().await?;
        // Keep the approved request intact. In particular a repeated web_read
        // must revalidate its original page, URL and account in the executor.
        let mut retries = ReadRetry::default();
        let unavailable = BotComputerStatus::TemporarilyUnavailable;
        loop {
            let result = self
                .computer
                .while_running(
                    self.bot,
                    control,
                    self.computer.try_exchange(self.bot, &request),
                )
                .await
                .ok_or(BotComputerStatus::Paused)?;
            match result {
                Ok(Some(State::Available {
                    revision,
                    observation,
                })) => return Ok((revision, observation)),
                Ok(Some(State::Paused { .. })) => return Err(BotComputerStatus::Paused),
                Err(error)
                    if retryable
                        && (transient_io(&error)
                            || error.kind() == io::ErrorKind::UnexpectedEof) => {}
                _ => return Err(unavailable),
            }
            if !retries.wait().await || !eligible().await? || !self.approval_is_current().await {
                return Err(unavailable);
            }
        }
    }
}

fn jpeg_dimensions(jpeg: &str) -> Option<(u32, u32)> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let bytes = STANDARD.decode(jpeg).ok()?;
    image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg)
        .into_dimensions()
        .ok()
}

#[cfg(unix)]
async fn exchange(
    socket: &std::path::Path,
    request: &serde_json::Value,
) -> io::Result<Option<Reply>> {
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    // Bound the entire exchange, including connect and partial or unterminated responses.
    // Desktop startup has its own five-second deadline. Keep short observations bounded.
    let (seconds, limit) = match request["op"].as_str() {
        Some("shell" | "install") => (35, 256 * 1024),
        Some("attach") => (5, 2 * 1024 * 1024),
        Some("read" | "write" | "edit") => (5, 512 * 1024),
        Some("wsgi") => (5, 64 * 1024),
        Some("screenshot") => (10, 5 * 1024 * 1024),
        Some("controls" | "type_text" | "click") => (10, 1024 * 1024),
        Some("open") => (6, 64 * 1024),
        Some(
            "web_open" | "web_pages" | "web_read" | "web_fill" | "web_upload" | "web_click"
            | "web_download",
        ) => (20, 1024 * 1024),
        Some("thumbnail") => (2, 64 * 1024),
        Some("control_frame") => (2, 1_400_000),
        _ => (1, 64 * 1024),
    };
    tokio::time::timeout(Duration::from_secs(seconds), async {
        let mut stream = UnixStream::connect(socket).await?;
        stream.write_all(format!("{request}\n").as_bytes()).await?;
        let mut bytes = Vec::new();
        BufReader::new(stream.take(limit))
            .read_until(b'\n', &mut bytes)
            .await?;
        if bytes.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(bytes
            .strip_suffix(b"\n")
            .and_then(|line| serde_json::from_slice(line).ok()))
    })
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

#[cfg(not(unix))]
async fn exchange(_: &std::path::Path, _: &serde_json::Value) -> io::Result<Option<Reply>> {
    Ok(None)
}
