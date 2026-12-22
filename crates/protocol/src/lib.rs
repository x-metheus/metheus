//! Shared wire types for Metheus clients and the Agent Daemon.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use specta::Type;
use uuid::Uuid;

pub mod bot_card;
pub mod collaboration;
pub mod conversation;
pub mod diagnostics;
pub mod library;
mod object;
pub mod operation;
pub mod target_device;

pub use object::{Object, string_enum};

/// Retrieval used for a Recall or Library query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    Hybrid,
    LexicalOnly,
}

/// Protocol version shared by this release of the Agent Daemon and desktop.
pub const PROTOCOL_VERSION: u32 = 21;

/// HTTP/1.1 upgrade token for a paired Bot Screen watch connection.
pub const RFB_UPGRADE: &str = "rfb";

/// Oldest desktop protocol version accepted by the Agent Daemon.
pub const MIN_CLIENT_PROTOCOL_VERSION: u32 = 21;

/// Oldest Agent Daemon protocol version accepted by the desktop.
pub const MIN_DAEMON_PROTOCOL_VERSION: u32 = 21;

/// Header sent with paired-device requests to the Agent Daemon.
pub const PROTOCOL_VERSION_HEADER: &str = "x-metheus-protocol-version";

/// Stable name advertised by the Agent Daemon in [`Health`].
pub const SERVICE: &str = "metheus-agent-daemon";

/// Returns whether the desktop supports the Agent Daemon's reported protocol version.
#[must_use]
pub fn accepts_daemon(version: u32) -> bool {
    version >= MIN_DAEMON_PROTOCOL_VERSION
}

/// Identity and compatibility reported by the Agent Daemon’s health endpoint.
#[derive(Debug, Deserialize, Serialize, Type)]
pub struct Health {
    /// Stable service name used to identify an Agent Daemon.
    pub service: String,
    /// Persisted identity of the Daemon Home.
    #[serde(rename = "instanceId")]
    pub instance_id: Uuid,
    /// Zero identifies a health response from before protocol negotiation.
    #[serde(rename = "protocolVersion", default)]
    pub protocol_version: u32,
}

/// The desktop surface opened when an actionable Device Notification is activated.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum NotificationDestination {
    #[default]
    Conversation,
    ScheduledTasks,
}

/// Stable problem codes returned by the Agent Daemon and their display parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "code", content = "params", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Problem {
    /// The requested Bot does not exist.
    BotNotFound,
    /// The document is not visible in this Bot's Library.
    LibraryDocumentNotFound,
    /// Work needs an active provider and model.
    ProviderUnconfigured,
    /// Switching providers or models needs confirmation because work is active.
    ProviderSwitchConfirmationRequired,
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
    /// The Turn exceeded the model context before any tool ran.
    TurnContextRetryable,
    /// The Turn exceeded the model context after tool execution and should not be rerun.
    TurnContextAfterTools,
    /// Legacy problem retained for persisted Conversation events.
    TurnReplyIncomplete,
    /// The provider rejected the Turn's credentials.
    TurnProviderAuthenticationFailed,
    /// The provider is limiting the rate of model requests.
    TurnProviderRateLimited,
    /// The provider's connection or service failed.
    TurnProviderUnavailable,
    /// The provider stopped streaming before the reply finished.
    TurnStreamTruncated,
    /// The Agent Daemon restarted before the Turn finished.
    TurnDaemonInterrupted,
    /// The model returned no usable reply or refused the request.
    TurnEmptyModelReply,
    /// The Bot's Turn failed without an infrastructure fault.
    TurnBotFailed,
    /// The Agent Daemon could not save the Turn's result.
    TurnResultUnsaved,
    /// The work to retry could not be found.
    TurnRetryNotFound,
    /// Legacy problems retained for persisted Conversation events.
    TurnRetryNotInterrupted,
    /// The work's current state does not admit message retry.
    TurnRetryUnavailable,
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
    /// The configured Vault key file path is invalid or inside Daemon Home.
    VaultKeyPathInvalid,
    /// The Agent Daemon could not access the configured Vault key.
    VaultKeyUnavailable,
    /// A failed Vault key publication could not remove its private staging file.
    VaultKeyCleanupFailed,
    /// The configured Vault key has an invalid length or representation.
    VaultKeyInvalid,
    /// A stored Vault field failed authenticated decryption.
    VaultCiphertextUnreadable,
    /// The Agent Daemon could not encrypt a Vault field.
    VaultEncryptionFailed,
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
    /// The tool received invalid input.
    ToolInvalidArguments,
    /// The tool took too long to respond.
    ToolTimedOut,
    /// The tool call was cancelled.
    ToolCancelled,
    /// The tool or the requested resource is unavailable.
    ToolNotFound,
    /// The tool did not have permission to continue.
    ToolPermissionDenied,
    /// The tool made too many requests.
    ToolRateLimited,
    /// The service used by the tool could not complete the request.
    ToolProviderFailed,
    /// The tool could not reach its service.
    ToolNetworkFailed,
    /// The tool could not complete the operation.
    ToolFailed,
    /// The command reported a nonzero exit status.
    ToolCommandFailed {
        /// The exit status reported by the command.
        exit_code: i32,
    },
    /// The Credential Request ended.
    ToolCredentialCaptureInterrupted,
    /// The desktop tool was interrupted after approval.
    ToolDesktopOutcomeUnknown,
    /// The MCP server could not complete the tool call.
    ToolMcpFailed,
    /// Check the MCP Connection in Settings before trying again.
    ToolMcpConnectionUnavailable,
    /// The MCP Connection changed.
    ToolMcpConnectionChanged,
    /// Choose an available MCP Connection for this operation.
    ToolMcpSelectionRequired,
    /// This app is blocked in Settings.
    ToolMcpBlocked,
    /// The same operation is still running or its outcome is unknown.
    ToolMcpRetryRequired,
    /// The MCP server’s response was lost.
    ToolMcpOutcomeUnknown,
    /// The Subagent could not complete its work.
    ToolSubagentFailed,
    /// A required Vault Credential or field is missing.
    ToolVaultCredentialMissing,
    /// This Vault Credential requires approval.
    ToolVaultApprovalRequired,
    /// The operation ended without approval.
    ToolApprovalDenied,
    /// This Scheduled Task allows read-only operations.
    ToolReadOnly,
    /// This Ephemeral Secret is no longer available.
    ToolEphemeralCredentialUnavailable,
    /// This command needs interactive approval to use credentials.
    ToolShellCredentialApprovalRequired,
    /// Open a Credential Request by asking the Bot in the Conversation.
    ToolCredentialRequestNeedsConversation,
    /// Bot permissions allow all operations.
    ApprovalRunAll,
    /// Two Bot Approval Rules apply and give different instructions.
    ApprovalRulesConflict,
    /// Automatic review could not determine which Bot Approval Rules apply.
    ApprovalRulesUncertain,
    /// A Bot Approval Rule requires approval for this operation.
    ApprovalAlwaysAsk,
    /// A Bot Approval Rule allows this operation without approval.
    ApprovalAllowWithoutAsking,
    /// The current request authorizes this operation.
    ApprovalRequestAuthorized,
    /// This operation goes beyond the current request.
    ApprovalRequestOutOfScope,
    /// Automatic review could not confirm that the current request authorizes this operation.
    ApprovalRequestUnverified,
    /// No Bot Approval Rule matched this read.
    ApprovalReadWithoutMatchingRule,
    /// No Bot Approval Rule matched this operation, so approval is required.
    ApprovalOperationWithoutMatchingRule,
    /// Automatic review could not reach a decision.
    ApprovalReviewUnavailable,
    /// The MCP Connection requires approval.
    ApprovalMcpPermissionRequired {
        /// Display name of the MCP Connection.
        connection: String,
    },
    /// Registering a Custom MCP requires confirmation.
    ApprovalMcpRegistrationRequired {
        /// Name of the Custom MCP to register.
        name: String,
    },
    /// A Vault Credential requires approval for this request.
    ApprovalCredentialRequired,
    /// The previous attempt may have taken effect and a repeat requires fresh approval.
    ApprovalOutcomeUnknown,
    /// Using a credential in response to a Card Response requires separate approval.
    ApprovalCardCredentialRequired,
    /// This command can read and copy the attached credential in plaintext.
    ApprovalPlaintextCredentialAccess,
    /// The current Bot Approval Rules require approval for this Precheck.
    ApprovalPrecheckRules,
    /// Bot permissions changed.
    ApprovalSettingsChanged,
    /// The operation changed while approval was pending.
    ApprovalScopeChanged,
    /// The Agent Daemon restarted.
    ApprovalInterruptedByRestart,
    /// The operation ended before it could be approved.
    ApprovalOperationEnded,
    /// Approved in Conversation.
    ApprovalApprovedInChat,
    /// Denied in Conversation.
    ApprovalDeniedInChat,
    /// This approval is no longer pending.
    ApprovalStale,
    /// This Collaboration Request has changed or is no longer available.
    CollaborationStale,
    /// The Precheck configuration is invalid.
    PrecheckDefinitionInvalid,
    /// The Precheck could not access the workspace.
    PrecheckWorkspaceUnavailable,
    /// The Precheck did not have approval to read its input.
    PrecheckReadDenied,
    /// The Precheck could not finish reading its input.
    PrecheckReadFailed,
    /// The Precheck could not read its input.
    PrecheckInputUnreadable,
    /// A Precheck input exceeded the permitted size.
    PrecheckInputTooLarge {
        /// Maximum input size in kibibytes.
        limit_kib: u32,
    },
    /// The Precheck could not produce a result.
    PrecheckObservationFailed,
    /// The Precheck timed out while reading its input.
    PrecheckTimedOut,
    /// The Agent Daemon restarted before the Precheck finished.
    PrecheckInterruptedByRestart,

    // MCP (#174)
    /// The requested MCP App Store entry does not exist.
    McpAppNotFound,
    /// The requested account connection does not exist.
    McpConnectionNotFound,
    /// The authorization attempt is missing or no longer available to the device.
    McpAuthorizationAttemptNotFound,
    /// The Custom MCP name is empty, too long, or contains control characters.
    McpNameInvalid {
        /// Maximum size in UTF-8 bytes.
        max_bytes: u32,
    },
    /// The Custom MCP description is too long.
    McpDescriptionTooLong {
        /// Maximum size in UTF-8 bytes.
        max_bytes: u32,
    },
    /// The account name is too long or contains control characters.
    McpAccountInvalid {
        /// Maximum size in UTF-8 bytes.
        max_bytes: u32,
    },
    /// The Custom MCP endpoint is malformed or too long.
    McpEndpointInvalid {
        /// Maximum size of the normalized URL in bytes.
        max_bytes: u32,
    },
    /// The request used OAuth on a Custom MCP.
    McpCustomOauthUnsupported,
    /// The bearer token is malformed.
    McpBearerTokenInvalid {
        /// Maximum size of the token in bytes.
        max_bytes: u32,
    },
    /// The request supplied a bearer token while using no authentication.
    McpBearerTokenMustBeOmitted,
    /// The request tried to edit settings managed by an official app.
    McpOfficialSettingsManaged,
    /// Authorization requires a paired desktop.
    McpPairedDeviceRequired,
    /// The Agent Daemon host has no OAuth configuration for the official app.
    McpOauthUnconfigured,
    /// Metheus cannot authorize this official app.
    McpOauthUnsupported,
    /// The OAuth configuration on the Agent Daemon host is invalid.
    McpOauthConfigurationInvalid,
    /// This account connection is tied to an obsolete MCP endpoint.
    McpConnectionEndpointChanged,
    /// The desktop's OAuth callback address cannot be used.
    McpCallbackAddressInvalid,
    /// The OAuth response is invalid or expired.
    McpCallbackInvalid,
    /// An authorization for the same target is already in progress.
    McpAuthorizationInProgress,
    /// The Agent Daemon is starting another authorization or is at capacity.
    McpAuthorizationBusy,
    /// The MCP service could not start authorization.
    McpAuthorizationStartFailed,
    /// The MCP service denied access.
    McpAuthorizationDenied,
    /// The MCP service could not complete authorization.
    McpAuthorizationFailed,
    /// The authorization expired before it completed.
    McpAuthorizationExpired,
    /// The authorization target changed during the attempt.
    McpAuthorizationTargetChanged,
    /// The MCP service did not supply a verifiable account identity.
    McpAuthorizationIdentityMissing,
    /// Authorization returned a different account or workspace.
    McpAuthorizationIdentityChanged,
    /// The authorized MCP did not respond with its tools.
    McpAuthorizedEndpointUnavailable,
    // request and storage (#173)
    /// The request body, path, or query could not be decoded.
    RequestInvalid,
    /// The request did not declare a JSON content type.
    RequestJsonContentTypeRequired,
    /// The request body exceeded the endpoint's size limit.
    RequestBodyTooLarge,
    /// The system could not generate a secret for pairing.
    RequestPairingSecretFailed,
    /// The Agent Daemon could not read or save data.
    StorageFailed,
    /// The writer could not accept or acknowledge an operation.
    StorageWriterUnavailable,

    // Standalone Agent Daemon updates (#289)
    /// The confirmed version does not match a ready update.
    UpdateNotReady,
    /// An install has claimed the ready update.
    UpdateInProgress,
    /// The staged executable could not report the target build version.
    UpdatePreflightFailed,
    /// The verified release could not be installed.
    UpdateInstallFailed,

    // Scheduled Tasks (#179)
    /// The Action returned a report that did not follow the task's findings format.
    ScheduledActionInvalidFindings,
    /// The Action reached its autonomous model budget.
    ScheduledActionBudgetExceeded,
    /// The Agent Daemon restarted and the Run could not rerun.
    ScheduledRunInterrupted,

    // remaining legacy codes (#205)
    /// A Conversation message needs nonblank text.
    MessageTextRequired,
    /// A message includes too many attachments.
    AttachmentCountExceeded {
        /// Maximum number of attachments per message.
        max_count: u32,
    },
    /// An attachment name or media type is invalid.
    AttachmentMetadataInvalid,
    /// The attachment is not linked to this Conversation.
    AttachmentNotFound,
    /// The linked attachment has no downloadable content.
    AttachmentUnavailable,
    /// The Agent Daemon could not hand off work for execution.
    TurnRuntimeUnavailable,
    /// The Last-Event-ID header is not a nonnegative event ID.
    EventCursorInvalid,
    /// The supplied pairing code is invalid, expired, or already used.
    PairingCodeRejected,
    /// The request lacks a valid device pairing token.
    DevicePairingRequired,
    /// The request lacks a valid operator token for device management.
    DeviceOperatorTokenRequired,
    /// The device selected for revocation is missing or already revoked.
    DeviceNotFound,
    /// The requested Scheduled Task no longer exists for this Bot.
    ScheduledTaskNotFound,
    /// There is no webhook Trigger for the selected Scheduled Task.
    WebhookNotFound,
    /// The sender did not supply the correct token for this webhook.
    WebhookUnauthorized,
    /// The Scheduled Task cannot queue another webhook payload yet.
    WebhookPendingFull,
    /// The Agent Daemon cannot admit more webhook requests right now.
    WebhookIngressBusy,
    /// The sender did not finish uploading the webhook body in time.
    WebhookBodyTimeout,
    /// The sender did not supply a valid JSON body for this webhook.
    WebhookBodyInvalid,

    // Scheduled Action failures (#167 follow-up)
    /// The Scheduled Action could not start or complete and can be retried from activity.
    ScheduledActionFailed,
    /// The model provider needs configuration or valid authentication before retrying.
    ScheduledActionProviderSetupRequired,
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
    ShellPairingCodeInvalid,
    ShellPairingCodeUnavailable,
    ShellLocalDaemonChanged,
    ShellLocalDaemonUnverified,
    ShellLocalDaemonConfigInvalid,
    ShellLocalDaemonPortRequired,
    ShellLocalDaemonMissing,
    ShellLocalDaemonStartFailed,
    ShellLocalDaemonShutdownFailed,
    ShellLocalAutostartFailed,
    ShellLocalLoginAutostartFailed,
    ShellDaemonUnreachable,
    ShellDaemonResponseInvalid,
    ShellDaemonCertificateUntrusted,
    ShellConnectionChanged,
    ShellDaemonRequestDenied,
    ShellDaemonRequestCancelled,
    ShellBrowserUrlInvalid,
    ShellBrowserLinkAuthenticated,
    ShellBrowserOpenFailed,
    ShellLogFolderOpenFailed,
    /// An Agent Daemon attachment exceeded the native transfer limit.
    ShellAttachmentTooLarge {
        max_kib: u32,
    },
    ShellFilenameInvalid,
    ShellDownloadSaveFailed,
    ShellImageSourceInvalid,
    ShellImageDownloadFailed,
    ShellImageFormatUnsupported,
    ShellImageTooLarge {
        max_mib: u32,
    },
    ShellUpdateCheckFailed,
    ShellUpdateDownloadFailed,
    ShellUpdateUnavailable,
    ShellUpdateDaemonStopFailed,
    ShellUpdateInstallFailed,
    /// The paired Agent Daemon did not report the installed version before the deadline.
    ShellDaemonUpdateTimeout {
        target: String,
    },
    ShellMcpCallbackFailed,
    ShellMcpCallbackLimit,
    ShellNotificationFailed,
    ShellApplicationMenuFailed,
}

impl Problem {
    /// Whether a Turn failure is eligible for user-initiated message retry.
    #[must_use]
    pub const fn is_retryable_infrastructure(&self) -> bool {
        matches!(
            self,
            Self::TurnProviderAuthenticationFailed
                | Self::TurnProviderRateLimited
                | Self::TurnProviderUnavailable
                | Self::TurnStreamTruncated
                | Self::TurnDaemonInterrupted
        )
    }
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
