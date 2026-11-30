//! Official MCP catalog and saved account identities.

use std::collections::BTreeMap;

use anyhow::Result;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Authentication, Binding, Configuration, Entry, Metadata, Status};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    documentation_url: String,
    services: BTreeMap<String, Service>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Service {
    id: String,
    name: String,
    description: String,
    category: String,
    mcp_url: String,
}

pub(super) struct CatalogEntry {
    pub(super) id: Uuid,
    service: Service,
    documentation_url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CatalogInfo {
    service_id: String,
    category: String,
    documentation_url: String,
    setup_reason: &'static str,
}

impl CatalogEntry {
    pub(super) fn name(&self) -> &str {
        &self.service.name
    }
    pub(super) fn default_entry(&self) -> Entry {
        let mut metadata = Metadata::new(Authentication::OAuth, false);
        metadata.status = Status::Unavailable;
        Entry {
            binding: Binding {
                connection: self.id,
                connection_revision: 0,
            },
            revision: 0,
            configuration: Configuration {
                name: self.service.name.clone(),
                description: self.service.description.clone(),
                endpoint: self.service.mcp_url.clone(),
                account: None,
                identity: None,
                official_app: None,
                authentication: Authentication::OAuth,
                read_permission: Default::default(),
                write_permission: Default::default(),
            },
            metadata,
            has_credential: false,
        }
    }

    pub(super) fn info(&self) -> CatalogInfo {
        CatalogInfo {
            service_id: self.service.id.clone(),
            category: self.service.category.clone(),
            documentation_url: self.documentation_url.clone(),
            setup_reason: "Authorization for this service is unavailable in Metheus.",
        }
    }
}

/// Provider-issued account and workspace identifiers, independent of display labels.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Identity {
    account_id: String,
    account_name: String,
    account_email: String,
    workspace_id: String,
    workspace_name: String,
}

impl Identity {
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        self.account_id == other.account_id && self.workspace_id == other.workspace_id
    }

    pub(super) fn label(&self) -> String {
        format!(
            "{} ({}) · {}",
            self.account_name, self.account_email, self.workspace_name
        )
    }

    pub(super) fn matches(&self, requested: &str) -> bool {
        self.selectors()
            .into_iter()
            .any(|value| value.eq_ignore_ascii_case(requested))
    }

    pub(super) fn selectors(&self) -> [&str; 5] {
        [
            &self.account_id,
            &self.account_name,
            &self.account_email,
            &self.workspace_id,
            &self.workspace_name,
        ]
    }
}

pub(super) struct Official {
    pub(super) catalog: Vec<CatalogEntry>,
}

impl Official {
    pub(super) fn load() -> Result<Self> {
        let providers: BTreeMap<String, Provider> =
            serde_json::from_str(include_str!("mcpCatalog.json"))?;
        let mut catalog = Vec::new();
        for (provider_id, provider) in providers {
            let documentation_url = provider.documentation_url;
            for service in provider.services.into_values() {
                let digest = digest(
                    &SHA256,
                    format!("metheus-mcp:{provider_id}:{}", service.id).as_bytes(),
                );
                let mut bytes = [0; 16];
                bytes.copy_from_slice(&digest.as_ref()[..16]);
                let id = uuid::Builder::from_custom_bytes(bytes).into_uuid();
                catalog.push(CatalogEntry {
                    id,
                    service,
                    documentation_url: documentation_url.clone(),
                });
            }
        }
        Ok(Self { catalog })
    }

    pub(super) fn app(&self, id: Uuid) -> Option<&CatalogEntry> {
        self.catalog.iter().find(|app| app.id == id)
    }
}
