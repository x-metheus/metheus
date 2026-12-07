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
    /// Work needs an active provider and model.
    ProviderUnconfigured,
    /// Switching providers or models needs confirmation because work is active.
    ProviderSwitchConfirmationRequired,
    /// The Agent Daemon could not read or save settings.
    SettingsStorageFailed,
    /// The settings request could not be decoded.
    SettingsRequestInvalid,
    /// The requested Provider Configuration is no longer available.
    ProviderConfigurationNotFound,
    /// The saved Provider Configuration changed since the editor loaded it.
    ProviderConfigurationChanged,
    /// The configuration revision was missing or invalid.
    ProviderRevisionInvalid,
    /// The provider name is empty or contains control characters.
    ProviderNameInvalid,
    /// The provider URL is invalid or includes unsupported components.
    ProviderBaseUrlInvalid,
    /// The supplied provider API key is malformed.
    ProviderApiKeyInvalid,
    /// The provider requires an API key and no key is available.
    ProviderApiKeyRequired,
    /// The request supplied an API key while selecting anonymous access.
    ProviderApiKeyMustBeOmitted,
    /// The provider rejected a supplied API key.
    ProviderApiKeyRejected,
    /// The selected model ID is malformed.
    ProviderModelInvalid,
    /// The provider's model list omitted the selected model ID.
    ProviderModelNotListed,
    /// The Agent Daemon could not load the provider's model list.
    ProviderDiscoveryFailed,
    /// The model list exceeded the supported response size.
    ProviderModelListTooLarge {
        /// Maximum size of the model list in mebibytes.
        max_mib: u32,
    },
    /// The supplied Web Search API key is malformed.
    WebSearchApiKeyInvalid,
    /// The selected default Web Search provider has no saved API key.
    WebSearchDefaultProviderUnconfigured,

    // Turn failures (#177)
    /// The Turn exceeded the model context before any tool ran and can be retried.
    TurnContextRetryable,
    /// The Turn exceeded the model context after tool execution and should not be rerun.
    TurnContextAfterTools,
    /// A Turn ended without a complete reply.
    TurnReplyIncomplete,
    /// The provider rejected the Turn's credentials.
    TurnProviderAuthenticationFailed,
    /// The provider is limiting the rate of model requests.
    TurnProviderRateLimited,
    /// The Agent Daemon could not save the Turn's result.
    TurnResultUnsaved,
    /// The work to retry could not be found.
    TurnRetryNotFound,
    /// The work is no longer interrupted.
    TurnRetryNotInterrupted,
    /// Retrying requires approval through Conversation activity on a paired desktop.
    TurnRetryDesktopRequired,
}

/// Stable problem codes returned by the desktop shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "code", content = "params", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ShellProblem {
    ShellCommandFailed,
    ShellKeychainUnavailable,
    ShellSavedConnectionInvalid,
    ShellPairingSaveFailed,
    ShellDaemonAddressInvalid,
    ShellPairingLinkRequired,
    ShellLocalPairingRequired,
    ShellPairingCodeInvalid,
    ShellPairingCodeRejected,
    ShellPairingCodeUnavailable,
    ShellLocalDaemonChanged,
    ShellLocalDaemonUnverified,
    ShellLocalDaemonConfigInvalid,
    ShellLocalDaemonPortRequired,
    ShellLocalDaemonMissing,
    ShellLocalDaemonStartFailed,
    ShellLocalAutostartFailed,
    ShellDaemonUnreachable,
    ShellDaemonResponseInvalid,
    ShellDaemonCertificateUntrusted,
    ShellBrowserUrlInvalid,
    ShellBrowserLinkAuthenticated,
    ShellBrowserOpenFailed,
    ShellAttachmentSourceInvalid,
    ShellAttachmentDownloadFailed,
    ShellFilenameInvalid,
    ShellDownloadSaveFailed,
    ShellImageSourceInvalid,
    ShellImageDownloadFailed,
    ShellImageFormatUnsupported,
    ShellImageTooLarge { max_mib: u32 },
    ShellUpdateCheckFailed,
    ShellUpdateUnavailable,
    ShellUpdateInstallFailed,
    ShellMcpCallbackFailed,
    ShellMcpCallbackLimit,
    ShellNotificationFailed,
    ShellApplicationMenuFailed,
}

/// The source of a coded problem. Both variants flatten into the same wire fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(untagged)]
#[non_exhaustive]
pub enum ProblemKind {
    Daemon(Problem),
    Shell(ShellProblem),
}

/// The wire body for a coded problem returned by the Agent Daemon or the desktop shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[non_exhaustive]
pub struct ProblemBody {
    /// Stable code and any typed display values for that code.
    #[serde(flatten)]
    pub problem: ProblemKind,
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
            problem: ProblemKind::Daemon(problem),
            message,
            field: None,
            output: None,
        }
    }

    /// Creates a desktop-shell problem with an English diagnostic message.
    #[must_use]
    pub const fn shell(problem: ShellProblem, message: Cow<'static, str>) -> Self {
        Self {
            problem: ProblemKind::Shell(problem),
            message,
            field: None,
            output: None,
        }
    }
}
