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
    // credentials and identity (#175)
    /// The supplied host binding is invalid.
    VaultHostInvalid,
    /// This Vault Credential needs at least one host binding.
    VaultHostsRequired,
    /// The requested Vault Credential no longer exists.
    VaultCredentialNotFound,
    /// The saved Vault Credential changed since it was loaded.
    VaultRevisionConflict,
    /// A new Vault Credential needs a kind.
    VaultKindRequired,
    /// The kind of an existing Vault Credential cannot change.
    VaultKindImmutable,
    /// A Vault Credential needs a name.
    VaultNameRequired,
    /// A credential field name contains unsupported characters or is empty.
    VaultFieldNameInvalid,
    /// A credential field name occurs more than once.
    VaultFieldNameDuplicate,
    /// A required credential field has no value.
    VaultFieldRequired,
    /// The credential's model-visible metadata exceeds the supported size.
    VaultMetadataTooLarge,
    /// The Credential Request is no longer pending.
    CredentialRequestStale,
    /// The submission contains fields the Bot did not request.
    CredentialRequestFieldsUnexpected,
    /// The Credential Request's saved name is too long.
    CredentialRequestNameTooLong {
        /// Maximum number of characters in the name.
        max_chars: u32,
    },
    /// The selected Vault Credential is missing or has changed.
    CredentialRequestSelectionChanged,
    /// The selected Vault Credential does not satisfy the requested kind or fields.
    CredentialRequestSelectionIncompatible,
    /// The selected Vault Credential needs valid host bindings in Settings.
    CredentialRequestSelectionHostsInvalid,
    /// The originating work can no longer accept a one-time credential.
    CredentialRequestOneTimeUnavailable,
    /// The selected Bot Permission mode is missing or unrecognized.
    PermissionModeInvalid,
    /// A Bot Approval Rule list is missing or contains an invalid rule.
    PermissionRulesInvalid,
    /// A device needs a name to issue a pairing code.
    DeviceNameRequired,
    /// A device name contains control characters.
    DeviceNameInvalid,
    /// The device name exceeds the pairing name limit.
    DeviceNameTooLong {
        /// Maximum size of the encoded device name in bytes.
        max_bytes: u32,
    },
    /// A Bot name cannot be blank.
    BotNameRequired,

    // Card Responses (#176)
    /// The card is unavailable for a response.
    CardNotFound,
    /// The card no longer accepts responses.
    CardClosed,
    /// The response does not use the interaction offered by the Bot Card.
    CardActionUnavailable,
    /// The Bot Card item is missing or is unavailable for the selected action.
    CardItemUnavailable,
    /// The stored Bot Card has an invalid definition.
    CardDefinitionInvalid,
    /// The response includes a value for a field outside the selected action.
    CardFieldUnknown,
    /// A text field needs a text value.
    CardTextInvalid,
    /// Text submitted with a Card Response exceeds the supported length.
    CardTextTooLong {
        /// Maximum number of characters in the submitted text.
        limit: u32,
    },
    /// A numeric field needs a number.
    CardNumberInvalid,
    /// A checkbox needs a boolean value.
    CardCheckboxInvalid,
    /// The selection must contain distinct options offered by the Bot Card.
    CardChoicesInvalid,
    /// The field accepts at most one option.
    CardChoiceSingleRequired,
    /// The number is outside the range offered by the Bot Card.
    CardNumberOutOfRange,
    /// The number does not match an available slider step.
    CardNumberStepInvalid,
    /// The date or time does not match the available input.
    CardDateTimeInvalid,
    /// The date or time is outside the range offered by the Bot Card.
    CardDateTimeOutOfRange,
    /// One or more values failed a check on the Bot Card.
    CardCheckFailed,
    /// The response does not match the Bot Question that was offered.
    QuestionResponseMismatch,
    /// An answer was supplied more than once for the same question.
    QuestionAnswerDuplicate,
    /// The question requires a text answer.
    QuestionTextRequired,
    /// The question requires an offered choice.
    QuestionChoiceRequired,
    /// This question does not offer an Other answer.
    QuestionOtherUnavailable,
    /// The Other answer is blank.
    QuestionOtherBlank,
    /// The question accepts at most one answer.
    QuestionSingleAnswerRequired,
    /// The response is missing a required answer.
    QuestionAnswerRequired {
        /// Prompt of the unanswered Bot Question.
        prompt: String,
    },
    /// An option was selected more than once for the same answer.
    QuestionOptionDuplicate,
    /// The selected option was not offered for this Bot Question.
    QuestionOptionUnavailable,

    // activity and approvals (#178)
    ToolInvalidArguments,
    ToolTimedOut,
    ToolCancelled,
    ToolNotFound,
    ToolPermissionDenied,
    ToolRateLimited,
    ToolProviderFailed,
    ToolNetworkFailed,
    ToolFailed,
    ToolCommandFailed {
        exit_code: i32,
    },
    ToolCredentialCaptureInterrupted,
    ToolDesktopOutcomeUnknown,
    ToolInterruptedByRestart,
    ToolMcpFailed,
    ToolMcpConnectionUnavailable,
    ToolMcpConnectionChanged,
    ToolMcpSelectionRequired,
    ToolMcpBlocked,
    ToolMcpRetryRequired,
    ToolMcpOutcomeUnknown,
    ToolSubagentFailed,
    ToolSubagentCredentialRequired,
    ToolVaultCredentialMissing,
    ToolVaultApprovalRequired,
    ToolApprovalDenied,
    ToolReadOnly,
    ToolEphemeralCredentialUnavailable,
    ToolRetryDesktopRequired,
    ToolRetryUnavailable,
    ApprovalRunAll,
    ApprovalRulesConflict,
    ApprovalRulesUncertain,
    ApprovalAlwaysAsk,
    ApprovalAllowWithoutAsking,
    ApprovalRequestAuthorized,
    ApprovalRequestOutOfScope,
    ApprovalRequestUnverified,
    ApprovalReadWithoutMatchingRule,
    ApprovalOperationWithoutMatchingRule,
    ApprovalReviewUnavailable,
    ApprovalMcpPermissionRequired {
        connection: String,
    },
    ApprovalMcpRegistrationRequired {
        name: String,
    },
    ApprovalCredentialRequired,
    ApprovalCardCredentialRequired,
    ApprovalPlaintextCredentialAccess,
    ApprovalPrecheckRules,
    ApprovalSettingsChanged,
    ApprovalScopeChanged,
    ApprovalInterruptedByRestart,
    ApprovalOperationEnded,
    ApprovalApprovedInChat,
    ApprovalDeniedInChat,
    ApprovalStale,
    PrecheckDefinitionInvalid,
    PrecheckWorkspaceUnavailable,
    PrecheckReadDenied,
    PrecheckReadFailed,
    PrecheckInputUnreadable,
    PrecheckInputTooLarge {
        limit_kib: u32,
    },
    PrecheckObservationFailed,
    PrecheckTimedOut,
    PrecheckInterruptedByRestart,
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
