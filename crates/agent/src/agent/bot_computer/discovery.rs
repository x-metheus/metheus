//! Bind discovery to the Bot, Run, screen session and daemon control generation.
use metheus_daemon_core::execution_scope::ExecutionScope;
use rig_harness::prelude::*;
use uuid::Uuid;

use super::{BotAgent, Computer, PAUSED, SCREENSHOT, UNAVAILABLE, browser, is_computer_tool};

#[derive(Clone, Copy)]
pub(in crate::agent) struct RunControl(pub(super) Option<Uuid>);

impl RunControl {
    pub(in crate::agent) fn capture(world: &World, root: Entity) -> Self {
        Self(world.get_resource::<Computer>().and_then(|computer| {
            computer
                .0
                .automation_revision(world.get::<BotAgent>(root)?.0)
        }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::agent) struct Access {
    pub(super) bot: Uuid,
    pub(super) scope: Option<ExecutionScope>,
    pub(super) revision: Uuid,
    pub(super) control: Uuid,
    screenshots: bool,
    browser: bool,
}

impl Computer {
    pub(in crate::agent) fn paused(&self, bot: Uuid) -> bool {
        self.0.automation_revision(bot).is_none()
    }

    pub(in crate::agent) async fn discover(
        &self,
        bot: Uuid,
        scope: Option<ExecutionScope>,
    ) -> Option<Access> {
        let control = self.0.automation_revision(bot)?;
        let (revision, screenshots, browser) = self.0.probe_tools(bot).await.ok()?;
        (self.0.automation_revision(bot) == Some(control)).then_some(Access {
            bot,
            scope,
            revision,
            control,
            screenshots,
            browser,
        })
    }
}

impl Access {
    pub(in crate::agent) fn for_model(name: &str, images: bool) -> bool {
        name != SCREENSHOT || images
    }

    pub(in crate::agent) fn allows(self, name: &str) -> bool {
        (name != SCREENSHOT || self.screenshots) && (!browser::contains(name) || self.browser)
    }

    pub(in crate::agent) fn eligible(access: Option<Self>, name: &str) -> bool {
        !is_computer_tool(name) || access.is_some_and(|access| access.allows(name))
    }

    // A concurrent directory lookup may outlive Takeover, Handback or a change of owner.
    pub(in crate::agent) fn recheck(
        access: Option<Self>,
        computer: Option<&Computer>,
        bot: Option<Uuid>,
    ) -> Result<Self, (&'static str, &'static str)> {
        let unavailable = ("unavailable", UNAVAILABLE);
        let computer = computer.ok_or(unavailable)?;
        let bot = bot.ok_or(unavailable)?;
        let control = computer
            .0
            .automation_revision(bot)
            .ok_or(("paused", PAUSED))?;
        access
            .filter(|a| a.bot == bot && a.control == control)
            .ok_or(unavailable)
    }
}
