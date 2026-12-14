//! Decode display metadata at the Rig boundary. Only `operation` crosses into
//! execution, approval and receipt construction. Rig keeps the original call.

use rig_basics::subagents::TASK;
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

const PURPOSE: &str = "One short phrase in the Conversation's language saying what this call is for, shown to the user while it runs. No tool names or secrets.";

#[derive(Clone, Deserialize, JsonSchema)]
pub(in crate::agent) struct WithPurpose<T> {
    #[serde(default, rename = "purpose")]
    #[schemars(description = PURPOSE)]
    _purpose: Option<String>,
    #[serde(flatten)]
    pub(in crate::agent) operation: T,
}

/// rig-basics decodes plugin parameters into SpawnSubagent.extra, separate
/// from the description and prompt delivered to the child.
pub(in crate::agent) fn extend_task(world: &mut World) {
    let mut tools = world.query::<&mut ToolDef>();
    for mut tool in tools.iter_mut(world) {
        if tool.0.name.as_str() == TASK {
            Arc::make_mut(&mut tool.0).parameters["properties"]["purpose"] =
                json!({ "type": "string", "description": PURPOSE });
        }
    }
}
