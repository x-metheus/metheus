//! Ordered credential fields for daemon-host and paired desktop shell calls.

use rig_core::tool::ToolExecutionError;
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;

use crate::store::vault::{References, valid_field_name};

pub(crate) const MAX_ATTACHMENTS: usize = 8;

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attachment {
    /// Opaque Vault or one-time credential handle.
    pub(crate) handle: String,
    /// The field whose raw contents the file will contain.
    pub(crate) field: String,
}

/// Validates each ordered pair before building the lookup used to resolve the fields.
pub(crate) fn references(attachments: &[Attachment]) -> Result<References, ToolExecutionError> {
    let invalid = || {
        ToolExecutionError::invalid_args(
            "Use one to eight distinct credential handle and field pairs.",
        )
    };
    if attachments.is_empty() || attachments.len() > MAX_ATTACHMENTS {
        return Err(invalid());
    }
    let mut references = References::new();
    for Attachment { handle, field } in attachments {
        let valid = handle.split_once(':').is_some_and(|(kind, id)| {
            matches!(kind, "vault" | "ephemeral") && Uuid::parse_str(id).is_ok()
        }) && valid_field_name(field);
        if !valid
            || !references
                .entry(handle.clone())
                .or_default()
                .insert(field.clone())
        {
            return Err(invalid());
        }
    }
    Ok(references)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_attachment_pairs_are_rejected() {
        let attachment = Attachment {
            handle: "vault:00000000-0000-4000-8000-000000000001".to_owned(),
            field: "token".to_owned(),
        };
        let second = Attachment {
            field: "other".to_owned(),
            ..attachment.clone()
        };
        assert!(references(&[attachment.clone(), second]).is_ok());
        assert!(references(&[attachment.clone(), attachment]).is_err());
    }
}
