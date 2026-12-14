//! Decode display metadata at the Rig boundary. Only `operation` crosses into
//! execution, approval and receipt construction. Rig keeps the original call.

use schemars::JsonSchema;
use serde::Deserialize;

pub(in crate::agent) const PURPOSE: &str = "One short phrase in the Conversation's language saying what this call is for, shown to the user while it runs. No tool names or secrets.";

#[derive(Clone, Deserialize, JsonSchema)]
pub(in crate::agent) struct WithPurpose<T> {
    #[serde(default, rename = "purpose")]
    #[schemars(description = PURPOSE)]
    _purpose: Option<String>,
    #[serde(flatten)]
    pub(in crate::agent) operation: T,
}
