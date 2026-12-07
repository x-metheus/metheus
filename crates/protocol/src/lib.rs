//! Shared wire types for Metheus clients and the Agent Daemon.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use specta::Type;

/// Stable problem codes returned by the Agent Daemon and their display parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "code", content = "params", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Problem {
    /// The requested Bot does not exist.
    BotNotFound,
    ProviderUnconfigured,
    ProviderSwitchConfirmationRequired,
    SettingsStorageFailed,
    SettingsRequestInvalid,
    ProviderConfigurationNotFound,
    ProviderConfigurationChanged,
    ProviderRevisionInvalid,
    ProviderNameInvalid,
    ProviderBaseUrlInvalid,
    ProviderApiKeyInvalid,
    ProviderApiKeyRequired,
    ProviderApiKeyMustBeOmitted,
    ProviderApiKeyRejected,
    ProviderModelInvalid,
    ProviderModelNotListed,
    ProviderDiscoveryFailed,
    ProviderModelListTooLarge {
        max_mib: u32,
    },
    WebSearchApiKeyInvalid,
    WebSearchDefaultProviderUnconfigured,
}

/// The wire body for a coded problem returned by the Agent Daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[non_exhaustive]
pub struct ProblemBody {
    /// Stable code and any typed display values for that code.
    #[serde(flatten)]
    pub problem: Problem,
    /// English diagnostic message for operators.
    pub message: Cow<'static, str>,
    /// Request field that failed validation, when applicable.
    #[serde(default, skip_serializing_if = "Option::<ProblemText>::is_none")]
    #[specta(type = ProblemText)]
    pub field: Option<ProblemText>,
    /// Bounded, credential-scrubbed external detail supplied by the caller.
    #[serde(default, skip_serializing_if = "Option::<ProblemText>::is_none")]
    #[specta(type = ProblemText)]
    pub output: Option<ProblemText>,
}

// Specta's unified format retains null in Option<T>. Export the value when present,
// and use the same type in the serde omission predicate so the compiler checks it.
type ProblemText = String;

impl ProblemBody {
    /// Creates a coded problem with an English diagnostic message.
    #[must_use]
    pub const fn new(problem: Problem, message: Cow<'static, str>) -> Self {
        Self {
            problem,
            message,
            field: None,
            output: None,
        }
    }
}
