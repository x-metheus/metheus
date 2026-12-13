//! Optional Bot Screen capability. The inherited executor channel carries only
//! Bot-scoped v1 operations. The daemon owns durable pause and approval state.

pub mod approval;
pub mod browser;
mod control;
mod executor;
#[cfg(unix)]
mod rfb;
mod viewer;
pub use control::{Action, ControlError, ControlFeed, ScreenControl};
pub use executor::{Executor, ExecutorSettings};
pub use metheus_bot_screen_protocol::ScreenState;

use crate::{
    approvals::{Authorization, Check},
    read_retry::{ReadRetry, transient_io},
    store::Store,
};
use metheus_bot_screen_protocol::{Observation, Operation, State};
use serde::Serialize;
use std::{io, sync::Arc};
use uuid::Uuid;

#[derive(Clone, Default)]
pub struct BotComputer {
    controls: Option<Arc<control::Controls>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum BotComputerStatus {
    Unsupported,
    TemporarilyUnavailable,
    QueueFull,
    Paused,
    Available,
}

impl BotComputer {
    pub fn is_configured(&self) -> bool {
        self.controls.is_some()
    }

    /// Check readiness without allocating or observing a desktop.
    pub async fn probe(&self, bot: Uuid) -> Result<Uuid, BotComputerStatus> {
        self.screen_state(bot).await.map(|(revision, _)| revision)
    }

    pub async fn screen_state(
        &self,
        bot: Uuid,
    ) -> Result<(Uuid, Option<ScreenState>), BotComputerStatus> {
        self.request(bot, Operation::Probe {})
            .await
            .map(|(revision, observation)| (revision, observation.screen))
    }

    /// Explicitly start or reuse this Bot's desktop, including recovery after loss.
    pub async fn open_screen(&self, bot: Uuid) -> Result<ScreenState, BotComputerStatus> {
        let (revision, screen) = self.screen_state(bot).await?;
        screen.ok_or(BotComputerStatus::Unsupported)?;
        self.request(bot, Operation::Open { revision }).await?;
        Ok(ScreenState::Active)
    }

    /// Read one bounded frame. A preview must never create or recover a screen.
    pub async fn thumbnail(&self, bot: Uuid) -> Result<String, BotComputerStatus> {
        let (revision, screen) = self.screen_state(bot).await?;
        if screen.ok_or(BotComputerStatus::Unsupported)? != ScreenState::Active {
            return Err(BotComputerStatus::TemporarilyUnavailable);
        }
        self.request(bot, Operation::Thumbnail { revision })
            .await?
            .1
            .jpeg
            .filter(|jpeg| jpeg_dimensions(jpeg) == Some((320, 200)))
            .ok_or(BotComputerStatus::TemporarilyUnavailable)
    }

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
        request: Operation,
    ) -> Result<(Uuid, Observation), BotComputerStatus> {
        if !self.is_configured() {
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
            Some(State::QueueFull { .. }) => Err(BotComputerStatus::QueueFull),
            Some(State::Paused { .. }) => Err(BotComputerStatus::Paused),
            Some(State::Available {
                revision,
                observation,
            }) => Ok((revision, observation)),
            _ => Err(BotComputerStatus::TemporarilyUnavailable),
        }
    }

    async fn exchange(&self, bot: Uuid, request: Operation) -> Option<State> {
        self.try_exchange(bot, request).await.ok()
    }

    async fn try_exchange(&self, bot: Uuid, request: Operation) -> io::Result<State> {
        let controls = self.controls.as_ref().ok_or(io::ErrorKind::NotConnected)?;
        controls
            .client
            .call(bot, request)
            .await
            .map(|(state, _)| state)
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

    pub async fn screenshot(&self) -> Option<String> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let png = self
            .request(Operation::Screenshot {
                revision: self.revision,
            })
            .await
            .ok()?
            .1
            .screenshot?;
        let bytes = STANDARD.decode(&png).ok()?;
        let (width, height) =
            image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png)
                .into_dimensions()
                .ok()?;
        (width <= 1280 && height <= 800).then_some(png)
    }

    pub async fn windows(&self) -> Result<Vec<String>, BotComputerStatus> {
        self.request(Operation::Windows {
            revision: self.revision,
        })
        .await?
        .1
        .windows
        .ok_or(BotComputerStatus::TemporarilyUnavailable)
    }

    async fn request(&self, request: Operation) -> Result<(Uuid, Observation), BotComputerStatus> {
        use browser::Action;
        let graphical = matches!(
            request,
            Operation::Windows { .. } | Operation::Screenshot { .. }
        );
        let browser_read = matches!(
            request,
            Operation::Browser {
                action: Action::WebRead(_),
                ..
            }
        );
        let pages = matches!(
            request,
            Operation::Browser {
                action: Action::WebPages {},
                ..
            }
        );
        if self.approval.is_none() || !(graphical || browser_read || pages) {
            return self.computer.request(self.bot, request).await;
        }
        let control = self
            .computer
            .automation_revision(self.bot)
            .ok_or(BotComputerStatus::Paused)?;
        // A graphical read can itself create a desktop. Only retry an already
        // active screen, checking it before the first request and every retry.
        let eligible = || async {
            let (revision, state) = self.computer.request(self.bot, Operation::Probe {}).await?;
            if revision != self.revision
                || (matches!(request, Operation::Screenshot { .. }) && !state.screenshots)
                || ((browser_read || pages) && !state.browser_actions)
                || (browser_read && state.screen != Some(ScreenState::Active))
            {
                return Err(BotComputerStatus::TemporarilyUnavailable);
            }
            Ok(!graphical || state.screen == Some(ScreenState::Active))
        };
        let retryable = !graphical || eligible().await?;
        let mut retries = ReadRetry::default();
        let unavailable = BotComputerStatus::TemporarilyUnavailable;
        loop {
            let result = self
                .computer
                .while_running(
                    self.bot,
                    control,
                    self.computer.try_exchange(self.bot, request.clone()),
                )
                .await
                .ok_or(BotComputerStatus::Paused)?;
            match result {
                Ok(State::Available {
                    revision,
                    observation,
                }) => return Ok((revision, observation)),
                Ok(State::Paused { .. }) => return Err(BotComputerStatus::Paused),
                Ok(State::QueueFull { .. }) => return Err(BotComputerStatus::QueueFull),
                Ok(State::Interrupted { .. }) if retryable => {}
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
