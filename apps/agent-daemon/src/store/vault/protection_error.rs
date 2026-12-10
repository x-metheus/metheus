use std::fmt;

use metheus_protocol::Problem;
use rig_core::tool::ToolExecutionError;

/// Remediable Vault failures safe to report without raw paths or key-store diagnostics.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ProtectionError {
    KeyPathInvalid,
    KeyUnavailable,
    KeyInvalid,
    CiphertextUnreadable,
    EncryptionFailed,
}

impl ProtectionError {
    pub(crate) const fn diagnostic(self) -> (&'static str, Problem, &'static str) {
        match self {
            Self::KeyPathInvalid => (
                "vault_key_path_invalid",
                Problem::VaultKeyPathInvalid,
                "Configure the Vault key file at an absolute external path or under $CREDENTIALS_DIRECTORY, then restart the Agent Daemon.",
            ),
            Self::KeyUnavailable => (
                "vault_key_unavailable",
                Problem::VaultKeyUnavailable,
                if cfg!(target_os = "macos") {
                    "Restore access to the original Vault key in Keychain or configure vault_key_file with the original key bytes, then restart the Agent Daemon."
                } else {
                    "Restore access to the original Vault key, then restart the Agent Daemon."
                },
            ),
            Self::KeyInvalid => (
                "vault_key_invalid",
                Problem::VaultKeyInvalid,
                "Restore the original 32-byte Vault key, then restart the Agent Daemon.",
            ),
            Self::CiphertextUnreadable => (
                "vault_ciphertext_unreadable",
                Problem::VaultCiphertextUnreadable,
                "The Agent Daemon could not decrypt a stored Vault value. Verify the original key and the Vault backup.",
            ),
            Self::EncryptionFailed => (
                "vault_encryption_failed",
                Problem::VaultEncryptionFailed,
                "The Agent Daemon could not encrypt a Vault value. Retry the operation.",
            ),
        }
    }

    pub(crate) fn problem_for_code(code: &str) -> Option<Problem> {
        [
            Self::KeyPathInvalid,
            Self::KeyUnavailable,
            Self::KeyInvalid,
            Self::CiphertextUnreadable,
            Self::EncryptionFailed,
        ]
        .into_iter()
        .find_map(|error| {
            let (candidate, problem, _) = error.diagnostic();
            (candidate == code).then_some(problem)
        })
    }

    pub(crate) fn tool_error(self) -> ToolExecutionError {
        let (code, _, message) = self.diagnostic();
        ToolExecutionError::other(message)
            .with_code(code)
            .with_model_feedback(message)
    }
}

impl fmt::Display for ProtectionError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(self.diagnostic().2)
    }
}

impl std::error::Error for ProtectionError {}
