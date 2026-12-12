//! A2UI fallback traffic never enters message admission. Since this daemon
//! initiates no renderer calls, no rendererFunctionResponse can match a pending
//! ID. The closed request shape rejects every such response at the boundary.

use std::sync::LazyLock;

use axum::Json;
use metheus_daemon_core::cards::{CATALOG_JSON, METHEUS_CATALOG_JSON};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{RequestJson, RequestPath};

#[derive(Deserialize)]
enum Version {
    #[serde(rename = "1.0")]
    V1,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Fallback {
    version: Version,
    call_agent_function: Call,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Call {
    surface_id: String,
    function_call_id: String,
    // Preserve correlation even when the function itself is malformed.
    #[serde(default)]
    call_function: Value,
}

fn unknown_function(call: &Value) -> bool {
    static CATALOGS: LazyLock<[Value; 2]> = LazyLock::new(|| {
        [CATALOG_JSON, METHEUS_CATALOG_JSON]
            .map(|source| serde_json::from_str(source).expect("embedded Bot Card catalog"))
    });
    let Some(name) = call["@call"].as_str() else {
        return false;
    };
    // The transport requires the resolved catalog and arguments. System
    // functions and registered local implementations must never be routed.
    !name.trim().is_empty()
        && !name.starts_with('@')
        && call["args"].is_object()
        && call.as_object().is_some_and(|fields| fields.len() == 3)
        && CATALOGS.iter().any(|catalog| {
            catalog["catalogId"] == call["catalogId"] && catalog["functions"].get(name).is_none()
        })
}

pub(super) async fn reject(
    RequestPath(_bot): RequestPath<Uuid>,
    RequestJson(Fallback {
        version: Version::V1,
        call_agent_function: call,
    }): RequestJson<Fallback>,
) -> Json<Value> {
    let (code, message) = if !call.surface_id.is_empty() && unknown_function(&call.call_function) {
        ("UNKNOWN_FUNCTION", "No such agent function.")
    } else {
        ("INVALID_FUNCTION_CALL", "Invalid agent function call.")
    };
    Json(json!({"version":"1.0", "agentFunctionResponse": {
        "functionCallId": call.function_call_id, "error": {"code":code, "message":message}
    }}))
}
