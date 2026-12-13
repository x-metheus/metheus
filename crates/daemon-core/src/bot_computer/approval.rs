//! Approval policy and reviewer-visible data for Bot Computer operations.
use std::borrow::Cow;

use serde_json::{Value, json};
use uuid::Uuid;

use super::browser::{Action, Inspection};
use crate::{
    approvals::{Check, Settings},
    execution_scope::ExecutionScope,
    store::{recovery::ReceiptOwner, scheduled_tasks},
};

pub enum Review {
    Windows,
    Screenshot,
    Explicit,
    ScheduledBrowser(Value),
}

impl Review {
    pub fn browser(
        action: &Action,
        owner: Option<ReceiptOwner>,
    ) -> serde_json::Result<(String, Self)> {
        let mut description = serde_json::to_value(action)?;
        if matches!(action, Action::WebRead(Inspection::Anonymous { .. })) {
            description["access"] = "anonymous text only".into();
        }
        if let Some(text) = description.get_mut("text") {
            *text = "[omitted]".into();
        }
        let operation = description.to_string();
        // Only navigation and anonymous inspection can use a saved rule during a Run.
        let review = match (owner, action) {
            (
                Some(ReceiptOwner::ScheduledRun(_)),
                Action::WebOpen { .. } | Action::WebRead(Inspection::Anonymous { .. }),
            ) => Self::ScheduledBrowser(description),
            _ => Self::Explicit,
        };
        Ok((operation, review))
    }

    pub fn allows_review(&self, settings: &Settings) -> bool {
        match self {
            Self::Explicit => false,
            Self::ScheduledBrowser(_) => !settings.allow_without_asking.is_empty(),
            Self::Windows | Self::Screenshot => true,
        }
    }

    pub(crate) fn confirmation(&self) -> Option<&'static str> {
        matches!(self, Self::Explicit).then_some("Confirm this operation on the Bot Computer.")
    }

    pub(crate) fn verified_read(&self) -> bool {
        matches!(self, Self::Windows)
    }

    pub fn arguments(&self) -> Cow<'_, Value> {
        match self {
            Self::ScheduledBrowser(value) => Cow::Borrowed(value),
            _ => Cow::Owned(json!({})),
        }
    }

    pub fn guidance(&self) -> Option<(&'static str, &'static str)> {
        matches!(self, Self::ScheduledBrowser(_)).then_some((
            "This is a Scheduled Task on the Bot Computer. Opening a URL can send signed-in cookies and execute scripts.",
            " Only match allow_without_asking if a saved rule explicitly covers unattended browser use for the proposed operation and site. Permission to read anonymous text alone does not authorize opening it.",
        ))
    }
}

/// A grant is bound to the Run and the request authorizing its target.
pub fn check(bot: Uuid, scope: Option<ExecutionScope>) -> Check {
    match scope {
        None => Check::bot_exists(bot),
        Some(scope) => {
            Check::database(move |db| scheduled_tasks::execution_authorized(db, bot, scope))
        }
    }
}
