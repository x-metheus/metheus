//! Instance-wide MCP configuration, capability metadata and dispatch bindings.

use anyhow::Result;
use rig_core::wire::Secret;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{Database, Store, ToolDestination, ToolInput, ToolProgress, approvals, tools};
use crate::approvals::Check;
use crate::mcp::resources::Authorization;
use crate::mcp::{
    Authentication, Binding, Configuration, Definition, Entry, Identity, Metadata, Permission,
    Status,
};

const COLUMNS: &str =
    "id, revision, connection_revision, configuration, metadata, credential IS NOT NULL";

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS mcp_connections (
            id BLOB PRIMARY KEY NOT NULL,
            revision INTEGER NOT NULL,
            connection_revision INTEGER NOT NULL,
            configuration TEXT NOT NULL,
            metadata TEXT NOT NULL,
            credential TEXT
        );",
    )
}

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

fn entry(
    (id, revision, connection_revision, configuration, metadata, has_credential): (
        Vec<u8>,
        i64,
        i64,
        String,
        String,
        bool,
    ),
) -> Result<Entry> {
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

fn read_credential(db: &Connection, id: Uuid) -> rusqlite::Result<Option<Secret>> {
    db.query_row(
        "SELECT credential FROM mcp_connections WHERE id = ?1",
        [id.as_bytes()],
        |row| Ok(row.get::<_, Option<String>>(0)?.map(Secret::from)),
    )
}

fn snapshot(db: &Connection, id: Uuid) -> Result<Option<(Entry, Option<Secret>)>> {
    let Some(entry) = find(db, id)? else {
        return Ok(None);
    };
    Ok(Some((entry, read_credential(db, id)?)))
}

pub(super) fn resource_authorized(db: &Connection, authorization: &Authorization) -> Result<bool> {
    Ok(snapshot(db, authorization.connection())?
        .is_some_and(|(entry, credential)| authorization.matches(&entry, credential)))
}

fn commit_scopes(
    db: &mut Database,
    tx: impl FnOnce(&Transaction<'_>) -> Result<()>,
) -> Result<bool> {
    let transaction = db.connection.transaction()?;
    tx(&transaction)?;
    let expired = approvals::expire_stale(&transaction, &db.pending_approvals)?;
    transaction.commit()?;
    let changed = !expired.is_empty();
    for id in expired {
        db.pending_approvals.remove(&id);
    }
    Ok(changed)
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
    Ok(())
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

fn retry_required(
    db: &Connection,
    binding: Binding,
    retry_scope_start: i64,
    name: &str,
    arguments: &Map<String, Value>,
    excluding: Option<Uuid>,
) -> Result<bool> {
    let mut query = db.prepare_cached(
        "SELECT input FROM tool_retry_inputs JOIN conversation_timeline t USING (position)
         WHERE json_extract(input, '$.destination.Mcp.connection') = ?1
           AND json_extract(input, '$.destination.Mcp.connection_revision') BETWEEN ?4 AND ?2
           AND (?3 IS NULL OR t.item_id != ?3)",
    )?;
    let mut rows = query.query(params![
        binding.connection.to_string(),
        binding.connection_revision,
        excluding.map(|call| call.to_string()),
        retry_scope_start,
    ])?;
    while let Some(row) = rows.next()? {
        let input: String = row.get(0)?;
        if let tools::RetryInput::Tool(input) = serde_json::from_str(&input)?
            && input.function.arguments.get("tool").and_then(Value::as_str) == Some(name)
            && input
                .function
                .arguments
                .get("arguments")
                .and_then(Value::as_object)
                == Some(arguments)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) enum Dispatch {
    Started,
    Stale,
    RetryRequired,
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
    pub(crate) async fn record_mcp_refusal(
        &self,
        bot: Uuid,
        name: String,
        reason: &'static str,
    ) -> Result<()> {
        self.run(move |db| {
            let event = ToolProgress {
                id: Uuid::new_v4(),
                name,
                status: super::ToolStatus::Failed,
                device: None,
                reason: Some(reason.to_owned()),
                retry: None,
                retry_of: None,
                subagent: false,
                credential_recovery: false,
            };
            let tx = db.connection.transaction()?;
            tools::append_progress(&tx, bot, &event)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
        self.events_changed();
        Ok(())
    }

    pub(crate) fn has_mcp_connections(&self) -> Result<bool> {
        crate::logging::agent_wait("has_mcp_connections", || {
            let db = self.0.lock().expect("SQLite connection lock poisoned");
            Ok(db.connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM mcp_connections
                 WHERE json_extract(configuration, '$.authentication') NOT IN ('oauth', 'o_auth')
                    OR json_type(configuration, '$.officialApp') = 'text')",
                [],
                |row| row.get(0),
            )?)
        })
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
        let notify = self.run(move |db| {
            let mut entry = find(&db.connection, default.binding.connection)?.unwrap_or(default);
            if entry.configuration.permission == permission {
                return Ok(false);
            }
            entry.configuration.permission = permission;
            entry.revision += 1;
            commit_scopes(db, |tx| {
                write_entry(tx, &entry, None)?;
                tx.execute(
                    "UPDATE mcp_connections SET revision = revision + 1,
                        configuration = json_set(configuration, '$.permission', json(?2))
                     WHERE json_extract(configuration, '$.officialApp') = ?1",
                    params![entry.binding.connection.to_string(), serde_json::to_string(&permission)?],
                )?;
                Ok(())
            })
        }).await?;
        if notify {
            self.events_changed();
        }
        Ok(())
    }

    pub(crate) async fn mcp_snapshot(&self, id: Uuid) -> Result<Option<(Entry, Option<Secret>)>> {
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
                let notify = commit_scopes(db, |tx| write_entry(tx, &entry, None))?;
                Ok((true, notify))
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
        credential: Secret,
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
                let notify =
                    commit_scopes(db, |tx| write_entry(tx, &entry, Some(credential.expose())))?;
                Ok((GrantSave::Saved, notify))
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
        previous: Secret,
        replacement: Secret,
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
            db.connection.execute(
                "UPDATE mcp_connections SET credential = ?2, metadata = ?3 WHERE id = ?1",
                params![
                    binding.connection.as_bytes(),
                    replacement.expose(),
                    serde_json::to_string(&entry.metadata)?
                ],
            )?;
            Ok(true)
        })
        .await
    }

    pub(crate) async fn save_mcp(
        &self,
        id: Option<Uuid>,
        configuration: Configuration,
        credential: Option<Secret>,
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
                let notify = commit_scopes(db, |tx| {
                    write_entry(tx, &entry, credential.as_ref().map(Secret::expose))
                })?;
                Ok((Some((entry, old_transport)), notify))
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
                let notify = commit_scopes(db, |tx| {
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
                Ok((Some(previous.binding), notify))
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok(deleted)
    }

    pub(crate) async fn refresh_mcp(
        &self,
        binding: Binding,
        status: Status,
        definitions: Option<Vec<Definition>>,
        token_rejected: bool,
    ) -> Result<Option<Entry>> {
        let (refreshed, notify) = self
            .run(move |db| {
                let Some(mut entry) = find(&db.connection, binding.connection)?
                    .filter(|entry| entry.binding == binding)
                else {
                    return Ok((None, false));
                };
                if entry.metadata.status == status
                    && entry.metadata.oauth_token_rejected == token_rejected
                    && definitions
                        .as_ref()
                        .is_none_or(|tools| tools == &entry.metadata.tools)
                {
                    return Ok((Some(entry), false));
                }
                entry.metadata.status = status;
                entry.metadata.oauth_token_rejected = token_rejected;
                if let Some(tools) = definitions {
                    entry.metadata.tools = tools;
                }
                let notify = commit_scopes(db, |tx| {
                    tx.execute(
                        "UPDATE mcp_connections SET metadata = ?2 WHERE id = ?1",
                        params![
                            binding.connection.as_bytes(),
                            serde_json::to_string(&entry.metadata)?
                        ],
                    )?;
                    Ok(())
                })?;
                Ok((Some(entry), notify))
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok(refreshed)
    }

    pub(crate) async fn mcp_retry_required(
        &self,
        binding: Binding,
        retry_scope_start: i64,
        name: String,
        arguments: Map<String, Value>,
    ) -> Result<bool> {
        self.run(move |db| {
            retry_required(
                &db.connection,
                binding,
                retry_scope_start,
                &name,
                &arguments,
                None,
            )
        })
        .await
    }

    pub(crate) async fn start_mcp_call(
        &self,
        bot: Uuid,
        event: ToolProgress,
        input: ToolInput,
        retry_scope_start: i64,
        revision: Option<i64>,
        check: Check,
    ) -> Result<Dispatch> {
        let outcome = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                if approvals::stale_reason(&tx, revision, &check)?.is_some() {
                    return Ok(Dispatch::Stale);
                }
                let ToolDestination::Mcp(binding) = input.destination else {
                    unreachable!("MCP call requires a binding")
                };
                let name = input.function.arguments["tool"]
                    .as_str()
                    .expect("decoded MCP tool name");
                let arguments = input.function.arguments["arguments"]
                    .as_object()
                    .expect("decoded MCP tool arguments");
                if retry_required(
                    &tx,
                    binding,
                    retry_scope_start,
                    name,
                    arguments,
                    Some(event.id),
                )? {
                    return Ok(Dispatch::RetryRequired);
                }
                if event.retry_of.is_none() {
                    let input = input
                        .may_change_external_state
                        .then_some(tools::RetryInput::Tool(input));
                    tools::append_running(&tx, bot, &event, input.as_ref())?;
                } else if tools::running_attempt(&tx, bot, event.id)?.is_none() {
                    return Ok(Dispatch::Stale);
                }
                tx.commit()?;
                Ok(Dispatch::Started)
            })
            .await?;
        if matches!(outcome, Dispatch::Started) {
            self.events_changed();
        }
        Ok(outcome)
    }
}
