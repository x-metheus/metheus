//! Translates domain errors at the Rig tool boundary.

use rig_core::effect::Answered;
use rig_core::serve::Reply;
use rig_core::tool::{ToolExecutionError, ToolResult};
use serde_json::json;

use metheus_daemon_core::credential_attachments::ReferenceError;
use metheus_daemon_core::store::recovery::dispatch::DispatchError;
use metheus_daemon_core::store::vault::ProtectionError;

pub(super) fn dispatch_error(error: &DispatchError) -> ToolExecutionError {
    let code = error.code();
    let message = error.to_string();
    if matches!(error, DispatchError::InvalidArguments) {
        return ToolExecutionError::invalid_args(message).with_code(code);
    }
    ToolExecutionError::refused(message.clone())
        .with_code(code)
        .with_model_feedback(
            json!({"status": "refused", "code": code, "message": message}).to_string(),
        )
}

pub(crate) fn dispatch_reply(error: DispatchError) -> Reply {
    Reply::Outcome(Ok(Answered::ToolResult {
        result: ToolResult::failed(dispatch_error(&error)),
    }))
}

pub(super) fn protection_error(error: ProtectionError) -> ToolExecutionError {
    let (code, _, message) = error.diagnostic();
    ToolExecutionError::other(message)
        .with_code(code)
        .with_model_feedback(message)
}

pub(super) fn reference_error(error: ReferenceError) -> ToolExecutionError {
    ToolExecutionError::invalid_args(error.to_string())
}

#[cfg(test)]
mod tests {
    use metheus_protocol::Problem;
    use rig_core::tool::ToolErrorKind;

    use super::{
        Answered, DispatchError, ProtectionError, Reply, dispatch_reply, protection_error,
        reference_error,
    };
    use metheus_daemon_core::activity_problems::credential_problem_code;
    use metheus_daemon_core::credential_attachments::references;

    #[test]
    fn dispatch_replies_keep_stable_codes_and_safe_refusal_feedback() {
        let private = "private storage diagnostic";
        for (error, code) in [
            (DispatchError::AlreadyRunning, "already_running"),
            (DispatchError::OutcomeUnknown, "outcome_unknown"),
            (DispatchError::Stale, "effect_approval_stale"),
            (
                DispatchError::Storage(anyhow::anyhow!(private)),
                "effect_storage_unavailable",
            ),
        ] {
            let Reply::Outcome(Ok(Answered::ToolResult { result })) = dispatch_reply(error) else {
                panic!("expected a tool result");
            };
            let refusal = result.refusal().expect("dispatch refused");
            assert_eq!(refusal.code(), Some(code));
            assert!(!format!("{refusal:?}").contains(private));
            assert!(!refusal.to_string().contains(private));
            let feedback = refusal.model_feedback().unwrap();
            assert!(!feedback.contains(private));
            let feedback: serde_json::Value = serde_json::from_str(feedback).unwrap();
            assert_eq!(feedback["status"], "refused");
            assert_eq!(feedback["code"], code);
            assert_eq!(feedback["message"], refusal.message());
        }
    }

    #[test]
    fn vault_tool_errors_keep_safe_codes_and_remediation() {
        for (error, code, problem) in [
            (
                ProtectionError::KeyPathInvalid,
                "vault_key_path_invalid",
                Problem::VaultKeyPathInvalid,
            ),
            (
                ProtectionError::KeyUnavailable,
                "vault_key_unavailable",
                Problem::VaultKeyUnavailable,
            ),
            (
                ProtectionError::KeyCleanupFailed,
                "vault_key_cleanup_failed",
                Problem::VaultKeyCleanupFailed,
            ),
            (
                ProtectionError::KeyInvalid,
                "vault_key_invalid",
                Problem::VaultKeyInvalid,
            ),
            (
                ProtectionError::CiphertextUnreadable,
                "vault_ciphertext_unreadable",
                Problem::VaultCiphertextUnreadable,
            ),
            (
                ProtectionError::EncryptionFailed,
                "vault_encryption_failed",
                Problem::VaultEncryptionFailed,
            ),
        ] {
            let tool_error = protection_error(error);
            assert_eq!(tool_error.kind(), ToolErrorKind::Other);
            assert!(!tool_error.is_refusal());
            assert_eq!(tool_error.code(), Some(code));
            assert_eq!(tool_error.model_feedback(), Some(error.diagnostic().2));
            assert_eq!(credential_problem_code(code), Some(problem));
        }
    }

    #[test]
    fn invalid_credential_references_keep_tool_argument_feedback() {
        let error = reference_error(references(&[]).unwrap_err());
        assert_eq!(error.kind(), ToolErrorKind::InvalidArgs);
        assert_eq!(
            error.model_feedback(),
            Some("Use one to eight distinct credential handle and field pairs.")
        );
    }
}
