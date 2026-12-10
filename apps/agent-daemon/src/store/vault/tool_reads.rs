//! Metadata projection and in-process resolution for Vault tools.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use anyhow::Result;
use chrono::Utc;
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use std::sync::Arc;
use zeroize::Zeroizing;

use super::cipher::FieldCipher;
use super::{
    Credential, CredentialKind, Metadata, ProtectionError, VaultStore, WriteError, credential,
    visit_secret_values,
};
use crate::ephemeral_credentials::SecretValue;

const ENTRY_LIMIT: usize = 50;
const METADATA_LIMIT: usize = 24 * 1024;
const LIST_START: &str = "{\"credentials\":[";
const LIST_END: &str = "],\"truncated\":false}";
const TRUNCATED_END: &str = "],\"truncated\":true}";
const MAX_ENTRY_BYTES: usize = METADATA_LIMIT - LIST_START.len() - LIST_END.len();

pub(crate) type References = BTreeMap<String, BTreeSet<String>>;

/// Saved credential handles and revisions captured for one tool call.
pub(crate) type SavedRevisions = BTreeMap<String, i64>;

#[derive(Clone, Debug)]
pub(crate) enum ResolvedField {
    Secret(SecretValue),
    Ephemeral(SecretValue),
    Public(String),
}

impl ResolvedField {
    pub(crate) fn value(&self) -> &str {
        match self {
            Self::Secret(value) | Self::Ephemeral(value) => value.expose(),
            Self::Public(value) => value,
        }
    }

    pub(crate) fn secret(&self) -> Option<&str> {
        match self {
            Self::Secret(value) | Self::Ephemeral(value) => Some(value.expose()),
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BotEntry<'a> {
    handle: &'a str,
    name: &'a str,
    kind: CredentialKind,
    description: Option<&'a str>,
    allowed_hosts: &'a [String],
    require_approval_on_use: bool,
    last_used_at: Option<&'a str>,
    fields: Vec<BotField<'a>>,
}

#[derive(Default)]
struct JsonSize(usize);

impl io::Write for JsonSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Credential {
    fn bot_entry(&self) -> BotEntry<'_> {
        BotEntry {
            handle: &self.handle,
            name: &self.metadata.name,
            kind: self.metadata.kind,
            description: self.metadata.description.as_deref(),
            allowed_hosts: &self.metadata.allowed_hosts,
            require_approval_on_use: self.metadata.require_approval_on_use,
            last_used_at: self.last_used_at.as_deref(),
            fields: self
                .fields
                .iter()
                .map(|field| BotField {
                    name: &field.name,
                    label: &field.label,
                    secret: field.secret,
                    value: field.value.as_deref(),
                })
                .collect(),
        }
    }

    pub(super) fn oversized_bot_entry_size(&self) -> Result<Option<usize>> {
        let mut entry = self.bot_entry();
        // Reserve space for the timestamp added or replaced on dispatch.
        entry.last_used_at = Some("9999-12-31T23:59:59.999999999+00:00");
        let mut size = JsonSize::default();
        serde_json::to_writer(&mut size, &entry)?;
        // Exclude the one-byte difference between true and false from legacy growth checks.
        Ok((size.0 > MAX_ENTRY_BYTES)
            .then_some(size.0 + usize::from(entry.require_approval_on_use)))
    }

    pub(super) fn validate_bot_entry(&self, previous_size: Option<usize>) -> Result<()> {
        if self
            .oversized_bot_entry_size()?
            .is_some_and(|size| size > previous_size.unwrap_or_default())
        {
            return Err(WriteError::MetadataTooLarge.into());
        }
        Ok(())
    }
}

impl VaultStore {
    /// Read current secret patterns for in-process redaction of user-visible status text.
    pub(crate) async fn redaction_values(&self) -> Result<Vec<Zeroizing<String>>> {
        self.0
            .run(|db| {
                let mut values = Vec::new();
                drop(visit_secret_values(
                    &db.connection,
                    &db.vault_key,
                    |value| values.push(value),
                )?);
                Ok(values)
            })
            .await
    }

    /// Lists only model-visible metadata, bounded by entry count and encoded size.
    pub(crate) async fn list_for_bot(&self, filter: Option<String>) -> Result<String> {
        self.0
            .run(move |db| {
                let db = &db.connection;
                let mut stmt = db.prepare(
                    "SELECT handle, revision, metadata, created_at, updated_at, last_used_at
                 FROM vault_credentials ORDER BY created_at, handle",
                )?;
                let filter = filter
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_lowercase);
                let mut rows = stmt.query([])?;
                let mut output = String::from(LIST_START);
                let mut count = 0;
                let mut truncated = false;
                while let Some(row) = rows.next()? {
                    if let Some(filter) = &filter {
                        let metadata: Metadata = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
                        if !metadata.name.to_lowercase().contains(filter)
                            && !metadata
                                .description
                                .as_ref()
                                .is_some_and(|text| text.to_lowercase().contains(filter))
                        {
                            continue;
                        }
                    }
                    if count == ENTRY_LIMIT {
                        truncated = true;
                        break;
                    }
                    let saved = credential(db, row)?;
                    let entry = serde_json::to_string(&saved.bot_entry())?;
                    if entry.len() > MAX_ENTRY_BYTES {
                        truncated = true;
                        continue;
                    }
                    if output.len() + entry.len() + usize::from(count != 0) + LIST_END.len()
                        > METADATA_LIMIT
                    {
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
            })
            .await
    }

    /// Resolves every requested saved field from one SQLite snapshot.
    pub(crate) async fn resolve_saved(
        &self,
        references: References,
    ) -> Result<Option<BTreeMap<String, ResolvedCredential>>> {
        self.0.run(move |db| {
            let source = &db.vault_key;
            let db = db.connection.transaction()?;
            let mut resolved = BTreeMap::new();
            let mut cipher = None;
            let mut metadata = db.prepare_cached(
                "SELECT revision, metadata FROM vault_credentials WHERE handle = ?1",
            )?;
            let mut field = db.prepare_cached(
                "SELECT public_value, secret_ciphertext FROM vault_fields WHERE handle = ?1 AND name = ?2",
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
                    let mut rows = field.query(params![handle, name])?;
                    let Some(row) = rows.next()? else {
                        return Ok(None);
                    };
                    let value = if metadata.kind.is_secret(&name) {
                        let ciphertext = match row.get_ref(1)? {
                            ValueRef::Null => return Ok(None),
                            ValueRef::Blob(bytes) => bytes,
                            _ => return Err(ProtectionError::CiphertextUnreadable.into()),
                        };
                        let cipher = FieldCipher::existing(&mut cipher, source)?;
                        let plaintext = cipher.open(&handle, &name, ciphertext)?;
                        ResolvedField::Secret(SecretValue::from_zeroizing(plaintext))
                    } else {
                        let Some(value) = row.get::<_, Option<String>>(0)? else {
                            return Ok(None);
                        };
                        ResolvedField::Public(value)
                    };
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
        if !Self::mark_used_in_dispatch(&tx, revisions)? {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }

    /// Check and record saved revisions in the transaction that reserves an external effect.
    pub(crate) fn mark_used_in_dispatch(
        tx: &Transaction<'_>,
        revisions: &SavedRevisions,
    ) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let mut update = tx.prepare_cached(
            "UPDATE vault_credentials SET last_used_at = ?2 WHERE handle = ?1 AND revision = ?3",
        )?;
        for (handle, revision) in revisions {
            if update.execute(params![handle, now, revision])? == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
