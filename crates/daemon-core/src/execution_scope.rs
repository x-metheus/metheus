//! Scheduled Task Run permissions and their durable approval context.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::approvals::Source;
use crate::store::work::UserMessageSource;
use crate::tool_names::WORKSPACE_READ;

/// Feedback for operations forbidden by the Run's read-only mode.
pub const READ_ONLY_REFUSAL: &str =
    "This Scheduled Task is read-only. Report findings or suggest the change in the Conversation.";

/// Permission selected for the plan and snapshotted when a Trigger starts a Run.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Use the Daemon’s normal tool approvals and access checks.
    #[default]
    Normal,
    /// Allow verified reads and internal Run coordination under current approvals.
    ReadOnly,
}

impl PermissionMode {
    /// Check the declared Precheck operation before consulting the Bot's current approvals.
    pub(crate) fn check_precheck(self, operation: &str) -> Result<(), &'static str> {
        (self == Self::Normal || operation == WORKSPACE_READ)
            .then_some(())
            .ok_or(READ_ONLY_REFUSAL)
    }
}

/// Controls when a successful Action publishes a report in the Conversation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ReportingMode {
    /// Publish a report after every completed Action.
    #[default]
    EveryAction,
    /// Publish only findings the task has not reported before.
    NewFindings,
}

/// The original Run and its approval context survive plan edits or deletion.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ExecutionScope {
    pub task: Uuid,
    pub run: Uuid,
    pub mode: PermissionMode,
    pub request: Option<i64>,
    #[serde(default)]
    pub autonomous: bool,
    #[serde(default)]
    pub reporting_mode: ReportingMode,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub precheck_failure: bool,
    /// Fresh Turns for this Run must inspect the Bot Computer after handback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_handback: bool,
}

impl ExecutionScope {
    pub fn reports_new_findings(self) -> bool {
        !self.precheck_failure
            && (self.autonomous || self.reporting_mode == ReportingMode::NewFindings)
    }

    /// Use the authored request or exact saved duty that authorized the plan.
    pub fn approval_source(self, bot: Uuid) -> Option<Source> {
        let source = UserMessageSource {
            bot,
            message_id: self.request?,
        };
        Some(if self.autonomous {
            Source::Duties(source)
        } else {
            Source::User(source)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_prechecks_only_allow_workspace_reads() {
        assert_eq!(PermissionMode::ReadOnly.check_precheck("read"), Ok(()));
        assert_eq!(
            PermissionMode::ReadOnly.check_precheck("shell"),
            Err(READ_ONLY_REFUSAL)
        );
        assert_eq!(
            PermissionMode::ReadOnly.check_precheck("task"),
            Err(READ_ONLY_REFUSAL)
        );
    }
}
