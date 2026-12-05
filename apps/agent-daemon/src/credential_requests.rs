//! Metadata and write-only resolution for Conversation Credential Requests.

use std::collections::{BTreeMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::ephemeral_credentials::SecretValue;
use crate::store::vault::{
    CredentialKind, WriteError, normalize_allowed_hosts, normalize_host_binding, valid_field_name,
};

pub(crate) const EVENT: &str = "credential_request";
pub(crate) const TOOL: &str = "request_credential";
const MAX_FIELDS: usize = 8;
const LABEL_LIMIT: usize = 120;

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Persistence {
    Vault,
    Ephemeral,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) kind: CredentialKind,
    pub(crate) persistence: Persistence,
    pub(crate) label: String,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(
        rename(serialize = "suggestedName"),
        alias = "suggestedName",
        skip_serializing_if = "Option::is_none"
    )]
    suggested_name: Option<String>,
    #[serde(rename(serialize = "allowedHosts"), alias = "allowedHosts", default)]
    allowed_hosts: Vec<String>,
    pub(crate) fields: Vec<Field>,
    #[schemars(skip)]
    #[serde(rename = "vaultOnly", default, skip_serializing_if = "Option::is_none")]
    vault_only: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Field {
    pub(crate) name: String,
    pub(crate) label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    placeholder: Option<String>,
    secret: Option<bool>,
}

impl Request {
    /// Classify fields and canonicalize the metadata before opening a card.
    pub(crate) fn validate(mut self) -> Result<Self, WriteError> {
        if self.label.trim().is_empty()
            || self.label.chars().count() > LABEL_LIMIT
            || self.reason.trim().is_empty()
            || self.reason.chars().count() > 400
            || self
                .suggested_name
                .as_ref()
                .is_some_and(|name| name.chars().count() > LABEL_LIMIT)
        {
            return Err(WriteError::Invalid(
                "invalid_credential_request_text",
                "Provide a label up to 120 characters, a reason up to 400, and an optional suggested name up to 120.",
            ));
        }
        self.allowed_hosts = normalize_allowed_hosts(self.allowed_hosts)?;
        if let Some(url) = &mut self.url {
            *url = https_url(url)?.into();
        }
        let mut names = HashSet::new();
        for field in &mut self.fields {
            if !valid_field_name(&field.name) || !names.insert(field.name.as_str()) {
                return Err(WriteError::Invalid(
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
                return Err(WriteError::Invalid(
                    "invalid_credential_request_field_text",
                    "Field labels and placeholders can have up to 120 characters.",
                ));
            }
            if field.secret == Some(false)
                && matches!(
                    (self.kind, field.name.as_str()),
                    (CredentialKind::ApiToken, "token")
                        | (CredentialKind::Login, "password" | "totp_secret")
                )
            {
                return Err(WriteError::Invalid(
                    "invalid_credential_request_visibility",
                    "This template field must be secret.",
                ));
            }
            field.secret = Some(self.kind.is_secret(&field.name));
        }
        let missing: Vec<_> = self
            .kind
            .required_fields()
            .iter()
            .filter(|(name, _)| !names.contains(name))
            .map(|&(name, label)| Field {
                name: name.to_owned(),
                label: label.to_owned(),
                placeholder: None,
                secret: Some(self.kind.is_secret(name)),
            })
            .collect();
        if self.fields.len() + missing.len() > MAX_FIELDS {
            return Err(WriteError::Invalid(
                "invalid_credential_request_field_count",
                "Request at most eight fields, including required template fields.",
            ));
        }
        self.fields.extend(missing);
        self.vault_only = None;
        Ok(self)
    }

    pub(crate) fn limit_to_vault(&mut self) {
        self.persistence = Persistence::Vault;
        self.vault_only = Some(true);
    }

    pub(crate) fn validate_capture_fields(
        &self,
        values: &BTreeMap<String, SecretValue>,
    ) -> Result<(), WriteError> {
        if self.fields.iter().any(|field| {
            values
                .get(&field.name)
                .is_none_or(|value| value.expose().is_empty())
        }) {
            return Err(WriteError::Invalid(
                "credential_request_fields_required",
                "Enter a value for each requested field.",
            ));
        }
        if values.len() != self.fields.len() {
            return Err(WriteError::Invalid(
                "unexpected_credential_request_fields",
                "Submit only the requested fields.",
            ));
        }
        Ok(())
    }
}

fn https_url(input: &str) -> Result<Url, WriteError> {
    const INVALID: WriteError = WriteError::Invalid(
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
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Pending,
    Fulfilled,
    Declined,
    Stale,
}

/// An SSE and storage record containing request and fulfillment metadata.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Event {
    pub(crate) id: Uuid,
    pub(crate) bot: Uuid,
    pub(crate) status: Status,
    #[serde(flatten)]
    pub(crate) request: Request,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fulfillment: Option<FulfillmentMetadata>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "persistence", rename_all = "snake_case")]
pub(crate) enum FulfillmentMetadata {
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
pub(crate) enum Resolution {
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
pub(crate) struct Fulfillment {
    pub(crate) handle: String,
    pub(crate) persistence: Persistence,
    pub(crate) allowed_hosts: Vec<String>,
    pub(crate) fields: BTreeMap<String, String>,
}

pub(crate) enum Admission {
    Started,
    Busy,
    Declined,
    Stale,
}

pub(crate) enum Answer {
    Fulfilled(Fulfillment),
    Declined,
}
