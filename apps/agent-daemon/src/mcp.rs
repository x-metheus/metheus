//! MCP catalog, connections, and Bot tools.

mod authorization;
mod catalog;
mod client;
mod registration;
mod registry;
pub(crate) mod resources;
mod tools;

pub(crate) use authorization::{AuthorizationStart, AuthorizationStatus};
pub(crate) use catalog::{AuthorizationUnavailable, Identity};
pub(crate) use registry::{
    AppDetail, Authentication, Binding, Configuration, Entry, Metadata, Permission, Registry,
    SaveInput, SettingsError, Status,
};
pub(crate) use tools::{CALL, LIST, activity_problem, register};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Definition {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) input_schema: Value,
}
