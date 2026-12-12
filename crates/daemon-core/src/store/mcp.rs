//! Instance-wide MCP configuration, capability metadata and dispatch bindings.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::watch;
use uuid::Uuid;

use super::recovery::dispatch::{DispatchError, EffectPermit, Reservation};
use super::{ActiveExecution, Store, approvals};
use crate::approvals::Check;
use crate::ephemeral_credentials::SecretValue;
use crate::mcp::resources::Authorization;
use crate::mcp::{
    Authentication, Binding, Configuration, ConnectionMetadata, Definition, DirectoryEntry, Entry,
    Identity, Metadata, Permission, ReadReviews, Status, ToolSummary,
};

const COLUMNS: &str =
    "id, revision, connection_revision, configuration, metadata, credential IS NOT NULL";

const SUMMARY_COLUMNS: &str =
    "c.id, c.revision, c.connection_revision, c.configuration, d.summary, d.has_credential";
const SUMMARY_ROWS: &str = "FROM mcp_connections c JOIN mcp_directory d USING (id)";

fn row(raw: &rusqlite::Row<'_>) -> rusqlite::Result<(Vec<u8>, i64, i64, String, String, bool)> {
    Ok((
        raw.get(0)?,
        raw.get(1)?,
        raw.get(2)?,
        raw.get(3)?,
        raw.get(4)?,
        raw.get(5)?,
    ))
}

fn entry<M: serde::de::DeserializeOwned>(
    (id, revision, connection_revision, configuration, metadata, has_credential): (
        Vec<u8>,
        i64,
        i64,
        String,
        String,
        bool,
    ),
) -> Result<Entry<M>> {
    Ok(Entry {
        binding: Binding {
            connection: Uuid::from_slice(&id)?,
            connection_revision,
        },
        revision,
        configuration: serde_json::from_str(&configuration)?,
        metadata: serde_json::from_str(&metadata)?,
        has_credential,
    })
}

fn find(db: &Connection, id: Uuid) -> Result<Option<Entry>> {
    db.query_row(
        &format!("SELECT {COLUMNS} FROM mcp_connections WHERE id = ?1"),
        [id.as_bytes()],
        row,
    )
    .optional()?
    .map(entry)
    .transpose()
}

fn official_connections(db: &Connection, app: Uuid) -> Result<Vec<Entry>> {
    let mut query = db.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM mcp_connections
         WHERE json_extract(configuration, '$.officialApp') = ?1
         ORDER BY rowid"
    ))?;
    query
        .query_map([app.to_string()], row)?
        .map(|row| entry(row?))
        .collect()
}

fn read_credential(db: &Connection, id: Uuid) -> rusqlite::Result<Option<SecretValue>> {
    db.query_row(
        "SELECT credential FROM mcp_connections WHERE id = ?1",
        [id.as_bytes()],
        |row| Ok(row.get::<_, Option<String>>(0)?.map(SecretValue::from)),
    )
}

fn snapshot(db: &Connection, id: Uuid) -> Result<Option<(Entry, Option<SecretValue>)>> {
    let Some(entry) = find(db, id)? else {
        return Ok(None);
    };
    Ok(Some((entry, read_credential(db, id)?)))
}

pub(super) fn resource_can_resume(
    db: &Connection,
    connection: Uuid,
    scope_revision: i64,
    uri: &str,
) -> Result<bool> {
    Ok(
        snapshot(db, connection)?.is_some_and(|(entry, credential)| {
            Authorization::can_resume(&entry, credential, scope_revision, uri)
        }),
    )
}

pub(super) fn resource_authorized(db: &Connection, authorization: &Authorization) -> Result<bool> {
    Ok(snapshot(db, authorization.connection())?
        .is_some_and(|(entry, credential)| authorization.matches(&entry, credential)))
}

pub(super) fn migrate_directory(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE mcp_directory (
        id BLOB PRIMARY KEY NOT NULL REFERENCES mcp_connections(id) ON DELETE CASCADE,
        summary TEXT NOT NULL,
        has_credential INTEGER NOT NULL,
        authorization BLOB NOT NULL DEFAULT (randomblob(16)),
        tools TEXT
    )",
    )?;
    let mut query = tx.prepare(&format!("SELECT {COLUMNS} FROM mcp_connections"))?;
    for raw in query.query_map([], row)? {
        let entry = entry(raw?)?;
        reset_summary(tx, &entry)?;
        // Before v9 a resource subscription could rotate a grant without changing
        // either revision or the cached App Store details. Only a new discovery
        // can bind those tools to the current OAuth authorization.
        if entry.configuration.authentication == Authentication::OAuth {
            continue;
        }
        if entry.metadata.status == Status::Connected
            || (entry.metadata.status == Status::Unavailable && !entry.metadata.tools.is_empty())
        {
            index_tools(tx, &entry, &ReadReviews::default())?;
        }
    }
    Ok(())
}

// Never derive a scope from credentials. A fresh random value also prevents a
// previously indexed result from reappearing after a permission is restored.
fn reset_summary(tx: &Transaction<'_>, entry: &Entry) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO mcp_directory (id, summary, has_credential) VALUES (?1, ?2, ?3)",
        params![
            entry.binding.connection.as_bytes(),
            serde_json::to_string(&ConnectionMetadata::from(&entry.metadata))?,
            entry.has_credential
        ],
    )?;
    Ok(())
}

fn index_tools(tx: &Transaction<'_>, entry: &Entry, reviews: &ReadReviews) -> Result<()> {
    if entry.configuration.permission == Permission::Blocked {
        return Ok(());
    }
    let summaries = tool_summaries(
        &entry.configuration.endpoint,
        &entry.metadata.tools,
        reviews,
    )?;
    tx.execute(
        "UPDATE mcp_directory SET tools = ?2 WHERE id = ?1",
        params![entry.binding.connection.as_bytes(), summaries],
    )?;
    Ok(())
}

fn tool_summaries(endpoint: &str, tools: &[Definition], reviews: &ReadReviews) -> Result<String> {
    let summaries: Vec<_> = tools
        .iter()
        .map(|tool| ToolSummary {
            name: tool.name.clone(),
            description: tool.description.clone(),
            review: reviews.evidence(endpoint, tool).map(str::to_owned),
        })
        .collect();
    Ok(serde_json::to_string(&summaries)?)
}

fn write_entry(tx: &Transaction<'_>, entry: &Entry, credential: Option<&str>) -> Result<()> {
    let binding = entry.binding;
    tx.execute(
        "INSERT INTO mcp_connections (id, revision, connection_revision, configuration, metadata, credential)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET revision = excluded.revision,
            connection_revision = excluded.connection_revision, configuration = excluded.configuration,
            metadata = excluded.metadata,
                credential = CASE WHEN connection_revision = excluded.connection_revision
                                  THEN mcp_connections.credential ELSE excluded.credential END",
            params![binding.connection.as_bytes(), entry.revision, binding.connection_revision,
                serde_json::to_string(&entry.configuration)?, serde_json::to_string(&entry.metadata)?, credential],
        )?;
    reset_summary(tx, entry)
}

pub(crate) fn current_scope(
    db: &Connection,
    connection: Uuid,
    revision: i64,
    tool: &Definition,
) -> Result<bool> {
    Ok(find(db, connection)?.is_some_and(|entry| {
        entry.revision == revision
            && entry.metadata.status != Status::AuthorizationRequired
            && entry.metadata.tools.contains(tool)
    }))
}

/// Resolve a v3 binding to its same-account scope while preserving earlier account revisions.
pub(super) fn legacy_account_revision(db: &Connection, binding: Binding) -> Result<i64> {
    Ok(find(db, binding.connection)?
        .filter(|entry| {
            (entry.retry_scope_start()..=entry.binding.connection_revision)
                .contains(&binding.connection_revision)
        })
        .map_or(binding.connection_revision, |entry| {
            entry.retry_scope_start()
        }))
}

#[derive(Default)]
pub(super) struct IndexState {
    generation: u64,
    fresh: Option<(Uuid, tokio::time::Instant)>,
    changes: Option<watch::Sender<()>>,
    // Only the Store holds strong references. Removing a name revokes all
    // turn-local selections of that definition, even if it later reappears.
    visible: HashMap<String, Arc<()>>,
}

#[derive(Clone, Copy)]
pub(crate) struct DirectoryScope {
    pub(crate) generation: u64,
    pub(crate) authorization: Uuid,
    pub(crate) fresh: bool,
}

impl IndexState {
    fn selection(&mut self, tools: &[ToolSummary]) -> crate::mcp::search::SelectionScope {
        crate::mcp::search::SelectionScope {
            changes: self
                .changes
                .get_or_insert_with(|| watch::Sender::new(()))
                .subscribe(),
            tools: tools
                .iter()
                .map(|tool| {
                    let key = self.visible.entry(tool.name.clone()).or_default();
                    (tool.name.clone(), Arc::downgrade(key))
                })
                .collect(),
        }
    }

    fn changed(&mut self, previous: &[Definition], current: Option<&[Definition]>) {
        // Closing the channel rejects queued selections. An accepted result
        // only loses visibility when its own definition changes or disappears.
        self.changes = None;
        let Some(current) = current else {
            self.visible.clear();
            return;
        };
        if !self.visible.is_empty() {
            let by_name: HashMap<_, _> = current.iter().map(|tool| (&tool.name, tool)).collect();
            for old in previous {
                if by_name.get(&old.name) != Some(&old) {
                    self.visible.remove(&old.name);
                }
            }
        }
    }

    fn expires(&self, authorization: Uuid) -> Option<tokio::time::Instant> {
        let (scope, expiry) = self.fresh?;
        (scope == authorization && expiry > tokio::time::Instant::now()).then_some(expiry)
    }
}

pub(crate) enum Publication {
    Connected {
        tools: Vec<Definition>,
        reviews: ReadReviews,
        expires: Option<tokio::time::Instant>,
    },
    Unavailable,
    AuthorizationRequired,
    TokenRejected,
    // A transient refresh failure must not make the rejected token reusable.
    RefreshUnavailableAfterRejection,
}

pub(crate) enum Dispatch {
    Started(ActiveExecution, Option<Box<Reservation>>),
    Refused(DispatchError),
}

/// Changes to a grant are applied only while the authorization target is current.
pub(crate) enum GrantSave {
    Saved,
    Changed,
    DifferentIdentity,
}

fn active_device(db: &Connection, device: Uuid) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM paired_devices WHERE id = ?1 AND revoked_at IS NULL)",
        [device.as_bytes()],
        |row| row.get(0),
    )?)
}

impl Store {
    pub fn has_mcp_connections(&self) -> Result<bool> {
        crate::logging::agent_wait("has_mcp_connections", || {
            let db = self.db.checkout()?;
            Ok(db.connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM mcp_connections
                 WHERE json_extract(configuration, '$.authentication') != 'oauth'
                    OR json_type(configuration, '$.officialApp') = 'text')",
                [],
                |row| row.get(0),
            )?)
        })
    }

    pub(crate) async fn mcp_summaries(&self) -> Result<Vec<Entry<ConnectionMetadata>>> {
        self.run(|db| {
            let mut query = db.connection.prepare(&format!(
                "SELECT {SUMMARY_COLUMNS} {SUMMARY_ROWS} ORDER BY c.rowid"
            ))?;
            query.query_map([], row)?.map(|row| entry(row?)).collect()
        })
        .await
    }

    /// Read local account and tool summaries without fetching credentials or schemas.
    pub async fn mcp_directory(&self) -> Result<Vec<DirectoryEntry>> {
        self.mcp_directory_for(None).await
    }

    pub(crate) async fn mcp_directory_for(&self, id: Option<Uuid>) -> Result<Vec<DirectoryEntry>> {
        self.run(move |db| {
            let filter = if id.is_some() {
                "WHERE c.id = ?1"
            } else {
                "ORDER BY c.rowid"
            };
            let mut query = db.connection.prepare(&format!(
                "SELECT {SUMMARY_COLUMNS}, d.authorization, d.tools {SUMMARY_ROWS} {filter}"
            ))?;
            query
                .query_map(
                    rusqlite::params_from_iter(id.as_ref().map(Uuid::as_bytes)),
                    |raw| Ok((row(raw)?, raw.get(6)?, raw.get::<_, Option<String>>(7)?)),
                )?
                .map(|result| {
                    let (raw, authorization, tools) = result?;
                    let connection: Entry<ConnectionMetadata> = entry(raw)?;
                    let authorization = Uuid::from_bytes(authorization);
                    let expires = tools.as_ref().and_then(|_| {
                        db.mcp_indexes
                            .get(&connection.binding.connection)?
                            .expires(authorization)
                    });
                    let tools: Option<Vec<ToolSummary>> =
                        tools.as_deref().map(serde_json::from_str).transpose()?;
                    let selection = id
                        .zip(tools.as_deref())
                        .map(|(id, tools)| db.mcp_indexes.entry(id).or_default().selection(tools));
                    Ok(DirectoryEntry {
                        connection,
                        authorization,
                        fresh: expires.is_some(),
                        expires,
                        selection,
                        tools,
                    })
                })
                .collect()
        })
        .await
    }

    pub(crate) async fn list_mcp(&self) -> Result<Vec<Entry>> {
        self.run(|db| {
            let mut query = db.connection.prepare(&format!(
                "SELECT {COLUMNS} FROM mcp_connections ORDER BY rowid"
            ))?;
            query.query_map([], row)?.map(|row| entry(row?)).collect()
        })
        .await
    }

    pub(crate) async fn mcp_entry(&self, id: Uuid) -> Result<Option<Entry>> {
        self.run(move |db| find(&db.connection, id)).await
    }

    pub(crate) async fn official_mcp_connections(
        &self,
        app: Uuid,
    ) -> Result<(Vec<Entry>, Vec<Identity>)> {
        self.run(move |db| {
            let removed = find(&db.connection, app)?
                .map(|entry| entry.metadata.removed_identities)
                .unwrap_or_default();
            Ok((official_connections(&db.connection, app)?, removed))
        })
        .await
    }

    pub(crate) async fn official_mcp_app(
        &self,
        app: Uuid,
    ) -> Result<(Option<Permission>, Vec<Entry>)> {
        self.run(move |db| {
            let permission = find(&db.connection, app)?.map(|entry| entry.configuration.permission);
            Ok((permission, official_connections(&db.connection, app)?))
        })
        .await
    }

    pub(crate) async fn save_mcp_app_permissions(
        &self,
        default: Entry,
        permission: Permission,
    ) -> Result<()> {
        let notify = self
            .run(move |db| {
                let mut entry =
                    find(&db.connection, default.binding.connection)?.unwrap_or(default);
                if entry.configuration.permission == permission {
                    return Ok(false);
                }
                entry.configuration.permission = permission;
                entry.revision += 1;
                let commit = db.commit_expiring_approvals(|tx| {
                    write_entry(tx, &entry, None)?;
                    let accounts = tx.prepare(
                        "UPDATE mcp_directory SET tools = NULL, authorization = randomblob(16)
                         WHERE id IN (SELECT id FROM mcp_connections WHERE json_extract(configuration, '$.officialApp') = ?1)
                         RETURNING id",
                    )?.query_map([entry.binding.connection.to_string()], |row| row.get::<_, [u8; 16]>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    tx.execute(
                        "UPDATE mcp_connections SET revision = revision + 1,
                        configuration = json_set(configuration, '$.permission', json(?2))
                     WHERE json_extract(configuration, '$.officialApp') = ?1",
                        params![
                            entry.binding.connection.to_string(),
                            serde_json::to_string(&permission)?
                        ],
                    )?;
                    Ok(accounts)
                })?;
                for account in commit.output {
                    db.mcp_indexes.remove(&Uuid::from_bytes(account));
                }
                Ok(commit.expired_approvals)
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok(())
    }

    pub(crate) async fn mcp_snapshot(
        &self,
        id: Uuid,
    ) -> Result<Option<(Entry, Option<SecretValue>)>> {
        self.run(move |db| snapshot(&db.connection, id)).await
    }

    pub(crate) async fn mcp_resource_authorized(
        &self,
        authorization: Authorization,
    ) -> Result<bool> {
        self.run(move |db| resource_authorized(&db.connection, &authorization))
            .await
    }

    pub(crate) async fn reject_mcp_resource_token(
        &self,
        authorization: Authorization,
    ) -> Result<bool> {
        let (rejected, notify) = self
            .run(move |db| {
                let Some((mut entry, credential)) =
                    snapshot(&db.connection, authorization.connection())?
                else {
                    return Ok((false, false));
                };
                if !authorization.matches(&entry, credential)
                    || entry.configuration.authentication == Authentication::None
                {
                    return Ok((false, false));
                }
                entry.metadata.status = Status::AuthorizationRequired;
                entry.metadata.oauth_token_rejected =
                    entry.configuration.authentication == Authentication::OAuth;
                let commit = db.commit_expiring_approvals(|tx| write_entry(tx, &entry, None))?;
                db.mcp_indexes.remove(&entry.binding.connection);
                Ok((true, commit.expired_approvals))
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok(rejected)
    }

    pub(crate) async fn mcp_authorization_current(
        &self,
        app: Uuid,
        expected: Option<(Binding, i64)>,
        device: Uuid,
    ) -> Result<bool> {
        self.run(move |db| {
            if !active_device(&db.connection, device)? {
                return Ok(false);
            }
            match expected {
                Some((binding, revision)) => Ok(find(&db.connection, binding.connection)?
                    .is_some_and(|entry| {
                        entry.binding == binding
                            && entry.revision == revision
                            && entry.belongs_to(app)
                    })),
                None => Ok(official_connections(&db.connection, app)?.is_empty()),
            }
        })
        .await
    }

    pub(crate) async fn save_mcp_grant(
        &self,
        app: Uuid,
        mut entry: Entry,
        expected: Option<(Binding, i64)>,
        device: Uuid,
        credential: SecretValue,
        reviews: ReadReviews,
    ) -> Result<GrantSave> {
        let (result, notify) = self
            .run(move |db| {
                if !active_device(&db.connection, device)? {
                    return Ok((GrantSave::Changed, false));
                }
                if let Some((binding, revision)) = expected {
                    let Some(old) = find(&db.connection, binding.connection)?.filter(|old| {
                        old.binding == binding && old.revision == revision && old.belongs_to(app)
                    }) else {
                        return Ok((GrantSave::Changed, false));
                    };
                    let same_identity =
                        old.configuration.identity.as_ref().is_some_and(|previous| {
                            entry
                                .configuration
                                .identity
                                .as_ref()
                                .is_some_and(|identity| previous.same_as(identity))
                        });
                    if !same_identity {
                        return Ok((GrantSave::DifferentIdentity, false));
                    }
                    entry.binding = Binding {
                        connection: binding.connection,
                        connection_revision: binding.connection_revision + 1,
                    };
                    entry.revision = revision + 1;
                    entry.metadata.retry_scope_start = Some(old.retry_scope_start());
                } else if !official_connections(&db.connection, app)?.is_empty() {
                    return Ok((GrantSave::Changed, false));
                }
                if let Some(parent) = find(&db.connection, app)? {
                    entry.configuration.permission = parent.configuration.permission;
                }
                let commit = db.commit_expiring_approvals(|tx| {
                    write_entry(tx, &entry, Some(credential.expose()))?;
                    index_tools(tx, &entry, &reviews)
                })?;
                db.mcp_indexes.remove(&entry.binding.connection);
                Ok((GrantSave::Saved, commit.expired_approvals))
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok(result)
    }

    pub(crate) async fn rotate_mcp_grant(
        &self,
        binding: Binding,
        previous: SecretValue,
        replacement: SecretValue,
    ) -> Result<bool> {
        self.run(move |db| {
            let Some((mut entry, Some(credential))) = snapshot(&db.connection, binding.connection)?
                .filter(|(entry, _)| entry.binding == binding)
            else {
                return Ok(false);
            };
            if credential.expose() != previous.expose() {
                return Ok(false);
            }
            if entry.metadata.oauth_token_rejected {
                entry.metadata.oauth_token_rejected = false;
                entry.metadata.status = Status::NotConnected;
            }
            let tx = db.connection.transaction()?;
            tx.execute(
                "UPDATE mcp_connections SET credential = ?2, metadata = ?3 WHERE id = ?1",
                params![
                    binding.connection.as_bytes(),
                    replacement.expose(),
                    serde_json::to_string(&entry.metadata)?
                ],
            )?;
            reset_summary(&tx, &entry)?;
            tx.commit()?;
            db.mcp_indexes.remove(&binding.connection);
            Ok(true)
        })
        .await
    }

    pub(crate) async fn save_mcp(
        &self,
        id: Option<Uuid>,
        configuration: Configuration,
        credential: Option<SecretValue>,
    ) -> Result<Option<(Entry, Option<Binding>)>> {
        let (saved, notify) = self
            .run(move |db| {
                let previous = if let Some(id) = id {
                    let Some(entry) = find(&db.connection, id)?.filter(|entry| {
                        entry.configuration.authentication != Authentication::OAuth
                    }) else {
                        return Ok((None, false));
                    };
                    Some(entry)
                } else {
                    None
                };
                let connection = id.unwrap_or_else(Uuid::new_v4);
                let same_scope = previous.as_ref().filter(|entry| {
                    configuration.endpoint == entry.configuration.endpoint
                        && configuration.account == entry.configuration.account
                        && configuration.authentication == entry.configuration.authentication
                });
                let reconnect = same_scope.is_none() || credential.is_some();
                if !reconnect
                    && previous
                        .as_ref()
                        .is_some_and(|entry| configuration == entry.configuration)
                {
                    return Ok((previous.map(|entry| (entry, None)), false));
                }
                let revision = previous.as_ref().map_or(1, |entry| entry.revision + 1);
                let binding = Binding {
                    connection,
                    connection_revision: previous.as_ref().map_or(1, |entry| {
                        entry.binding.connection_revision + i64::from(reconnect)
                    }),
                };
                let old_transport = previous
                    .as_ref()
                    .filter(|_| reconnect)
                    .map(|entry| entry.binding);
                let replacement = credential.is_some();
                // A new token replaces transport and approvals while existing work keeps its scope.
                let retry_scope_start = same_scope.map(Entry::retry_scope_start);
                let (metadata, has_credential) = match previous.filter(|_| !reconnect) {
                    Some(entry) => (entry.metadata, entry.has_credential),
                    None => {
                        let mut metadata = Metadata::new(configuration.authentication, replacement);
                        metadata.retry_scope_start = retry_scope_start;
                        (metadata, replacement)
                    }
                };
                let entry = Entry {
                    binding,
                    revision,
                    configuration,
                    metadata,
                    has_credential,
                };
                let commit = db.commit_expiring_approvals(|tx| {
                    write_entry(tx, &entry, credential.as_ref().map(SecretValue::expose))
                })?;
                db.mcp_indexes.remove(&connection);
                Ok((Some((entry, old_transport)), commit.expired_approvals))
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok(saved)
    }

    pub(crate) async fn delete_mcp(&self, id: Uuid, app: Option<Entry>) -> Result<Option<Binding>> {
        let (deleted, notify) = self
            .run(move |db| {
                let Some(previous) = find(&db.connection, id)?.filter(|entry| match &app {
                    Some(app) => entry.belongs_to(app.binding.connection),
                    None => entry.configuration.authentication != Authentication::OAuth,
                }) else {
                    return Ok((None, false));
                };
                let commit = db.commit_expiring_approvals(|tx| {
                    if let Some(default) = app
                        && let Some(identity) = previous.configuration.identity
                    {
                        let mut parent = find(tx, default.binding.connection)?.unwrap_or(default);
                        if !parent.metadata.removed_identities.contains(&identity) {
                            parent.metadata.removed_identities.push(identity);
                            write_entry(tx, &parent, None)?;
                        }
                    }
                    tx.execute("DELETE FROM mcp_connections WHERE id = ?1", [id.as_bytes()])?;
                    Ok(())
                })?;
                db.mcp_indexes.remove(&id);
                Ok((Some(previous.binding), commit.expired_approvals))
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok(deleted)
    }

    pub(crate) async fn invalidate_mcp_tools(&self, id: Uuid, authorization: Uuid) -> Result<()> {
        self.run(move |db| {
            if db.connection.execute(
                "UPDATE mcp_directory SET tools = NULL WHERE id = ?1 AND authorization = ?2",
                params![id.as_bytes(), authorization.as_bytes()],
            )? != 0
            {
                let state = db.mcp_indexes.entry(id).or_default();
                state.changed(&[], None);
                state.generation += 1;
                state.fresh = None;
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn mcp_directory_scope(
        &self,
        binding: Binding,
        revision: i64,
    ) -> Result<Option<DirectoryScope>> {
        self.run(move |db| {
            Ok(db.connection.query_row(
                    "SELECT d.authorization, d.tools IS NOT NULL FROM mcp_connections c JOIN mcp_directory d USING (id)
                 WHERE c.id = ?1 AND c.connection_revision = ?2 AND c.revision = ?3",
                    params![
                        binding.connection.as_bytes(),
                        binding.connection_revision,
                        revision
                    ],
                    |row| {
                        let authorization = Uuid::from_bytes(row.get(0)?);
                        let indexed = row.get::<_, bool>(1)?;
                        let state = db.mcp_indexes.get(&binding.connection);
                        let generation = state.map_or(0, |state| state.generation);
                        let fresh = indexed && state.and_then(|state| state.expires(authorization)).is_some();
                        Ok(DirectoryScope { authorization, generation, fresh })
                    },
                ).optional()?)
        })
        .await
    }

    #[cfg(test)]
    pub(crate) async fn refresh_mcp(
        &self,
        binding: Binding,
        authorization: Uuid,
        tools: Vec<Definition>,
    ) -> Result<Option<Entry>> {
        self.publish_mcp(
            binding,
            authorization,
            None,
            Publication::Connected {
                tools,
                reviews: ReadReviews::default(),
                expires: None,
            },
        )
        .await
    }

    pub(crate) async fn publish_mcp(
        &self,
        binding: Binding,
        authorization: Uuid,
        generation: Option<u64>,
        publication: Publication,
    ) -> Result<Option<Entry>> {
        let (status, token_rejected, definitions, expires) = match publication {
            Publication::Connected {
                tools,
                reviews,
                expires,
            } => (Status::Connected, false, Some((tools, reviews)), expires),
            Publication::Unavailable => (Status::Unavailable, false, None, None),
            Publication::AuthorizationRequired => {
                (Status::AuthorizationRequired, false, None, None)
            }
            Publication::TokenRejected => (Status::AuthorizationRequired, true, None, None),
            Publication::RefreshUnavailableAfterRejection => {
                (Status::Unavailable, true, None, None)
            }
        };
        let (refreshed, notify) = self
            .run(move |db| {
                let Some(mut entry) = find(&db.connection, binding.connection)?
                    .filter(|entry| entry.binding == binding)
                else {
                    return Ok((None, false));
                };
                // A retained index may have missing or revoked evidence even when
                // the peer returns byte-for-byte identical definitions.
                let summaries = definitions.as_ref()
                    .filter(|_| entry.configuration.permission != Permission::Blocked)
                    .map(|(tools, reviews)| tool_summaries(&entry.configuration.endpoint, tools, reviews))
                    .transpose()?;
                // Failures are scoped too. A late rejection must not mark a new
                // credential unavailable or clear its directory.
                let Some(same_index) = db.connection.query_row(
                        "SELECT tools IS ?3 FROM mcp_directory WHERE id = ?1 AND authorization = ?2",
                        params![binding.connection.as_bytes(), authorization.as_bytes(), summaries],
                        |row| row.get::<_, bool>(0),
                    ).optional()? else {
                        return Ok((None, false));
                    };
                let state = db.mcp_indexes.entry(binding.connection).or_default();
                if generation.is_some_and(|expected| expected != state.generation) {
                    return Ok((None, false));
                }
                // Shortening a lease must invalidate queued read-only results via
                // the directory update hook, even when no definition changed.
                let shortened = state.expires(authorization).is_some_and(|old| {
                    expires.is_none_or(|expiry| expiry < old)
                });
                state.fresh = None;
                let fresh = expires.map(|expires| (authorization, expires));
                let unchanged = !shortened && definitions.as_ref().is_none_or(|(tools, _)| {
                    same_index && tools == &entry.metadata.tools
                });
                if entry.metadata.status == status
                    && entry.metadata.oauth_token_rejected == token_rejected
                    && unchanged
                {
                    state.fresh = fresh;
                    return Ok((Some(entry), false));
                }
                let current = definitions.as_ref().map(|(tools, _)| tools.as_slice());
                state.changed(&entry.metadata.tools, current);
                entry.metadata.status = status;
                entry.metadata.oauth_token_rejected = token_rejected;
                if let Some((tools, _)) = definitions {
                    entry.metadata.tools = tools;
                }
                let commit = db.commit_expiring_approvals(|tx| {
                    tx.execute(
                        "UPDATE mcp_connections SET metadata = ?2 WHERE id = ?1",
                        params![
                            binding.connection.as_bytes(),
                            serde_json::to_string(&entry.metadata)?
                        ],
                    )?;
                    if status == Status::AuthorizationRequired {
                        return reset_summary(tx, &entry);
                    }
                    tx.execute(
                        "UPDATE mcp_directory SET summary = ?2, tools = COALESCE(?3, tools) WHERE id = ?1",
                        params![binding.connection.as_bytes(), serde_json::to_string(&ConnectionMetadata::from(&entry.metadata))?, summaries],
                    )?;
                    Ok(())
                })?;
                db.mcp_indexes.entry(binding.connection).or_default().fresh = fresh;
                Ok((Some(entry), commit.expired_approvals))
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok(refreshed)
    }

    pub(crate) async fn start_mcp_call(
        &self,
        bot: Uuid,
        call: Uuid,
        effect: Option<EffectPermit>,
        revision: Option<i64>,
        check: Check,
    ) -> Result<Dispatch> {
        let store = self.clone();
        let runtime = tokio::runtime::Handle::current();
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            if approvals::stale_reason(&tx, revision, &check, true)?.is_some()
                || !super::events::bot_exists(&tx, bot)?
            {
                return Ok(Dispatch::Refused(DispatchError::Stale));
            }
            if let Some(effect) = &effect
                && let Err(error) = effect.reserve_in(&tx, call)?
            {
                return Ok(Dispatch::Refused(error));
            }
            let executing = ActiveExecution::admit(&db.active_executions);
            tx.commit()?;
            Ok(Dispatch::Started(
                executing,
                effect.map(|effect| Box::new(effect.committed(store, call, runtime))),
            ))
        })
        .await
    }
}
