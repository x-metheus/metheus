//! Project local directory rows into Bot-visible data. Neither credentials nor
//! remote definitions are needed to decide whether to offer an application.

use super::registry::{ListingPolicy, SelectionError};
use super::{Authentication, DirectoryEntry, Entry, Permission, Registry, Status, ToolSummary};
use crate::approvals::Source;
use crate::execution_scope::PermissionMode;
use anyhow::Result;
use ring::digest::{SHA256, digest};
use serde::Serialize;
use std::{collections::HashMap, sync::Weak};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Index {
    Unindexed,
    Unavailable,
    Empty,
    Stale,
    Current,
}

pub struct Application {
    pub id: Uuid,
    pub connection: Uuid,
    pub name: String,
    pub alias: Option<String>,
    pub account: Option<String>,
    pub index: Index,
    pub tools: Vec<ToolSummary>,
}

impl Application {
    /// Bounded and stable even for arbitrarily long remote names. Like the
    /// application ID, this selector carries no authorization.
    pub fn tool_target(&self, name: &str) -> String {
        let hash = digest(&SHA256, name.as_bytes());
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&hash.as_ref()[..16]);
        format!("{}:{}", self.connection, Uuid::from_bytes(bytes))
    }
}

#[derive(Debug)]
pub enum DiscoveryError {
    Ambiguous,
    Unavailable,
    Changed,
    Storage,
}

// A rejected OAuth access token can still be refreshed under the connection
// lock. Other failed connections need explicit recovery in Settings.
fn check_discovery(entry: &Entry) -> Result<(), DiscoveryError> {
    let available = match entry.metadata.status {
        Status::Connected | Status::NotConnected => true,
        Status::AuthorizationRequired => {
            entry.configuration.authentication == Authentication::OAuth
                && entry.metadata.oauth_token_rejected
        }
        Status::Unavailable => false,
    };
    if !available || entry.configuration.permission == Permission::Blocked {
        return Err(DiscoveryError::Unavailable);
    }
    Ok(())
}

impl From<anyhow::Error> for DiscoveryError {
    fn from(_: anyhow::Error) -> Self {
        Self::Storage
    }
}

impl From<SelectionError> for DiscoveryError {
    fn from(error: SelectionError) -> Self {
        match error {
            SelectionError::Ambiguous => Self::Ambiguous,
            SelectionError::Storage => Self::Storage,
            _ => Self::Unavailable,
        }
    }
}

pub(crate) struct SelectionScope {
    pub(crate) changes: watch::Receiver<()>,
    pub(crate) tools: HashMap<String, Weak<()>>,
}

/// Revoked when the selected definition or its authorization changes. Unlike
/// the directory snapshot, this survives unrelated catalog updates.
pub struct DefinitionScope(Weak<()>);

impl DefinitionScope {
    pub fn current(&self) -> bool {
        self.0.strong_count() != 0
    }
}

/// Validity of a bounded candidate list, without retaining any catalog data.
#[derive(Clone)]
pub struct SummaryScope {
    changes: watch::Receiver<()>,
    // Time can invalidate a cached read even without a directory write.
    expires: Option<Instant>,
}

impl SummaryScope {
    pub fn current(&self) -> bool {
        matches!(self.changes.has_changed(), Ok(false))
            && self.expires.is_none_or(|expiry| expiry > Instant::now())
    }
}

/// A snapshot that expires when the underlying directory changes.
pub struct Directory {
    scope: SummaryScope,
    scopes: HashMap<String, Weak<()>>,
    applications: Vec<Application>,
    // Only a targeted traversal can supply definitions. Offline searches
    // neither decode them nor treat a cached summary as authority to load.
    definitions: Vec<super::Definition>,
}

impl Directory {
    /// Check again when accepting the result in the originating Agent's turn.
    pub fn current(&self) -> Option<&[Application]> {
        self.scope.current().then_some(&self.applications)
    }

    pub fn summary_scope(&self) -> SummaryScope {
        self.scope.clone()
    }

    /// Track a selected schema without retaining the directory or its credentials.
    pub fn selected_schema(
        &self,
        connection: Uuid,
        name: &str,
    ) -> Option<(&serde_json::Value, DefinitionScope)> {
        let schema = self.input_schema(connection, name)?;
        Some((schema, DefinitionScope(self.scopes.get(name)?.clone())))
    }

    /// The complete input schema of an eligible selection in this snapshot.
    /// Check `current` again before committing an asynchronous selection.
    pub fn input_schema(&self, connection: Uuid, name: &str) -> Option<&serde_json::Value> {
        let [app] = self.current()? else { return None };
        if app.connection != connection || !app.tools.iter().any(|tool| tool.name == name) {
            return None;
        }
        self.definitions
            .iter()
            .find(|tool| tool.name == name)
            .map(|tool| &tool.input_schema)
    }
}

impl Registry {
    /// Read the local directory for Tool Discovery without opening MCP sessions.
    ///
    /// # Errors
    /// Returns an error if reading local account or tool summaries failed.
    pub async fn search_directory(&self, mode: PermissionMode) -> Result<Directory> {
        let changes = self.store().mcp_directory_changes.subscribe();
        let mut expires = None;
        let mut applications = Vec::new();
        for entry in self.store().mcp_directory().await? {
            let deadline = entry.expires;
            if let Some(app) = self.application(entry, mode) {
                if mode == PermissionMode::ReadOnly && !app.tools.is_empty() {
                    expires = expires.into_iter().chain(deadline).min();
                }
                applications.push(app);
            }
        }
        Ok(Directory {
            scope: SummaryScope { changes, expires },
            applications,
            scopes: HashMap::new(),
            definitions: Vec::new(),
        })
    }

    /// Inspect a single application or connection. A connection selector must
    /// agree with the account independently resolved from authored material.
    ///
    /// # Errors
    /// Refuses ambiguous, unavailable or changed targets and failed refreshes.
    pub async fn discover_directory(
        &self,
        target: Uuid,
        account: Option<&str>,
        source: Option<Source>,
        mode: PermissionMode,
    ) -> Result<Directory, DiscoveryError> {
        let app = self
            .store()
            .mcp_entry(target)
            .await?
            .and_then(|entry| entry.official_app())
            .unwrap_or(target);
        let connection = (app != target).then(|| target.to_string());
        let resolve = || self.resolve(app, account, connection.as_deref(), source);
        let entry = resolve().await?;
        check_discovery(&entry)?;
        let refresh = self.refreshes().lock(entry.binding.connection).await;
        let checked = resolve().await?;
        check_discovery(&checked)?;
        if checked.binding != entry.binding || checked.revision != entry.revision {
            return Err(DiscoveryError::Changed);
        }
        let listed = self
            .discover_current(&entry, ListingPolicy::ReuseFresh, refresh)
            .await?
            .ok_or(DiscoveryError::Changed)?;
        if listed.entry.metadata.status != Status::Connected || listed.authorization.is_none() {
            return Err(DiscoveryError::Unavailable);
        }
        let mut row = self
            .store()
            .mcp_directory_for(Some(entry.binding.connection))
            .await?
            .pop()
            .ok_or(DiscoveryError::Changed)?;
        let selection = row.selection.take().ok_or(DiscoveryError::Changed)?;
        let current = resolve().await?;
        if current.binding != entry.binding
            || current.revision != entry.revision
            || row.tools.is_none()
            || Some(row.authorization) != listed.authorization
            || current.metadata.status != Status::Connected
            || current.metadata.tools != listed.entry.metadata.tools
        {
            return Err(DiscoveryError::Changed);
        }
        // A successful traversal is current for this request even if it can't
        // be reused by a later search. Keep eligibility identical to local reads.
        let expires = if mode == PermissionMode::ReadOnly {
            if listed.is_cached() && !row.fresh {
                return Err(DiscoveryError::Changed);
            }
            row.expires
        } else {
            None
        };
        row.fresh = true;
        let application = self.application(row, mode).ok_or(DiscoveryError::Changed)?;
        Ok(Directory {
            scope: SummaryScope {
                changes: selection.changes,
                expires,
            },
            scopes: selection.tools,
            applications: vec![application],
            definitions: listed.entry.metadata.tools,
        })
    }

    fn application(&self, row: DirectoryEntry, mode: PermissionMode) -> Option<Application> {
        let entry = row.connection;
        let config = &entry.configuration;
        if config.permission == Permission::Blocked {
            return None;
        }
        let connection = entry.binding.connection;
        let (id, name, alias, authorized) = if let Some(id) = entry.official_app() {
            let app = self.official_app(id)?;
            if !entry.belongs_to(id) {
                return None;
            }
            (
                id,
                app.name().to_owned(),
                Some(app.service_id().to_owned()),
                self.oauth_settings().app(app).is_some()
                    && entry.metadata.oauth_grant
                    && config.endpoint == app.endpoint(),
            )
        } else {
            if config.authentication == Authentication::OAuth {
                return None;
            }
            (
                connection,
                config.name.clone(),
                None,
                config.authentication == Authentication::None || entry.has_credential,
            )
        };
        let index = if !authorized
            || matches!(
                entry.metadata.status,
                Status::Unavailable | Status::AuthorizationRequired
            ) {
            Index::Unavailable
        } else {
            match &row.tools {
                None => Index::Unindexed,
                Some(tools) if tools.is_empty() => Index::Empty,
                Some(_) if row.fresh => Index::Current,
                Some(_) => Index::Stale,
            }
        };
        let tools = match (mode, index) {
            (PermissionMode::Normal, Index::Stale | Index::Current) => {
                row.tools.unwrap_or_default()
            }
            (PermissionMode::ReadOnly, Index::Current) => {
                let mut tools = row.tools.unwrap_or_default();
                tools.retain(|tool| self.reviews().verifies(&config.endpoint, tool));
                tools
            }
            _ => Vec::new(),
        };
        let account = if matches!(index, Index::Unavailable) {
            None
        } else {
            entry.configuration.account
        };
        Some(Application {
            id,
            connection,
            name,
            alias,
            account,
            index,
            tools,
        })
    }
}
