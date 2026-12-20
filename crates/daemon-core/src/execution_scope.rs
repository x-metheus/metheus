//! Scheduled Task Run permissions and their durable approval context.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::approvals::Source;
use crate::execution_target::PlaceKind;
use crate::store::autonomous_tasks::DutyRevisionId;
use crate::store::work::UserMessageSource;
use metheus_protocol::operation::OperationKind;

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
    /// A read-only Run is confined to workspace files. Even a normal Run
    /// cannot start a command on a paired device.
    pub fn allows_operation(self, place: PlaceKind, operation: OperationKind) -> bool {
        match self {
            Self::ReadOnly => (place, operation) == (PlaceKind::BotComputer, OperationKind::Read),
            Self::Normal => (place, operation) != (PlaceKind::Device, OperationKind::Shell),
        }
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

/// The instruction that authorized a Scheduled Task, scoped to its Bot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum TaskRequest {
    Message(i64),
    Duties(DutyRevisionId),
}

/// The original Run and its approval context survive plan edits or deletion.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ExecutionScope {
    pub task: Uuid,
    pub run: Uuid,
    pub mode: PermissionMode,
    pub request: Option<TaskRequest>,
    #[serde(default)]
    pub reporting_mode: ReportingMode,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub precheck_failure: bool,
    /// Fresh Turns for this Run must inspect the Bot Computer after handback.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_handback: bool,
}

impl ExecutionScope {
    pub fn is_autonomous(self) -> bool {
        matches!(self.request, Some(TaskRequest::Duties(_)))
    }

    pub fn reports_new_findings(self) -> bool {
        !self.precheck_failure
            && (self.is_autonomous() || self.reporting_mode == ReportingMode::NewFindings)
    }

    /// Use the authored request or exact saved duty that authorized the plan.
    pub fn approval_source(self, bot: Uuid) -> Option<Source> {
        Some(match self.request? {
            TaskRequest::Message(message_id) => Source::User(UserMessageSource { bot, message_id }),
            TaskRequest::Duties(revision) => Source::Duties { bot, revision },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_permissions_distinguish_workspace_reads_and_paired_device_operations() {
        use crate::execution_target::PlaceKind::{BotComputer, Device};
        use metheus_protocol::operation::OperationKind::{Edit, Read, Shell, Write};
        assert!(PermissionMode::ReadOnly.allows_operation(BotComputer, Read));
        assert!(!PermissionMode::ReadOnly.allows_operation(Device, Read));
        for place in [BotComputer, Device] {
            for operation in [Write, Edit, Shell] {
                assert!(!PermissionMode::ReadOnly.allows_operation(place, operation));
            }
            for operation in [Read, Write, Edit] {
                assert!(PermissionMode::Normal.allows_operation(place, operation));
            }
        }
        assert!(PermissionMode::Normal.allows_operation(BotComputer, Shell));
        assert!(!PermissionMode::Normal.allows_operation(Device, Shell));
    }
}
