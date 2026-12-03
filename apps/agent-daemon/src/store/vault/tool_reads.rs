//! Metadata projection and in-process resolution for Vault tools.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use chrono::Utc;
use rig_core::wire::Secret;
use rusqlite::Connection;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use std::sync::Arc;

use super::{CredentialKind, Metadata, VaultStore, credential};

const ENTRY_LIMIT: usize = 50;
const METADATA_LIMIT: usize = 24 * 1024;
const LIST_END: &str = "],\"truncated\":false}";
const TRUNCATED_END: &str = "],\"truncated\":true}";

pub(crate) type References = BTreeMap<String, BTreeSet<String>>;

/// Saved credential handles and revisions captured for one tool call.
pub(crate) type SavedRevisions = BTreeMap<String, i64>;

#[derive(Clone, Debug)]
pub(crate) enum ResolvedField {
    Secret(Secret),
    Ephemeral(crate::ephemeral_credentials::SecretValue),
    Public(String),
}

impl ResolvedField {
    pub(crate) fn value(&self) -> &str {
        match self {
            Self::Secret(value) => value.expose(),
            Self::Ephemeral(value) => value.expose(),
            Self::Public(value) => value,
        }
    }

    pub(crate) fn secret(&self) -> Option<&str> {
        match self {
            Self::Secret(value) => Some(value.expose()),
            Self::Ephemeral(value) => Some(value.expose()),
            Self::Public(_) => None,
        }
    }
}

pub(crate) struct ResolvedCredential {
    pub(crate) name: String,
    pub(crate) revision: Option<i64>,
    pub(crate) allowed_hosts: Vec<String>,
    pub(crate) allow_in_query: bool,
    pub(crate) require_approval_on_use: bool,
    pub(crate) header_name: Option<String>,
    pub(crate) fields: BTreeMap<String, ResolvedField>,
}

#[derive(Serialize)]
struct BotField<'a> {
    name: &'a str,
    label: &'a str,
    secret: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a str>,
}

impl VaultStore {
    /// Lists only model-visible metadata, bounded by entry count and encoded size.
    pub(crate) async fn list_for_bot(&self, filter: Option<String>) -> Result<String> {
        self.0.run(move |db| {
            let db = &db.connection;
            let mut stmt = db.prepare(
                "SELECT handle, revision, metadata, created_at, updated_at, last_used_at
                 FROM vault_credentials ORDER BY created_at, handle",
            )?;
            let filter = filter.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_lowercase);
            let mut rows = stmt.query([])?;
            let mut output = String::from("{\"credentials\":[");
            let mut count = 0;
            let mut truncated = false;
            while let Some(row) = rows.next()? {
                if let Some(filter) = &filter {
                    let metadata: Metadata = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
                    if !metadata.name.to_lowercase().contains(filter)
                        && !metadata.description.as_ref().is_some_and(|text| text.to_lowercase().contains(filter))
                    {
                        continue;
                    }
                }
                if count == ENTRY_LIMIT {
                    truncated = true;
                    break;
                }
                let saved = credential(db, row)?;
                let fields: Vec<_> = saved.fields.iter().map(|field| BotField {
                    name: &field.name,
                    label: &field.label,
                    secret: field.secret,
                    value: field.value.as_deref(),
                }).collect();
                let entry = serde_json::json!({
                    "handle": saved.handle, "name": saved.metadata.name, "kind": saved.metadata.kind,
                    "description": saved.metadata.description, "allowedHosts": saved.metadata.allowed_hosts,
                    "requireApprovalOnUse": saved.metadata.require_approval_on_use,
                    "lastUsedAt": saved.last_used_at, "fields": fields,
                }).to_string();
                if output.len() + entry.len() + 1 + LIST_END.len() > METADATA_LIMIT {
                    truncated = true;
                    break;
                }
                if count != 0 {
                    output.push(',');
                }
                output.push_str(&entry);
                count += 1;
            }
            output.push_str(if truncated { TRUNCATED_END } else { LIST_END });
            Ok(output)
        }).await
    }

    /// Resolves every requested saved field from one SQLite snapshot.
    pub(crate) async fn resolve_saved(
        &self,
        references: References,
    ) -> Result<Option<BTreeMap<String, ResolvedCredential>>> {
        self.0.run(move |db| {
            let db = db.connection.transaction()?;
            let mut resolved = BTreeMap::new();
            let mut metadata = db.prepare_cached(
                "SELECT revision, metadata FROM vault_credentials WHERE handle = ?1",
            )?;
            let mut field = db.prepare_cached(
                "SELECT public_value, secret_value FROM vault_fields WHERE handle = ?1 AND name = ?2",
            )?;
            for (handle, names) in references {
                let Some((revision, json)) = metadata.query_row([&handle], |row| {
                    Ok((row.get(0)?, row.get::<_, String>(1)?))
                }).optional()? else {
                    return Ok(None);
                };
                let metadata: Metadata = serde_json::from_str(&json)?;
                let header_name = if metadata.kind == CredentialKind::ApiToken {
                    db.query_row(
                        "SELECT public_value FROM vault_fields WHERE handle = ?1 AND name = 'header_name'",
                        [&handle], |row| row.get(0),
                    ).optional()?.flatten()
                } else {
                    None
                };
                let mut fields = BTreeMap::new();
                for name in names {
                    let secret = metadata.kind.is_secret(&name);
                    let value = field.query_row(params![handle, name], |row| {
                        row.get::<_, Option<String>>(usize::from(secret))
                    }).optional()?.flatten();
                    let Some(value) = value else {
                        return Ok(None);
                    };
                    let value = if secret { ResolvedField::Secret(Secret::from(value)) } else { ResolvedField::Public(value) };
                    fields.insert(name, value);
                }
                resolved.insert(handle, ResolvedCredential {
                    name: metadata.name,
                    revision: Some(revision),
                    allowed_hosts: metadata.allowed_hosts,
                    allow_in_query: metadata.allow_in_query,
                    require_approval_on_use: metadata.require_approval_on_use,
                    header_name,
                    fields,
                });
            }
            Ok(Some(resolved))
        }).await
    }

    /// Checks captured revisions against committed state, also usable inside an approval check.
    pub(crate) fn saved_revisions_current(
        db: &Connection,
        revisions: &SavedRevisions,
    ) -> Result<bool> {
        let mut lookup =
            db.prepare_cached("SELECT revision FROM vault_credentials WHERE handle = ?1")?;
        for (handle, &revision) in revisions {
            let current = lookup
                .query_row([handle], |row| row.get::<_, i64>(0))
                .optional()?;
            if current != Some(revision) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Records use immediately before first dispatch if every saved revision still matches.
    pub(crate) async fn mark_used(&self, revisions: Arc<SavedRevisions>) -> Result<bool> {
        self.0
            .with_connection(move |db| Self::mark_used_in(db, &revisions))
            .await
    }

    pub(crate) fn mark_used_in(db: &mut Connection, revisions: &SavedRevisions) -> Result<bool> {
        let tx = db.transaction()?;
        let now = Utc::now().to_rfc3339();
        {
            let mut update = tx.prepare_cached(
                "UPDATE vault_credentials SET last_used_at = ?2 WHERE handle = ?1 AND revision = ?3",
            )?;
            for (handle, revision) in revisions {
                if update.execute(params![handle, now, revision])? == 0 {
                    return Ok(false);
                }
            }
        }
        tx.commit()?;
        Ok(true)
    }
}
