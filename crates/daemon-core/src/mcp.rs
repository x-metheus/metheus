//! MCP catalog, connections, and Bot tools.

mod authorization;
mod catalog;
mod client;
pub mod registration;
mod registry;
pub mod resources;
pub mod tools;

pub use authorization::{AuthorizationStart, AuthorizationStatus};
pub use catalog::{AuthorizationUnavailable, Identity};
pub use registry::{
    AppDetail, Authentication, Binding, Configuration, Entry, Metadata, Permission, Registry,
    SaveInput, SettingsError, Status,
};
pub use tools::{CALL, LIST};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Definition {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) input_schema: Value,
}
