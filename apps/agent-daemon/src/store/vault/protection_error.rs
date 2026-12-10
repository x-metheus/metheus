use std::fmt;

use metheus_protocol::Problem;
use rig_core::tool::ToolExecutionError;

/// Remediable Vault failures safe to report without raw paths or key-store diagnostics.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ProtectionError {
    KeyPathInvalid,
    KeyUnavailable,
    KeyCleanupFailed,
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
                "Restore the daemon account's access to the original Credential Vault key in the default key store or configured key file. If Keychain is unavailable on headless macOS, set vault_key_file in config.toml to a protected file outside Daemon Home. Use the original 32-byte key for existing encrypted values. Restart the Agent Daemon.",
            ),
            Self::KeyCleanupFailed => (
                "vault_key_cleanup_failed",
                Problem::VaultKeyCleanupFailed,
                "A private Vault key staging file may remain. Find its name in the Agent Daemon logs or output. Remove only that file from the Linux Vault key directory without opening it, then retry.",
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
            Self::KeyCleanupFailed,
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
