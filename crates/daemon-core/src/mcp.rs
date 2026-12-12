//! MCP catalog, connections, and Bot tools.

mod authorization;
mod catalog;
mod client;
#[cfg(test)]
mod directory_tests;
pub mod registration;
mod registry;
pub mod resources;
pub mod search;
pub mod tools;

pub use authorization::{AuthorizationStart, AuthorizationStatus};
pub use catalog::{AuthorizationUnavailable, Identity};
pub use registry::{
    AppDetail, Authentication, Binding, Configuration, ConnectionMetadata, Entry, Metadata,
    Permission, Registry, SaveInput, SettingsError, Status,
};
pub use tools::{CALL, LIST};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Local search input. A missing index differs from a successful empty listing.
/// Callers still need to check the current account, permissions and execution scope.
pub struct DirectoryEntry {
    pub connection: Entry<ConnectionMetadata>,
    /// Opaque scope that also changes on same-revision credential rotation.
    pub authorization: uuid::Uuid,
    /// A complete listing with negotiated hints that are still valid locally.
    /// Targeted discovery also verifies the live account and grant before reuse.
    pub fresh: bool,
    pub tools: Option<Vec<ToolSummary>>,
}

#[derive(Serialize, Deserialize)]
pub struct ToolSummary {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Definition {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) input_schema: Value,
}
