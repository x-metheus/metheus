use std::borrow::Cow;

use metheus_protocol::{Problem, ProblemBody};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub(crate) code: Problem,
    pub message: &'static str,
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

pub fn problem(code: Problem, message: &'static str) -> ProblemBody {
    ProblemBody::new(code, Cow::Borrowed(message))
}

pub const INCOMPLETE_CONTEXT: &str = "The Conversation and current Turn do not fit the model context. Choose a model with a larger context window, shorten the input, or retry after observation finishes.";
pub const MISSING_CREDENTIAL: &str = "vault_credential_missing";
pub const APPROVAL_REQUIRED: &str = "vault_approval_required";
pub const APPROVAL_DENIED: &str = "vault_approval_denied_or_stale";
pub const EPHEMERAL_UNAVAILABLE: &str = "ephemeral_credential_unavailable";
pub const READ_ONLY_CODE: &str = "READ_ONLY_REFUSAL";
pub const SHELL_CREDENTIALS_UNATTENDED: &str = "shell_credentials_unattended";
pub const DESKTOP_CREDENTIAL_APPROVAL_REQUIRED: &str = "desktop_credential_approval_required";
pub const CREDENTIAL_REQUEST_UNATTENDED: &str = "credential_request_unattended";

pub fn credential_problem_code(code: &str) -> Option<Problem> {
    Some(match code {
        MISSING_CREDENTIAL => Problem::ToolVaultCredentialMissing,
        APPROVAL_REQUIRED => Problem::ToolVaultApprovalRequired,
        APPROVAL_DENIED => Problem::ToolApprovalDenied,
        EPHEMERAL_UNAVAILABLE => Problem::ToolEphemeralCredentialUnavailable,
        READ_ONLY_CODE => Problem::ToolReadOnly,
        SHELL_CREDENTIALS_UNATTENDED | DESKTOP_CREDENTIAL_APPROVAL_REQUIRED => {
            Problem::ToolShellCredentialApprovalRequired
        }
        CREDENTIAL_REQUEST_UNATTENDED => Problem::ToolCredentialRequestNeedsConversation,
        code => return crate::store::vault::ProtectionError::problem_for_code(code),
    })
}
