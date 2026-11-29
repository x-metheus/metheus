//! Instance-wide MCP configuration, capability metadata and dispatch bindings.

use anyhow::Result;
use rig_core::wire::Secret;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{Database, Store, ToolDestination, ToolInput, ToolProgress, approvals, tools};
use crate::approvals::Check;
use crate::mcp::{
    Binding, Configuration, Definition, Entry, Identity, Metadata, Permission, Status,
};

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
            app: Uuid::from_slice(&id)?,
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

fn credential_identity(binding: Binding, config: &Configuration) -> String {
    format!(
        "mcp:{}:{}:{}",
        binding.app, binding.connection_revision, config.endpoint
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
    commit_scopes(db, |tx| {
        tx.execute(
            "INSERT INTO mcp_connections (id, revision, connection_revision, configuration, metadata, sealed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET revision = excluded.revision,
                connection_revision = excluded.connection_revision, configuration = excluded.configuration,
                metadata = excluded.metadata,
                sealed = CASE WHEN connection_revision = excluded.connection_revision
                              THEN mcp_connections.sealed ELSE excluded.sealed END",
            params![binding.app.as_bytes(), entry.revision, binding.connection_revision,
                serde_json::to_string(&entry.configuration)?, serde_json::to_string(&entry.metadata)?, sealed],
        )?;
        Ok(())
    })
}

pub(crate) enum OfficialChange {
    Permissions {
        read: Permission,
        write: Permission,
    },
    Connect {
        endpoint: String,
        identity: Identity,
        credential: Secret,
        tools: Vec<Definition>,
    },
    Disconnect,
}

pub(crate) fn current_scope(
    db: &Connection,
    app: Uuid,
    revision: i64,
    tool: &Definition,
) -> Result<bool> {
    Ok(find(db, app)?.is_some_and(|entry| {
        entry.revision == revision
            && entry.metadata.status != Status::AuthorizationRequired
            && entry.metadata.tools.contains(tool)
    }))
}

fn retry_required(
    db: &Connection,
    binding: Binding,
    name: &str,
    arguments: &Map<String, Value>,
    excluding: Option<Uuid>,
) -> Result<bool> {
    let mut query = db.prepare_cached(
        "SELECT input FROM tool_retry_inputs
         WHERE json_extract(input, '$.destination.Mcp.app') = ?1
           AND json_extract(input, '$.destination.Mcp.connection_revision') = ?2
           AND (?3 IS NULL OR id != ?3)",
    )?;
    let mut rows = query.query(params![
        binding.app.to_string(),
        binding.connection_revision,
        excluding.as_ref().map(Uuid::as_bytes)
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

    pub(crate) async fn change_official_mcp(
        &self,
        default: Entry,
        change: OfficialChange,
    ) -> Result<(Entry, Option<Binding>)> {
        let ((saved, old), notify) = self
            .run(move |db| {
                let mut entry = find(&db.connection, default.binding.app)?.unwrap_or(default);
                let (credential, old) = match change {
                    OfficialChange::Permissions { read, write } => {
                        if entry.configuration.read_permission == read
                            && entry.configuration.write_permission == write
                        {
                            return Ok(((entry, None), false));
                        }
                        entry.configuration.read_permission = read;
                        entry.configuration.write_permission = write;
                        (None, None)
                    }
                    OfficialChange::Connect {
                        endpoint,
                        identity,
                        credential,
                        tools,
                    } => {
                        entry.configuration.endpoint = endpoint;
                        entry.configuration.account = Some(identity.label());
                        entry.configuration.identity = Some(identity);
                        entry.metadata = Metadata {
                            status: Status::Connected,
                            tools,
                        };
                        entry.has_credential = true;
                        (Some(credential), Some(entry.binding))
                    }
                    OfficialChange::Disconnect => {
                        if !entry.has_credential {
                            return Ok(((entry, None), false));
                        }
                        entry.configuration.account = None;
                        entry.configuration.identity = None;
                        entry.metadata = Metadata::new(entry.configuration.authentication, false);
                        entry.has_credential = false;
                        (None, Some(entry.binding))
                    }
                };
                entry.revision += 1;
                entry.binding.connection_revision += i64::from(old.is_some());
                let notify = persist(db, &entry, credential)?;
                Ok(((entry, old), notify))
            })
            .await?;
        if notify {
            self.events_changed();
        }
        Ok((saved, old))
    }

    pub(crate) async fn rotate_mcp_credential(
        &self,
        binding: Binding,
        credential: Secret,
    ) -> Result<()> {
        self.run(move |db| {
            let entry = find(&db.connection, binding.app)?
                .filter(|entry| entry.binding == binding)
                .ok_or_else(|| {
                    anyhow::anyhow!("MCP connection changed while refreshing its authorization")
                })?;
            let sealed = db.settings.seal_credential(
                &credential_identity(binding, &entry.configuration),
                &credential,
            )?;
            db.connection.execute(
                "UPDATE mcp_connections SET sealed = ?2 WHERE id = ?1",
                params![binding.app.as_bytes(), sealed],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn mcp_snapshot(&self, id: Uuid) -> Result<Option<(Entry, Option<Secret>)>> {
        self.run(move |db| {
            let Some(entry) = find(&db.connection, id)? else {
                return Ok(None);
            };
            let sealed = db.connection.query_row(
                "SELECT sealed FROM mcp_connections WHERE id = ?1",
                [id.as_bytes()],
                |row| row.get::<_, Option<Vec<u8>>>(0),
            )?;
            let credential = sealed
                .map(|sealed| {
                    db.settings.open_credential(
                        &credential_identity(entry.binding, &entry.configuration),
                        sealed,
                    )
                })
                .transpose()?;
            Ok(Some((entry, credential)))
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
                    let Some(entry) = find(&db.connection, id)? else {
                        return Ok((None, false));
                    };
                    Some(entry)
                } else {
                    None
                };
                let app = id.unwrap_or_else(Uuid::new_v4);
                let reconnect = previous.as_ref().is_none_or(|entry| {
                    configuration.endpoint != entry.configuration.endpoint
                        || configuration.account != entry.configuration.account
                        || configuration.authentication != entry.configuration.authentication
                        || credential.is_some()
                });
                if !reconnect
                    && previous
                        .as_ref()
                        .is_some_and(|entry| configuration == entry.configuration)
                {
                    return Ok((previous.map(|entry| (entry, None)), false));
                }
                let revision = previous.as_ref().map_or(1, |entry| entry.revision + 1);
                let binding = Binding {
                    app,
                    connection_revision: previous.as_ref().map_or(1, |entry| {
                        entry.binding.connection_revision + i64::from(reconnect)
                    }),
                };
                let old_transport = previous
                    .as_ref()
                    .filter(|_| reconnect)
                    .map(|entry| entry.binding);
                let replacement = credential.is_some();
                let (metadata, has_credential) = match previous.filter(|_| !reconnect) {
                    Some(entry) => (entry.metadata, entry.has_credential),
                    None => (
                        Metadata::new(configuration.authentication, replacement),
                        replacement,
                    ),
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

    pub(crate) async fn delete_mcp(&self, id: Uuid) -> Result<Option<Binding>> {
        let (deleted, notify) = self
            .run(move |db| {
                let Some(previous) = find(&db.connection, id)? else {
                    return Ok((None, false));
                };
                let notify = commit_scopes(db, |tx| {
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
    ) -> Result<Option<Entry>> {
        let (refreshed, notify) = self
            .run(move |db| {
                let Some(mut entry) =
                    find(&db.connection, binding.app)?.filter(|entry| entry.binding == binding)
                else {
                    return Ok((None, false));
                };
                if entry.metadata.status == status
                    && definitions
                        .as_ref()
                        .is_none_or(|tools| tools == &entry.metadata.tools)
                {
                    return Ok((Some(entry), false));
                }
                entry.metadata.status = status;
                if let Some(tools) = definitions {
                    entry.metadata.tools = tools;
                }
                let notify = commit_scopes(db, |tx| {
                    tx.execute(
                        "UPDATE mcp_connections SET metadata = ?2 WHERE id = ?1",
                        params![
                            binding.app.as_bytes(),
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
        name: String,
        arguments: Map<String, Value>,
    ) -> Result<bool> {
        self.run(move |db| retry_required(&db.connection, binding, &name, &arguments, None))
            .await
    }

    pub(crate) async fn start_mcp_call(
        &self,
        bot: Uuid,
        event: ToolProgress,
        input: ToolInput,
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
                if retry_required(&tx, binding, name, arguments, Some(event.id))? {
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
