use std::borrow::Cow;

use metheus_credential_redaction::Scrubber;
use metheus_protocol::{Problem, ProblemBody};
use rig_core::tool::{ToolErrorKind, ToolExecutionError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Diagnostic {
    code: Problem,
    pub(crate) message: &'static str,
}

impl Diagnostic {
    pub(crate) const fn new(code: Problem, message: &'static str) -> Self {
        Self { code, message }
    }
}

impl From<Diagnostic> for ProblemBody {
    fn from(diagnostic: Diagnostic) -> Self {
        problem(diagnostic.code, diagnostic.message)
    }
}

pub(crate) fn problem(code: Problem, message: &'static str) -> ProblemBody {
    ProblemBody::new(code, Cow::Borrowed(message))
}

pub(crate) fn tool_error(kind: ToolErrorKind) -> ProblemBody {
    let (code, message) = match kind {
        ToolErrorKind::InvalidArgs => (
            Problem::ToolInvalidArguments,
            "The tool received invalid arguments.",
        ),
        ToolErrorKind::Timeout => (Problem::ToolTimedOut, "The tool timed out."),
        ToolErrorKind::Cancelled => (Problem::ToolCancelled, "The tool call was cancelled."),
        ToolErrorKind::NotFound => (
            Problem::ToolNotFound,
            "The tool or requested resource was not found.",
        ),
        ToolErrorKind::PermissionDenied => (
            Problem::ToolPermissionDenied,
            "The tool did not have permission to continue.",
        ),
        ToolErrorKind::RateLimited => (Problem::ToolRateLimited, "The tool reached a rate limit."),
        ToolErrorKind::Provider => (
            Problem::ToolProviderFailed,
            "The service used by the tool failed.",
        ),
        ToolErrorKind::Network => (
            Problem::ToolNetworkFailed,
            "The tool could not reach its service.",
        ),
        ToolErrorKind::Other => (Problem::ToolFailed, "The tool failed."),
    };
    problem(code, message)
}

pub(crate) fn scrub_display_output(text: &str, scrubber: &Scrubber) -> String {
    // Keep one compact excerpt in every persisted activity item, including the ellipsis.
    const MAX_BYTES: usize = 1024;
    let mut output = scrubber.redact(text);
    if output.len() > MAX_BYTES {
        output.truncate(output.floor_char_boundary(MAX_BYTES - '…'.len_utf8()));
        output.push('…');
    }
    output
}

pub(crate) const MISSING_CREDENTIAL: &str = "vault_credential_missing";
pub(crate) const APPROVAL_REQUIRED: &str = "vault_approval_required";
pub(crate) const APPROVAL_DENIED: &str = "vault_approval_denied_or_stale";
pub(crate) const EPHEMERAL_UNAVAILABLE: &str = "ephemeral_credential_unavailable";
pub(crate) const READ_ONLY_CODE: &str = "READ_ONLY_REFUSAL";
pub(crate) const SHELL_CREDENTIALS_UNATTENDED: &str = "shell_credentials_unattended";
pub(crate) const DESKTOP_CREDENTIAL_APPROVAL_REQUIRED: &str =
    "desktop_credential_approval_required";
pub(crate) const CREDENTIAL_REQUEST_UNATTENDED: &str = "credential_request_unattended";

pub(crate) fn credential_problem_code(error: &ToolExecutionError) -> Option<Problem> {
    Some(match error.code()? {
        MISSING_CREDENTIAL => Problem::ToolVaultCredentialMissing,
        APPROVAL_REQUIRED => Problem::ToolVaultApprovalRequired,
        APPROVAL_DENIED => Problem::ToolApprovalDenied,
        EPHEMERAL_UNAVAILABLE => Problem::ToolEphemeralCredentialUnavailable,
        READ_ONLY_CODE => Problem::ToolReadOnly,
        SHELL_CREDENTIALS_UNATTENDED | DESKTOP_CREDENTIAL_APPROVAL_REQUIRED => {
            Problem::ToolShellCredentialApprovalRequired
        }
        CREDENTIAL_REQUEST_UNATTENDED => Problem::ToolCredentialRequestNeedsConversation,
        _ => return None,
    })
}

pub(crate) fn credential_problem(error: &ToolExecutionError) -> Option<ProblemBody> {
    let code = credential_problem_code(error)?;
    Some(ProblemBody::new(code, error.message().to_owned().into()))
}
