//! Private SQLite storage and safe metadata reads for the Credential Vault.

mod capture;
mod cipher;
mod hosts;
mod key;
mod migration;
mod protection_error;
mod runtime_key;
mod tool_reads;

use std::collections::HashSet;
use std::fmt;

use anyhow::Result;
use chrono::Utc;
use rusqlite::{Connection, Row, Rows, Transaction, params};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(in crate::store) use self::cipher::FieldCipher;
pub(crate) use self::key::KeySource;
use self::key::KeyUse;
#[cfg(any(target_os = "macos", windows))]
pub(crate) use self::key::export_native_key;
pub(in crate::store) use self::migration::{
    encrypt_legacy_values, finish_legacy_wal_cleanup, load_legacy_cipher,
};
pub(crate) use self::protection_error::ProtectionError;
use self::runtime_key::RuntimeKey;
use crate::ephemeral_credentials::SecretValue;

pub(crate) use self::hosts::{AddressPolicy, normalize_host_binding};
pub(crate) use self::tool_reads::{References, ResolvedCredential, ResolvedField, SavedRevisions};
use super::Store;

/// Template used by the daemon to classify credential fields.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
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
    hosts
        .iter()
        .map(|host| normalize_host_binding(host).map_err(|_| WriteError::HostInvalid))
        .collect()
}

/// Safe metadata for a saved Vault Credential.
#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "VaultCredential", rename_all = "camelCase")]
pub(crate) struct Credential {
    handle: String,
    #[cfg_attr(test, specta(type = specta_typescript::Number))]
    revision: i64,
    #[serde(flatten)]
    metadata: Metadata,
    fields: Vec<Field>,
    created_at: String,
    updated_at: String,
    last_used_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "VaultCredentialMetadata", rename_all = "camelCase")]
struct Metadata {
    kind: CredentialKind,
    name: String,
    description: Option<String>,
    allowed_hosts: Vec<String>,
    require_approval_on_use: bool,
    allow_in_query: bool,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "VaultField", rename_all = "camelCase")]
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
    value: Option<Option<SecretValue>>,
}

fn field_value<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<SecretValue>>, D::Error> {
    // The template may depend on the saved credential. Treat all values as secret on receipt.
    let value = Option::<SecretValue>::deserialize(deserializer)?;
    Ok(Some(value.filter(|value| !value.expose().is_empty())))
}

/// A rejected Settings write or missing handle.
#[derive(Debug)]
pub(crate) enum WriteError {
    HostInvalid,
    HostsRequired,
    KindRequired,
    KindImmutable,
    NameRequired,
    FieldNameInvalid { index: usize },
    FieldNameDuplicate { index: usize },
    FieldRequired { name: &'static str },
    MetadataTooLarge,
    NotFound,
    StaleRevision,
}

impl WriteError {
    pub(crate) const fn message(&self) -> &'static str {
        match self {
            Self::HostInvalid => {
                "Enter an exact host or a single-label wildcard like *.example.com. HTTP bindings require a private or loopback destination."
            }
            Self::HostsRequired => {
                "API Token and Login credentials require at least one host binding."
            }
            Self::KindRequired => "Select a credential kind.",
            Self::KindImmutable => "The credential kind is fixed after creation.",
            Self::NameRequired => "Enter a credential name.",
            Self::FieldNameInvalid { .. } => {
                "Field names can contain lowercase letters, numbers, and underscores."
            }
            Self::FieldNameDuplicate { .. } => "Each field name must be unique.",
            Self::FieldRequired { .. } => "Enter the required template field.",
            Self::MetadataTooLarge => {
                "Shorten the credential metadata or public field values so the entry fits in a 24 KiB Vault list response."
            }
            Self::NotFound => "Vault Credential not found.",
            Self::StaleRevision => "This credential changed. Reopen it to load the latest version.",
        }
    }
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for WriteError {}

impl Input {
    fn apply(&self, metadata: &mut Metadata) -> Result<(), WriteError> {
        if self.kind.is_some_and(|kind| kind != metadata.kind) {
            return Err(WriteError::KindImmutable);
        }
        if let Some(name) = &self.name {
            metadata.name = name.trim().to_owned();
        }
        if metadata.name.is_empty() {
            return Err(WriteError::NameRequired);
        }
        if let Some(description) = &self.description {
            metadata.description.clone_from(description);
        }
        if let Some(hosts) = &self.allowed_hosts {
            metadata.allowed_hosts = normalize_allowed_hosts(hosts.clone())?;
        }
        if metadata.kind.requires_host_binding() && metadata.allowed_hosts.is_empty() {
            return Err(WriteError::HostsRequired);
        }
        if let Some(approval) = self.require_approval_on_use {
            metadata.require_approval_on_use = approval;
        }
        if let Some(query) = self.allow_in_query {
            metadata.allow_in_query = query;
        }
        let mut names = HashSet::new();
        for (index, field) in self.fields.iter().enumerate() {
            if !valid_field_name(&field.name) {
                return Err(WriteError::FieldNameInvalid { index });
            }
            if !names.insert(&field.name) {
                return Err(WriteError::FieldNameDuplicate { index });
            }
        }
        Ok(())
    }
}

pub(crate) fn valid_field_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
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
        self.0
            .run_with_vault_key(move |db, key| {
                let tx = db.connection.transaction()?;
                let saved = Self::create_in(&tx, key, &input)?;
                tx.commit()?;
                Ok(saved)
            })
            .await
    }

    /// Creates a credential within the caller's transaction. The caller owns commit.
    pub(super) fn create_in(
        tx: &Transaction<'_>,
        key: &RuntimeKey,
        input: &Input,
    ) -> Result<Credential> {
        let kind = input.kind.ok_or(WriteError::KindRequired)?;
        let mut metadata = Metadata {
            kind,
            name: String::new(),
            description: None,
            allowed_hosts: Vec::new(),
            require_approval_on_use: false,
            allow_in_query: false,
        };
        input.apply(&mut metadata)?;
        for &(name, _) in kind.required_fields() {
            if !input
                .fields
                .iter()
                .any(|field| field.name == name && matches!(field.value, Some(Some(_))))
            {
                return Err(WriteError::FieldRequired { name }.into());
            }
        }
        let handle = format!("vault:{}", Uuid::new_v4());
        tx.execute(
            "INSERT INTO vault_credentials (handle, revision, metadata, created_at, updated_at)
             VALUES (?1, 1, ?2, ?3, ?3)",
            params![
                handle,
                serde_json::to_string(&metadata)?,
                Utc::now().to_rfc3339()
            ],
        )?;
        write_fields(tx, key, &handle, kind, &input.fields)?;
        let saved = read(tx, &handle)?;
        saved.validate_bot_entry(None)?;
        Ok(saved)
    }

    /// Applies metadata changes and field mutations atomically.
    pub(crate) async fn update(&self, handle: String, input: Input) -> Result<Credential> {
        let commit = self.0.run_with_vault_key(move |db, key| {
            db.commit_expiring_approvals(|tx| {
                let mut previous = read(tx, &handle)?;
                if input.revision.is_some_and(|expected| expected != previous.revision) {
                    return Err(WriteError::StaleRevision.into());
                }
                let previous_size = previous.oversized_bot_entry_size()?;
                let metadata = &mut previous.metadata;
                input.apply(metadata)?;
                tx.execute(
                    "UPDATE vault_credentials SET revision = revision + 1, metadata = ?2, updated_at = ?3 WHERE handle = ?1",
                    params![handle, serde_json::to_string(metadata)?, Utc::now().to_rfc3339()],
                )?;
                write_fields(tx, key, &handle, metadata.kind, &input.fields)?;
                let saved = read(tx, &handle)?;
                saved.validate_bot_entry(previous_size)?;
                Ok(saved)
            })
        }).await?;
        if commit.expired_approvals {
            self.0.events_changed();
        }
        Ok(commit.output)
    }

    /// Clears stored secret values after confirmed key loss, without opening the key source.
    pub(crate) async fn clear_secret_values(&self) -> Result<()> {
        let commit = self
            .0
            .run(|db| {
                db.commit_expiring_approvals(|tx| {
                    tx.execute(
                        "UPDATE vault_credentials SET revision = revision + 1
                         WHERE handle IN (
                             SELECT handle FROM vault_fields WHERE secret_ciphertext IS NOT NULL
                         )",
                        [],
                    )?;
                    tx.execute(
                        "UPDATE vault_fields SET secret_ciphertext = NULL
                         WHERE secret_ciphertext IS NOT NULL",
                        [],
                    )?;
                    Ok(())
                })
            })
            .await?;
        if commit.expired_approvals {
            self.0.events_changed();
        }
        Ok(())
    }

    /// Deletes the credential and its fields from the vault.
    pub(crate) async fn delete(&self, handle: String) -> Result<()> {
        let commit = self
            .0
            .run_with_vault_key(move |db, key| {
                db.commit_expiring_approvals(|tx| {
                    authenticate_removal(tx, key, &handle, None)?;
                    if tx.execute("DELETE FROM vault_credentials WHERE handle = ?1", [&handle])?
                        == 0
                    {
                        return Err(WriteError::NotFound.into());
                    }
                    Ok(())
                })
            })
            .await?;
        if commit.expired_approvals {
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
        "SELECT name, label, secret, secret_ciphertext IS NOT NULL, public_value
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
    tx: &Transaction<'_>,
    key: &RuntimeKey,
    handle: &str,
    kind: CredentialKind,
    fields: &[FieldInput],
) -> Result<()> {
    // A batch can clear existing values and add new ones. Authenticate before either mutation.
    let cipher = fields
        .iter()
        .any(|field| kind.is_secret(&field.name) && matches!(field.value, Some(Some(_))))
        .then(|| {
            let cipher = key.cipher(KeyUse::FirstWrite)?;
            visit_secret_values(tx, || Ok(cipher), drop)?;
            Ok::<_, anyhow::Error>(cipher)
        })
        .transpose()?;
    let mut stmt = tx.prepare_cached(
        "INSERT INTO vault_fields (handle, name, label, secret, public_value, secret_ciphertext)
         VALUES (?1, ?2, coalesce(?3, ?2), ?4, ?5, ?6)
         ON CONFLICT(handle, name) DO UPDATE SET
            label = coalesce(?3, label),
            public_value = CASE WHEN ?7 THEN excluded.public_value ELSE public_value END,
            secret_ciphertext = CASE WHEN ?7 THEN excluded.secret_ciphertext ELSE secret_ciphertext END",
    )?;
    for field in fields {
        let secret = kind.is_secret(&field.name);
        let changed = field.value.is_some();
        let value = field
            .value
            .as_ref()
            .and_then(Option::as_ref)
            .map(SecretValue::expose);
        if secret && changed && value.is_none() && cipher.is_none() {
            authenticate_removal(tx, key, handle, Some(&field.name))?;
        }
        let (public_value, ciphertext) = match (secret, value) {
            (true, Some(value)) => {
                let cipher = cipher.expect("secret writes acquire a cipher");
                (None, Some(cipher.seal(handle, &field.name, value)?))
            }
            (true, None) => (None, None),
            (false, value) => (value, None),
        };
        stmt.execute(params![
            handle,
            field.name,
            field.label,
            secret,
            public_value,
            ciphertext,
            changed
        ])?;
    }
    Ok(())
}

fn authenticate_removal(
    tx: &Transaction<'_>,
    key: &RuntimeKey,
    handle: &str,
    name: Option<&str>,
) -> Result<()> {
    let mut fields = tx.prepare_cached(
        "SELECT handle, name, secret_ciphertext FROM vault_fields
         WHERE handle = ?1 AND (?2 IS NULL OR name = ?2) AND secret_ciphertext IS NOT NULL",
    )?;
    visit_secret_rows(
        fields.query(params![handle, name])?,
        || key.cipher(KeyUse::Existing),
        drop,
    )
}

fn visit_secret_values<'key>(
    db: &Connection,
    cipher: impl FnOnce() -> Result<&'key FieldCipher>,
    visit: impl FnMut(Zeroizing<String>),
) -> Result<()> {
    let mut fields = db.prepare_cached(
        "SELECT handle, name, secret_ciphertext FROM vault_fields WHERE secret_ciphertext IS NOT NULL",
    )?;
    visit_secret_rows(fields.query([])?, cipher, visit)
}

fn visit_secret_rows<'key>(
    mut rows: Rows<'_>,
    cipher: impl FnOnce() -> Result<&'key FieldCipher>,
    mut visit: impl FnMut(Zeroizing<String>),
) -> Result<()> {
    let Some(mut row) = rows.next()? else {
        return Ok(());
    };
    let cipher = cipher()?;
    loop {
        let handle_ref = row.get_ref(0)?;
        let name_ref = row.get_ref(1)?;
        let ciphertext_ref = row.get_ref(2)?;
        let ciphertext = ciphertext_ref
            .as_blob()
            .map_err(|_| ProtectionError::CiphertextUnreadable)?;
        visit(cipher.open(handle_ref.as_str()?, name_ref.as_str()?, ciphertext)?);
        match rows.next()? {
            Some(next) => row = next,
            None => return Ok(()),
        }
    }
}
