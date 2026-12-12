//! Project local directory rows into Bot-visible data. Neither credentials nor
//! remote definitions are needed to decide whether to offer an application.

use super::{Authentication, DirectoryEntry, Permission, Registry, Status, ToolSummary};
use crate::execution_scope::PermissionMode;
use anyhow::Result;
use ring::digest::{SHA256, digest};
use serde::Serialize;
use uuid::Uuid;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Index {
    Unindexed,
    Unavailable,
    Empty,
    Stale,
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

/// An offline snapshot that expires when the underlying directory changes.
pub struct Directory {
    changes: tokio::sync::watch::Receiver<()>,
    applications: Vec<Application>,
}

impl Directory {
    /// Check again when accepting the result in the originating Agent's turn.
    pub fn current(&self) -> Option<&[Application]> {
        (!self.changes.has_changed().ok()?).then_some(&self.applications)
    }
}

impl Registry {
    /// Read the local directory for Tool Discovery without opening MCP sessions.
    ///
    /// # Errors
    /// Returns an error if reading local account or tool summaries failed.
    pub async fn search_directory(&self, mode: PermissionMode) -> Result<Directory> {
        let changes = self.store().mcp_directory_changes.subscribe();
        let applications = self
            .store()
            .mcp_directory()
            .await?
            .into_iter()
            .filter_map(|entry| self.application(entry, mode))
            .collect();
        Ok(Directory {
            changes,
            applications,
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
                // Legacy listings have no freshness hint. They are search data only.
                Some(_) => Index::Stale,
            }
        };
        // No current review evidence is available on legacy summaries. Do not
        // infer eligibility from the remote description or readOnlyHint.
        let tools = if mode == PermissionMode::Normal && matches!(index, Index::Stale) {
            row.tools.unwrap_or_default()
        } else {
            Vec::new()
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
