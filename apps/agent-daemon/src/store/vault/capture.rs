//! Transaction-scoped Vault operations for paired Conversation capture.

use std::collections::BTreeMap;

use anyhow::Result;
use rig_core::wire::Secret;
use rusqlite::Transaction;

use super::{Credential, FieldInput, Input, VaultStore, WriteError, normalize_allowed_hosts, read};
use crate::credential_requests::{Fulfillment, Persistence, Request};
use crate::ephemeral_credentials::SecretValue;

impl VaultStore {
    pub(in crate::store) fn save_capture(
        tx: &Transaction<'_>,
        request: &Request,
        name: String,
        allowed_hosts: Vec<String>,
        mut values: BTreeMap<String, SecretValue>,
    ) -> Result<(Fulfillment, String)> {
        if name.chars().count() > 120 {
            return Err(WriteError::Invalid(
                "invalid_vault_name",
                "Enter a credential name of up to 120 characters.",
            )
            .into());
        }
        request.validate_capture_fields(&values)?;
        let fields = request
            .fields
            .iter()
            .map(|field| FieldInput {
                name: field.name.clone(),
                label: Some(field.label.clone()),
                value: values
                    .remove(&field.name)
                    .map(|value| Some(Secret::from(value.expose()))),
            })
            .collect();
        let saved = Self::create_in(
            tx,
            Input {
                kind: Some(request.kind),
                name: Some(name),
                description: None,
                allowed_hosts: Some(allowed_hosts),
                require_approval_on_use: None,
                allow_in_query: None,
                revision: None,
                fields,
            },
        )?;
        Ok(fulfillment(saved, request))
    }

    pub(in crate::store) fn select_capture(
        tx: &Transaction<'_>,
        request: &Request,
        handle: &str,
        revision: i64,
    ) -> Result<(Fulfillment, String)> {
        let saved = read(tx, handle)?;
        if saved.revision != revision {
            return Err(WriteError::StaleRevision.into());
        }
        let metadata = &saved.metadata;
        if metadata.kind != request.kind
            || !request.fields.iter().all(|requested| {
                saved.fields.iter().any(|field| {
                    field.name == requested.name
                        && if field.secret {
                            field.has_value == Some(true)
                        } else {
                            field.value.is_some()
                        }
                })
            })
        {
            return Err(WriteError::Invalid(
                "incompatible_vault_credential",
                "Select a saved credential of the requested kind with all requested fields filled.",
            )
            .into());
        }
        if (metadata.kind.requires_host_binding() && metadata.allowed_hosts.is_empty())
            || normalize_allowed_hosts(metadata.allowed_hosts.clone())? != metadata.allowed_hosts
        {
            return Err(WriteError::Invalid(
                "incompatible_vault_bindings",
                "Update the saved credential's host bindings in Settings before selecting it.",
            )
            .into());
        }
        Ok(fulfillment(saved, request))
    }
}

fn fulfillment(saved: Credential, request: &Request) -> (Fulfillment, String) {
    let fields = saved
        .fields
        .into_iter()
        .filter_map(|field| {
            if field.secret
                || request.kind.is_secret(&field.name)
                || !request
                    .fields
                    .iter()
                    .any(|requested| requested.name == field.name)
            {
                return None;
            }
            field.value.map(|value| (field.name, value))
        })
        .collect();
    (
        Fulfillment {
            handle: saved.handle,
            persistence: Persistence::Vault,
            allowed_hosts: saved.metadata.allowed_hosts,
            fields,
        },
        saved.metadata.name,
    )
}
