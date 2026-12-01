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
use crate::settings::Settings;

const COLUMNS: &str =
    "id, revision, connection_revision, configuration, metadata, sealed IS NOT NULL";

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS mcp_connections (
            id BLOB PRIMARY KEY NOT NULL,
            revision INTEGER NOT NULL,
            connection_revision INTEGER NOT NULL,
            configuration TEXT NOT NULL,
            metadata TEXT NOT NULL,
            sealed BLOB
        );
        UPDATE mcp_connections
        SET configuration = json_remove(
            json_set(configuration, '$.permission', CASE
                WHEN 'blocked' IN (json_extract(configuration, '$.readPermission'), json_extract(configuration, '$.writePermission'))
                    THEN 'blocked'
                WHEN 'requires_approval' IN (json_extract(configuration, '$.readPermission'), json_extract(configuration, '$.writePermission'))
                    THEN 'requires_approval'
                WHEN json_extract(configuration, '$.readPermission') = 'always_allow'
                    AND json_extract(configuration, '$.writePermission') = 'always_allow' THEN 'always_allow'
                ELSE 'automatic_review'
            END), '$.readPermission', '$.writePermission')
        WHERE json_type(configuration, '$.permission') IS NULL;",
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

pub(super) fn migrate_official_connections(db: &mut Connection, settings: &Settings) -> Result<()> {
    let tx = db.transaction()?;
    let previous = {
        let mut query = tx.prepare(&format!(
            "SELECT {COLUMNS} FROM mcp_connections
             WHERE json_extract(configuration, '$.authentication') = 'o_auth'
               AND json_type(configuration, '$.identity') = 'object'
               AND json_extract(configuration, '$.officialApp') IS NULL"
        ))?;
        query
            .query_map([], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for raw in previous {
        let mut connection = entry(raw)?;
        let old = connection.binding;
        let sealed: Option<Vec<u8>> = tx.query_row(
            "SELECT sealed FROM mcp_connections WHERE id = ?1",
            [old.connection.as_bytes()],
            |row| row.get(0),
        )?;
        connection.binding.connection = Uuid::new_v4();
        connection.configuration.official_app = Some(old.connection);
        let credential = sealed
            .map(|sealed| {
                let key = settings.open_credential(
                    &credential_identity(old, &connection.configuration),
                    sealed,
                )?;
                settings.seal_credential(
                    &credential_identity(connection.binding, &connection.configuration),
                    &key,
                )
            })
            .transpose()?;
        write_entry(&tx, &connection, credential)?;
        tx.execute(
            "UPDATE mcp_connections SET sealed = NULL, metadata = ?2,
                configuration = json_remove(configuration, '$.account', '$.identity') WHERE id = ?1",
            params![old.connection.as_bytes(), serde_json::to_string(&Metadata::new(Authentication::OAuth, false))?],
        )?;
        tx.execute(
            "UPDATE tool_retry_inputs SET input = json_set(input, '$.destination.Mcp.app', ?3)
             WHERE json_extract(input, '$.destination.Mcp.app') = ?1
               AND json_extract(input, '$.destination.Mcp.connection_revision') = ?2",
            params![
                old.connection.to_string(),
                old.connection_revision,
                connection.binding.connection.to_string()
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn snapshot(
    db: &Connection,
    settings: &Settings,
    id: Uuid,
) -> Result<Option<(Entry, Option<Secret>)>> {
    let Some(entry) = find(db, id)? else {
        return Ok(None);
    };
    let sealed: Option<Vec<u8>> = db.query_row(
        "SELECT sealed FROM mcp_connections WHERE id = ?1",
        [id.as_bytes()],
        |row| row.get(0),
    )?;
    let credential = sealed
        .map(|sealed| {
            settings.open_credential(
                &credential_identity(entry.binding, &entry.configuration),
                sealed,
            )
        })
        .transpose()?;
    Ok(Some((entry, credential)))
}

pub(super) fn resource_authorized(
    db: &Connection,
    settings: &Settings,
    authorization: &Authorization,
) -> Result<bool> {
    Ok(snapshot(db, settings, authorization.connection())?
        .is_some_and(|(entry, credential)| authorization.matches(&entry, credential)))
}

fn credential_identity(binding: Binding, config: &Configuration) -> String {
    format!(
        "mcp:{}:{}:{}",
        binding.connection, binding.connection_revision, config.endpoint
    )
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

fn persist(db: &mut Database, entry: &Entry, credential: Option<Secret>) -> Result<bool> {
    let binding = entry.binding;
    let sealed = credential
        .map(|key| {
            db.settings
                .seal_credential(&credential_identity(binding, &entry.configuration), &key)
        })
        .transpose()?;
    commit_scopes(db, |tx| write_entry(tx, entry, sealed))
}

fn write_entry(tx: &Transaction<'_>, entry: &Entry, sealed: Option<Vec<u8>>) -> Result<()> {
    let binding = entry.binding;
    tx.execute(
        "INSERT INTO mcp_connections (id, revision, connection_revision, configuration, metadata, sealed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET revision = excluded.revision,
            connection_revision = excluded.connection_revision, configuration = excluded.configuration,
            metadata = excluded.metadata,
                sealed = CASE WHEN connection_revision = excluded.connection_revision
                              THEN mcp_connections.sealed ELSE excluded.sealed END",
            params![binding.connection.as_bytes(), entry.revision, binding.connection_revision,
                serde_json::to_string(&entry.configuration)?, serde_json::to_string(&entry.metadata)?, sealed],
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
        "SELECT input FROM tool_retry_inputs
         WHERE json_extract(input, '$.destination.Mcp.app') = ?1
           AND json_extract(input, '$.destination.Mcp.connection_revision') BETWEEN ?4 AND ?2
           AND (?3 IS NULL OR id != ?3)",
    )?;
    let mut rows = query.query(params![
        binding.connection.to_string(),
        binding.connection_revision,
        excluding.as_ref().map(Uuid::as_bytes),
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
            };
            super::events::append(&db.connection, bot, "tool", serde_json::to_string(&event)?)?;
            Ok(())
        })
        .await?;
        self.events_changed();
        Ok(())
    }

    pub(crate) fn has_mcp_connections(&self) -> Result<bool> {
        let db = self.0.lock().expect("SQLite connection lock poisoned");
        Ok(db.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM mcp_connections
             WHERE json_extract(configuration, '$.authentication') NOT IN ('oauth', 'o_auth')
                OR json_type(configuration, '$.officialApp') = 'text')",
            [],
            |row| row.get(0),
        )?)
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
        self.run(move |db| snapshot(&db.connection, &db.settings, id))
            .await
    }

    pub(crate) async fn mcp_resource_authorized(
        &self,
        authorization: Authorization,
    ) -> Result<bool> {
        self.run(move |db| resource_authorized(&db.connection, &db.settings, &authorization))
            .await
    }

    pub(crate) async fn reject_mcp_resource_token(
        &self,
        authorization: Authorization,
    ) -> Result<bool> {
        let (rejected, notify) = self
            .run(move |db| {
                let Some((mut entry, credential)) =
                    snapshot(&db.connection, &db.settings, authorization.connection())?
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
                let notify = persist(db, &entry, Some(credential))?;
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
            let Some(mut entry) = find(&db.connection, binding.connection)?
                .filter(|entry| entry.binding == binding && entry.has_credential)
            else {
                return Ok(false);
            };
            let sealed: Vec<u8> = db.connection.query_row(
                "SELECT sealed FROM mcp_connections WHERE id = ?1",
                [binding.connection.as_bytes()],
                |row| row.get(0),
            )?;
            let identity = credential_identity(binding, &entry.configuration);
            if db.settings.open_credential(&identity, sealed)?.expose() != previous.expose() {
                return Ok(false);
            }
            let replacement = db.settings.seal_credential(&identity, &replacement)?;
            if entry.metadata.oauth_token_rejected {
                entry.metadata.oauth_token_rejected = false;
                entry.metadata.status = Status::NotConnected;
            }
            db.connection.execute(
                "UPDATE mcp_connections SET sealed = ?2, metadata = ?3 WHERE id = ?1",
                params![
                    binding.connection.as_bytes(),
                    replacement,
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
                let notify = persist(db, &entry, credential)?;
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
                } else if !tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM running_tools WHERE id = ?1 AND bot_id = ?2)",
                    params![event.id.as_bytes(), bot.as_bytes()],
                    |row| row.get::<_, bool>(0),
                )? {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_official_connection_keeps_grant_permissions_and_retry_on_migration() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        Store::initialize(&db)?;
        let settings = Settings::load(&db, &[7; 32])?;
        let app = Uuid::new_v4();
        let bot = Uuid::new_v4();
        let retry = Uuid::new_v4();
        let stale_retry = Uuid::new_v4();
        let config = json!({"name":"Linear","description":"Fixture", "endpoint":"http://127.0.0.1/mcp", "account":"Saved fixture account",
            "identity":{"accountId":"fixture-user","accountName":"Fixture User","accountEmail":"fixture@example.test","workspaceId":"fixture-workspace","workspaceName":"Fixture Workspace"},
            "authentication":"o_auth", "readPermission":"always_allow", "writePermission":"blocked"});
        let grant = Secret::from("legacy-fixture-grant");
        let sealed =
            settings.seal_credential(&format!("mcp:{app}:2:http://127.0.0.1/mcp"), &grant)?;
        db.execute(
            "INSERT INTO mcp_connections VALUES (?1, 3, 2, ?2, ?3, ?4)",
            params![
                app.as_bytes(),
                config.to_string(),
                r#"{"status":"connected","tools":[]}"#,
                sealed
            ],
        )?;
        db.execute(
            "INSERT INTO bots (id, name) VALUES (?1, 'Fixture Bot')",
            [bot.as_bytes()],
        )?;
        for (retry, revision) in [(retry, 2), (stale_retry, 1)] {
            let input = json!({"destination":{"Mcp":{"app":app,"connection_revision":revision}},"function":{"arguments":{"app":app}}});
            db.execute(
                "INSERT INTO tool_retry_inputs (id, bot_id, input) VALUES (?1, ?2, ?3)",
                params![retry.as_bytes(), bot.as_bytes(), input.to_string()],
            )?;
        }

        for _ in 0..2 {
            Store::initialize(&db)?;
            migrate_official_connections(&mut db, &settings)?;
        }

        let parent = find(&db, app)?.expect("catalog application settings were retained");
        assert!(!parent.has_credential && parent.configuration.identity.is_none());
        assert_eq!(parent.configuration.permission, Permission::Blocked);
        let connections = official_connections(&db, app)?;
        assert_eq!(connections.len(), 1);
        let connection = &connections[0];
        let id = connection.binding.connection;
        assert_ne!(id, app);
        assert_eq!(
            connection.configuration.account.as_deref(),
            Some("Saved fixture account")
        );
        assert_eq!(connection.configuration.permission, Permission::Blocked);
        assert_eq!(connection.metadata.status, Status::Connected);
        let sealed = db.query_row(
            "SELECT sealed FROM mcp_connections WHERE id = ?1",
            [id.as_bytes()],
            |row| row.get(0),
        )?;
        assert_eq!(
            settings
                .open_credential(&format!("mcp:{id}:2:http://127.0.0.1/mcp"), sealed)?
                .expose(),
            grant.expose()
        );
        let saved: String = db.query_row(
            "SELECT input FROM tool_retry_inputs WHERE id = ?1",
            [retry.as_bytes()],
            |row| row.get(0),
        )?;
        let saved: Value = serde_json::from_str(&saved)?;
        assert_eq!(
            saved["destination"]["Mcp"],
            json!({"app":id,"connection_revision":2})
        );
        assert_eq!(saved["function"]["arguments"]["app"], json!(app));
        let stale: String = db.query_row(
            "SELECT input FROM tool_retry_inputs WHERE id = ?1",
            [stale_retry.as_bytes()],
            |row| row.get(0),
        )?;
        let stale: Value = serde_json::from_str(&stale)?;
        assert_eq!(
            stale["destination"]["Mcp"],
            json!({"app":app,"connection_revision":1})
        );
        Ok(())
    }
}
