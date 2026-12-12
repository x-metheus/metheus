//! Metadata and write-only resolution for Conversation Credential Requests.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::ephemeral_credentials::{CredentialScope, SecretValue};
use crate::store::vault::{
    CredentialKind, normalize_allowed_hosts, normalize_host_binding, valid_field_name,
};

pub(crate) const EVENT: &str = "credential_request";
pub const TOOL: &str = "request_credential";
const MAX_FIELDS: usize = 8;
const LABEL_LIMIT: usize = 120;
pub const CAPTURE_NAME_LIMIT: u32 = 120;

// Tool feedback is consumed by the Bot and retains its existing codes.
#[derive(Debug)]
pub struct RequestValidationError(pub &'static str, pub &'static str);

#[derive(Debug)]
pub enum CaptureError {
    FieldRequired { name: String },
    FieldsUnexpected,
    NameTooLong,
    SelectionNotFound,
    SelectionChanged,
    SelectionIncompatible,
    SelectionHostsInvalid,
    ScopeUnavailable,
}

impl CaptureError {
    pub const fn message(&self) -> &'static str {
        match self {
            Self::FieldRequired { .. } => "Enter a value for the requested field.",
            Self::FieldsUnexpected => "Submit only the requested fields.",
            Self::NameTooLong => "Enter a credential name of up to 120 characters.",
            Self::SelectionNotFound => "The selected Vault Credential no longer exists.",
            Self::SelectionChanged => "The selected Vault Credential has changed.",
            Self::SelectionIncompatible => {
                "Select a saved credential of the requested kind with all requested fields filled."
            }
            Self::SelectionHostsInvalid => {
                "Update the saved credential's host bindings in Settings before selecting it."
            }
            Self::ScopeUnavailable => "This work can no longer accept a one-time credential.",
        }
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CaptureError {}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum Persistence {
    Vault,
    Ephemeral,
}

/// Facts supplied by the Agent before admission. Only the daemon can open a request.
pub struct RequestDraft {
    pub id: Uuid,
    pub bot: Uuid,
    pub kind: CredentialKind,
    pub persistence: Persistence,
    pub label: String,
    pub reason: String,
    pub url: Option<String>,
    pub suggested_name: Option<String>,
    pub allowed_hosts: Vec<String>,
    pub fields: Vec<RequestedField>,
}

/// A request for visibility cannot override the credential template.
pub struct RequestedField {
    pub name: String,
    pub label: String,
    pub placeholder: Option<String>,
    pub requested_public: bool,
}

/// Validated metadata shared by storage and paired clients.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub(crate) kind: CredentialKind,
    pub(crate) persistence: Persistence,
    pub(crate) label: String,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggested_name: Option<String>,
    allowed_hosts: Vec<String>,
    pub(crate) fields: Vec<Field>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vault_only: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub(crate) struct Field {
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    placeholder: Option<String>,
    secret: bool,
}

impl RequestDraft {
    pub(crate) fn into_pending(
        self,
        scope: Option<&CredentialScope>,
    ) -> Result<Event, RequestValidationError> {
        if self.label.trim().is_empty()
            || self.label.chars().count() > LABEL_LIMIT
            || self.reason.trim().is_empty()
            || self.reason.chars().count() > 400
            || self
                .suggested_name
                .as_ref()
                .is_some_and(|name| name.chars().count() > LABEL_LIMIT)
        {
            return Err(RequestValidationError(
                "invalid_credential_request_text",
                "Provide a label up to 120 characters, a reason up to 400, and an optional suggested name up to 120.",
            ));
        }
        let allowed_hosts = normalize_allowed_hosts(self.allowed_hosts)
            .map_err(|error| RequestValidationError("invalid_vault_host", error.message()))?;
        let url = self
            .url
            .as_deref()
            .map(https_url)
            .transpose()?
            .map(Into::into);
        let mut names = HashSet::new();
        for field in &self.fields {
            if !valid_field_name(&field.name) || !names.insert(field.name.as_str()) {
                return Err(RequestValidationError(
                    "invalid_credential_request_field",
                    "Use unique lowercase field names with letters, digits, and underscores.",
                ));
            }
            if field.label.trim().is_empty()
                || field.label.chars().count() > LABEL_LIMIT
                || field
                    .placeholder
                    .as_ref()
                    .is_some_and(|text| text.chars().count() > LABEL_LIMIT)
            {
                return Err(RequestValidationError(
                    "invalid_credential_request_field_text",
                    "Field labels and placeholders can have up to 120 characters.",
                ));
            }
            if field.requested_public
                && matches!(
                    (self.kind, field.name.as_str()),
                    (CredentialKind::ApiToken, "token")
                        | (CredentialKind::Login, "password" | "totp_secret")
                )
            {
                return Err(RequestValidationError(
                    "invalid_credential_request_visibility",
                    "This template field must be secret.",
                ));
            }
        }
        let missing: Vec<_> = self
            .kind
            .required_fields()
            .iter()
            .copied()
            .filter(|name| !names.contains(name))
            .map(|name| Field {
                name: name.to_owned(),
                label: None,
                placeholder: None,
                secret: self.kind.is_secret(name),
            })
            .collect();
        if self.fields.len() + missing.len() > MAX_FIELDS {
            return Err(RequestValidationError(
                "invalid_credential_request_field_count",
                "Request at most eight fields, including required template fields.",
            ));
        }
        let fields = self
            .fields
            .into_iter()
            .map(|field| Field {
                secret: self.kind.is_secret(&field.name),
                name: field.name,
                label: Some(field.label),
                placeholder: field.placeholder,
            })
            .chain(missing)
            .collect();
        Ok(Event {
            id: self.id,
            bot: self.bot,
            status: Status::Pending,
            request: Request {
                kind: self.kind,
                persistence: if scope.is_some() {
                    self.persistence
                } else {
                    Persistence::Vault
                },
                label: self.label,
                reason: self.reason,
                url,
                suggested_name: self.suggested_name,
                allowed_hosts,
                fields,
                vault_only: scope.is_none().then_some(true),
            },
            fulfillment: None,
        })
    }
}

impl Request {
    pub(crate) fn validate_capture_fields(
        &self,
        values: &BTreeMap<String, SecretValue>,
    ) -> Result<(), CaptureError> {
        if let Some(field) = self.fields.iter().find(|field| {
            values
                .get(&field.name)
                .is_none_or(|value| value.expose().is_empty())
        }) {
            return Err(CaptureError::FieldRequired {
                name: field.name.clone(),
            });
        }
        if values.len() != self.fields.len() {
            return Err(CaptureError::FieldsUnexpected);
        }
        Ok(())
    }
}

fn https_url(input: &str) -> Result<Url, RequestValidationError> {
    const INVALID: RequestValidationError = RequestValidationError(
        "invalid_credential_request_url",
        "The credential link must be an absolute HTTPS URL with a valid host and no user information.",
    );
    if input.len() > 2048
        || input.contains('\\')
        || input
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(INVALID);
    }
    let authority = input
        .strip_prefix("https://")
        .ok_or(INVALID)?
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.starts_with("*.") || normalize_host_binding(authority).is_err() {
        return Err(INVALID);
    }
    Url::parse(input).map_err(|_| INVALID)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "CredentialRequestStatus", rename_all = "snake_case")]
pub enum Status {
    Pending,
    Fulfilled,
    Declined,
    Stale,
}

/// An SSE and storage record containing request and fulfillment metadata.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "CredentialRequest")]
pub struct Event {
    pub id: Uuid,
    pub bot: Uuid,
    pub status: Status,
    #[serde(flatten)]
    pub request: Request,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fulfillment: Option<FulfillmentMetadata>,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "persistence", rename_all = "snake_case")]
pub enum FulfillmentMetadata {
    Vault { name: String },
    Ephemeral,
}

/// Capture input has no serialization or Debug implementation.
#[derive(Deserialize)]
#[serde(
    tag = "decision",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Resolution {
    Save {
        persistence: Persistence,
        name: String,
        allowed_hosts: Vec<String>,
        fields: BTreeMap<String, SecretValue>,
    },
    Select {
        handle: String,
        revision: i64,
    },
    Decline,
}

/// Only the awaiting tool receives this projection of a successful fulfillment.
#[derive(Serialize)]
pub struct Fulfillment {
    pub handle: String,
    pub(crate) persistence: Persistence,
    pub(crate) allowed_hosts: Vec<String>,
    pub(crate) fields: BTreeMap<String, String>,
}

pub enum Admission {
    Invalid(RequestValidationError),
    Started,
    Busy,
    Declined,
    Stale,
}

pub enum Answer {
    Fulfilled(Fulfillment),
    Declined,
}
