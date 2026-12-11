//! Official MCP catalog and saved account identities.

use std::collections::BTreeMap;

use anyhow::Result;
use metheus_protocol::{Problem, ProblemBody};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::authorization::AuthorizationMode;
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
    #[serde(default)]
    workspace_identity: bool,
    #[serde(default)]
    oauth_issuer: Option<url::Url>,
}

#[derive(Debug, Clone, Copy)]
pub enum AuthorizationUnavailable {
    Unconfigured,
    Unsupported,
}

impl AuthorizationUnavailable {
    pub const fn problem(self) -> ProblemBody {
        let (code, message) = match self {
            Self::Unconfigured => (
                Problem::McpOauthUnconfigured,
                "Set up OAuth for this app on the Agent Daemon before connecting.",
            ),
            Self::Unsupported => (
                Problem::McpOauthUnsupported,
                "Metheus does not support OAuth for this official MCP app.",
            ),
        };
        ProblemBody::new(code, std::borrow::Cow::Borrowed(message))
    }
}

pub(super) struct CatalogEntry {
    pub(super) id: Uuid,
    service: Service,
    documentation_url: String,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpCatalogInfo", rename_all = "camelCase")]
pub(super) struct CatalogInfo {
    service_id: String,
    category: String,
    documentation_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup_problem: Option<ProblemBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    authorization_mode: Option<AuthorizationMode>,
}

impl CatalogEntry {
    pub(super) fn name(&self) -> &str {
        &self.service.name
    }
    pub(super) fn service_id(&self) -> &str {
        &self.service.id
    }

    pub(super) fn endpoint(&self) -> &str {
        &self.service.mcp_url
    }

    pub(super) fn oauth_issuer(&self) -> Option<url::Url> {
        self.service.oauth_issuer.clone()
    }

    pub(super) fn requires_workspace(&self) -> bool {
        self.service.workspace_identity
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
                permission: Default::default(),
            },
            metadata,
            has_credential: false,
        }
    }

    pub(super) fn info(
        &self,
        authorization: Result<AuthorizationMode, AuthorizationUnavailable>,
    ) -> CatalogInfo {
        CatalogInfo {
            service_id: self.service.id.clone(),
            category: self.service.category.clone(),
            documentation_url: self.documentation_url.clone(),
            setup_problem: authorization.err().map(AuthorizationUnavailable::problem),
            authorization_mode: authorization.ok(),
        }
    }
}

/// Provider-issued account and workspace identifiers, independent of display labels.
#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpIdentity", rename_all = "camelCase")]
pub struct Identity {
    account_id: String,
    account_name: String,
    account_email: String,
    workspace_id: String,
    workspace_name: String,
}

impl Identity {
    pub(super) fn new(
        account_id: String,
        account_name: String,
        account_email: String,
        workspace_id: String,
        workspace_name: String,
    ) -> Self {
        Self {
            account_id,
            account_name,
            account_email,
            workspace_id,
            workspace_name,
        }
    }

    pub(crate) fn same_as(&self, other: &Self) -> bool {
        self.account_id == other.account_id && self.workspace_id == other.workspace_id
    }

    pub(super) fn label(&self) -> String {
        let mut label = self.account_name.clone();
        if !self.account_email.is_empty() {
            label.push_str(&format!(" ({})", self.account_email));
        }
        if !self.workspace_name.is_empty() {
            label.push_str(&format!(" · {}", self.workspace_name));
        }
        label
    }

    pub(super) fn matches(&self, requested: &str) -> bool {
        self.selectors()
            .into_iter()
            .any(|value| !value.is_empty() && value.eq_ignore_ascii_case(requested))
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
    pub(super) fn load(fixture_endpoint: Option<url::Url>) -> Result<Self> {
        let providers: BTreeMap<String, Provider> =
            serde_json::from_str(include_str!("mcpCatalog.json"))?;
        let mut catalog = Vec::new();
        for (provider_id, provider) in providers {
            let documentation_url = provider.documentation_url;
            for service in provider.services.into_values() {
                catalog.push(catalog_entry(
                    &provider_id,
                    service,
                    documentation_url.clone(),
                ));
            }
        }
        if let Some(endpoint) = fixture_endpoint {
            catalog.push(catalog_entry(
                "metheus",
                Service {
                    id: super::authorization::FIXTURE.to_owned(),
                    name: "Controlled OAuth fixture".to_owned(),
                    description: "An operator-configured MCP for validating OAuth.".to_owned(),
                    category: "Development".to_owned(),
                    mcp_url: endpoint.into(),
                    workspace_identity: true,
                    oauth_issuer: None,
                },
                "https://github.com/x-metheus/metheus/issues/67".to_owned(),
            ));
        }
        Ok(Self { catalog })
    }

    pub(super) fn app(&self, id: Uuid) -> Option<&CatalogEntry> {
        self.catalog.iter().find(|app| app.id == id)
    }
}

fn catalog_entry(provider: &str, service: Service, documentation_url: String) -> CatalogEntry {
    let digest = digest(
        &SHA256,
        format!("metheus-mcp:{provider}:{}", service.id).as_bytes(),
    );
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    CatalogEntry {
        id: uuid::Builder::from_custom_bytes(bytes).into_uuid(),
        service,
        documentation_url,
    }
}
