//! Shared wire types for Metheus clients and the Agent Daemon.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use specta::Type;

/// Stable problem codes returned by the Agent Daemon and their display parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "code", content = "params", rename_all = "snake_case")]
pub enum Problem {
    /// The requested Bot does not exist.
    BotNotFound,
}

/// The wire body for a coded problem returned by the Agent Daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ProblemBody {
    /// Stable code and any typed display values for that code.
    #[serde(flatten)]
    pub problem: Problem,
    /// English diagnostic message for operators.
    pub message: Cow<'static, str>,
    /// Request field that failed validation, when applicable.
    // Describe the serialized shape, where None omits the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(type = String)]
    pub field: Option<String>,
    /// Bounded, credential-scrubbed external detail supplied by the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(type = String)]
    pub output: Option<String>,
}
