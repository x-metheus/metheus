//! Private SQLite storage and safe metadata reads for the Credential Vault.

mod capture;
mod hosts;
mod tool_reads;

use std::collections::HashSet;
use std::fmt;

use anyhow::Result;
use chrono::Utc;
use rig_core::wire::Secret;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

pub(crate) use self::hosts::{allowed_ip, normalize_host_binding};
pub(crate) use self::tool_reads::{References, ResolvedCredential, ResolvedField, SavedRevisions};
use super::Store;
use super::approvals;

/// Template used by the daemon to classify credential fields.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CredentialKind {
    ApiToken,
    Login,
    Custom,
}

impl CredentialKind {
    /// Only explicitly public template fields may appear with their values in metadata.
    pub(crate) fn is_secret(self, name: &str) -> bool {
        !matches!(
            (self, name),
            (Self::ApiToken, "header_name" | "client_id") | (Self::Login, "username")
        )
    }

    /// API Token and Login Vault Credentials need an explicit host binding.
    pub(crate) fn requires_host_binding(self) -> bool {
        self != Self::Custom
    }

    pub(crate) fn required_fields(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::ApiToken => &[("token", "Token")],
            Self::Login => &[("username", "Username"), ("password", "Password")],
            Self::Custom => &[],
        }
    }
}

/// Canonicalizes bindings using one grammar for Vault Credentials and Credential Requests.
pub(crate) fn normalize_allowed_hosts(hosts: Vec<String>) -> Result<Vec<String>, WriteError> {
    hosts.iter().map(|host| {
        normalize_host_binding(host).map_err(|_| WriteError::Invalid(
            "invalid_vault_host",
            "Enter an exact host or a single-label wildcard like *.example.com. HTTP bindings require a private or loopback destination.",
        ))
    }).collect()
}

/// Safe metadata for a saved Vault Credential.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Credential {
    handle: String,
    revision: i64,
    #[serde(flatten)]
    metadata: Metadata,
    fields: Vec<Field>,
    created_at: String,
    updated_at: String,
    last_used_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    kind: CredentialKind,
    name: String,
    description: Option<String>,
    allowed_hosts: Vec<String>,
    require_approval_on_use: bool,
    allow_in_query: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Field {
    name: String,
    label: String,
    secret: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_value: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
}

/// Settings write with omitted properties preserved on update.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Input {
    kind: Option<CredentialKind>,
    name: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    description: Option<Option<String>>,
    allowed_hosts: Option<Vec<String>>,
    require_approval_on_use: Option<bool>,
    allow_in_query: Option<bool>,
    revision: Option<i64>,
    #[serde(default)]
    fields: Vec<FieldInput>,
}

fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldInput {
    name: String,
    label: Option<String>,
    #[serde(default, deserialize_with = "field_value")]
    value: Option<Option<Secret>>,
}

fn field_value<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<Secret>>, D::Error> {
    // The template may depend on the saved credential. Treat all values as secret on receipt.
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(Some(
        value.filter(|value| !value.is_empty()).map(Secret::from),
    ))
}

/// A rejected Settings write or missing handle.
#[derive(Debug)]
pub(crate) enum WriteError {
    Invalid(&'static str, &'static str),
    NotFound,
    StaleRevision,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(_, message) => f.write_str(message),
            Self::NotFound => f.write_str("Vault Credential not found"),
            Self::StaleRevision => {
                f.write_str("This credential changed. Reopen it to load the latest version.")
            }
        }
    }
}

impl std::error::Error for WriteError {}

impl Input {
    fn apply(&mut self, metadata: &mut Metadata) -> Result<(), WriteError> {
        if self.kind.is_some_and(|kind| kind != metadata.kind) {
            return Err(WriteError::Invalid(
                "invalid_vault_kind",
                "The credential kind is fixed after creation.",
            ));
        }
        if let Some(name) = self.name.take() {
            metadata.name = name.trim().to_owned();
        }
        if metadata.name.is_empty() {
            return Err(WriteError::Invalid(
                "invalid_vault_name",
                "Enter a credential name.",
            ));
        }
        if let Some(description) = self.description.take() {
            metadata.description = description;
        }
        if let Some(hosts) = self.allowed_hosts.take() {
            metadata.allowed_hosts = normalize_allowed_hosts(hosts)?;
        }
        if metadata.kind.requires_host_binding() && metadata.allowed_hosts.is_empty() {
            return Err(WriteError::Invalid(
                "vault_hosts_required",
                "API Token and Login credentials require at least one host binding.",
            ));
        }
        if let Some(approval) = self.require_approval_on_use {
            metadata.require_approval_on_use = approval;
        }
        if let Some(query) = self.allow_in_query {
            metadata.allow_in_query = query;
        }
        let mut names = HashSet::new();
        for field in &self.fields {
            if !valid_field_name(&field.name) {
                return Err(WriteError::Invalid(
                    "invalid_vault_field",
                    "Field names can contain lowercase letters, numbers, and underscores.",
                ));
            }
            if !names.insert(&field.name) {
                return Err(WriteError::Invalid(
                    "duplicate_vault_field",
                    "Each field name must be unique.",
                ));
            }
        }
        Ok(())
    }
}

pub(crate) fn valid_field_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS vault_credentials (
            handle TEXT PRIMARY KEY NOT NULL,
            revision INTEGER NOT NULL,
            metadata TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            last_used_at TEXT
        );
        CREATE TABLE IF NOT EXISTS vault_fields (
            handle TEXT NOT NULL REFERENCES vault_credentials(handle) ON DELETE CASCADE,
            name TEXT NOT NULL,
            label TEXT NOT NULL,
            secret INTEGER NOT NULL,
            public_value TEXT,
            secret_value TEXT,
            PRIMARY KEY (handle, name),
            CHECK ((secret = 0 AND secret_value IS NULL) OR (secret = 1 AND public_value IS NULL))
        );",
    )
}

/// Settings-facing operations for the Credential Vault in the daemon database.
#[derive(Clone)]
pub(crate) struct VaultStore(Store);

impl Store {
    pub(crate) fn vault(&self) -> VaultStore {
        VaultStore(self.clone())
    }
}

impl VaultStore {
    /// Lists saved credentials without reading secret values into memory.
    pub(crate) async fn list(&self) -> Result<Vec<Credential>> {
        self.0
            .run(|db| {
                let db = &db.connection;
                let mut stmt = db.prepare(
                    "SELECT handle, revision, metadata, created_at, updated_at, last_used_at
                 FROM vault_credentials ORDER BY created_at, handle",
                )?;
                let mut rows = stmt.query([])?;
                let mut credentials = Vec::new();
                while let Some(row) = rows.next()? {
                    credentials.push(credential(db, row)?);
                }
                Ok(credentials)
            })
            .await
    }

    /// Reads safe metadata and presence indicators for an opaque handle.
    pub(crate) async fn get(&self, handle: String) -> Result<Credential> {
        self.0.run(move |db| read(&db.connection, &handle)).await
    }

    /// Creates a credential with a stable handle and initial revision.
    pub(crate) async fn create(&self, input: Input) -> Result<Credential> {
        self.0.run(move |db| {
            let tx = db.connection.transaction()?;
            let saved = Self::create_in(&tx, input)?;
            tx.commit()?;
            Ok(saved)
        }).await
    }

    /// Creates a credential within the caller's transaction. The caller owns commit.
    pub(super) fn create_in(tx: &Transaction<'_>, mut input: Input) -> Result<Credential> {
        let kind = input.kind.ok_or(WriteError::Invalid(
            "invalid_vault_kind",
            "Select a credential kind.",
        ))?;
        let mut metadata = Metadata {
            kind,
            name: String::new(),
            description: None,
            allowed_hosts: Vec::new(),
            require_approval_on_use: false,
            allow_in_query: false,
        };
        input.apply(&mut metadata)?;
        if !kind.required_fields().iter().all(|(name, _)| {
            input
                .fields
                .iter()
                .any(|field| field.name == *name && matches!(field.value, Some(Some(_))))
        }) {
            return Err(WriteError::Invalid(
                "vault_fields_required",
                "Enter the required template fields.",
            )
            .into());
        }
        let handle = format!("vault:{}", Uuid::new_v4());
        tx.execute(
            "INSERT INTO vault_credentials (handle, revision, metadata, created_at, updated_at)
             VALUES (?1, 1, ?2, ?3, ?3)",
            params![handle, serde_json::to_string(&metadata)?, Utc::now().to_rfc3339()],
        )?;
        write_fields(tx, &handle, kind, input.fields)?;
        let saved = read(tx, &handle)?;
        saved.validate_bot_entry()?;
        Ok(saved)
    }

    /// Applies metadata changes and field mutations atomically.
    pub(crate) async fn update(&self, handle: String, mut input: Input) -> Result<Credential> {
        let (saved, expired) = self.0.run(move |db| {
            let tx = db.connection.transaction()?;
            let (revision, json): (i64, String) = tx.query_row(
                "SELECT revision, metadata FROM vault_credentials WHERE handle = ?1",
                [&handle], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?.ok_or(WriteError::NotFound)?;
            if input.revision.is_some_and(|expected| expected != revision) {
                return Err(WriteError::StaleRevision.into());
            }
            let mut metadata = serde_json::from_str::<Metadata>(&json)?;
            input.apply(&mut metadata)?;
            tx.execute(
                "UPDATE vault_credentials SET revision = revision + 1, metadata = ?2, updated_at = ?3 WHERE handle = ?1",
                params![handle, serde_json::to_string(&metadata)?, Utc::now().to_rfc3339()],
            )?;
            write_fields(&tx, &handle, metadata.kind, input.fields)?;
            let saved = read(&tx, &handle)?;
            saved.validate_bot_entry()?;
            let expired = approvals::expire_stale(&tx, &db.pending_approvals)?;
            tx.commit()?;
            let changed = !expired.is_empty();
            for id in expired {
                db.pending_approvals.remove(&id);
            }
            Ok((saved, changed))
        }).await?;
        if expired {
            self.0.events_changed();
        }
        Ok(saved)
    }

    /// Deletes the credential and its fields from the vault.
    pub(crate) async fn delete(&self, handle: String) -> Result<()> {
        let expired = self
            .0
            .run(move |db| {
                let tx = db.connection.transaction()?;
                if tx.execute("DELETE FROM vault_credentials WHERE handle = ?1", [&handle])? == 0 {
                    return Err(WriteError::NotFound.into());
                }
                let expired = approvals::expire_stale(&tx, &db.pending_approvals)?;
                tx.commit()?;
                let changed = !expired.is_empty();
                for id in expired {
                    db.pending_approvals.remove(&id);
                }
                Ok(changed)
            })
            .await?;
        if expired {
            self.0.events_changed();
        }
        Ok(())
    }
}

fn read(db: &Connection, handle: &str) -> Result<Credential> {
    let mut stmt = db.prepare_cached(
        "SELECT handle, revision, metadata, created_at, updated_at, last_used_at
         FROM vault_credentials WHERE handle = ?1",
    )?;
    let mut rows = stmt.query([handle])?;
    credential(db, rows.next()?.ok_or(WriteError::NotFound)?)
}

fn credential(db: &Connection, row: &Row<'_>) -> Result<Credential> {
    let handle: String = row.get(0)?;
    let mut stmt = db.prepare_cached(
        "SELECT name, label, secret, secret_value IS NOT NULL, public_value
         FROM vault_fields WHERE handle = ?1 ORDER BY name",
    )?;
    let fields = stmt
        .query_map([&handle], |row| {
            let secret: bool = row.get(2)?;
            Ok(Field {
                name: row.get(0)?,
                label: row.get(1)?,
                secret,
                has_value: if secret { Some(row.get(3)?) } else { None },
                value: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Credential {
        handle,
        revision: row.get(1)?,
        metadata: serde_json::from_str(row.get_ref(2)?.as_str()?)?,
        fields,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        last_used_at: row.get(5)?,
    })
}

fn write_fields(
    db: &Connection,
    handle: &str,
    kind: CredentialKind,
    fields: Vec<FieldInput>,
) -> Result<()> {
    let mut stmt = db.prepare_cached(
        "INSERT INTO vault_fields (handle, name, label, secret, public_value, secret_value)
         VALUES (?1, ?2, coalesce(?3, ?2), ?4, ?5, ?6)
         ON CONFLICT(handle, name) DO UPDATE SET
            label = coalesce(?3, label),
            public_value = CASE WHEN ?7 THEN excluded.public_value ELSE public_value END,
            secret_value = CASE WHEN ?7 THEN excluded.secret_value ELSE secret_value END",
    )?;
    for field in fields {
        let secret = kind.is_secret(&field.name);
        let changed = field.value.is_some();
        let value = field.value.flatten();
        let value = value.as_ref().map(Secret::expose);
        let (public_value, secret_value) = if secret { (None, value) } else { (value, None) };
        stmt.execute(params![
            handle,
            field.name,
            field.label,
            secret,
            public_value,
            secret_value,
            changed
        ])?;
    }
    Ok(())
}
