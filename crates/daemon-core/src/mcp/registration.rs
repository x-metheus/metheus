//! Register a credential-free Custom MCP draft after explicit confirmation in Chat.

use metheus_protocol::Problem;
use rusqlite::params;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::tools::{Failure, INTERNAL};
use super::{Authentication, Registry, SaveInput, SettingsError};
use crate::activity_problems;
use crate::approvals::{self, Event, Status};
use crate::store::Role;

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// The exact requested name of the Custom MCP.
    name: String,
    /// The HTTP or HTTPS endpoint, without credentials.
    endpoint: String,
    /// Use bearer when a bearer token is required. The user supplies it in Connect Apps.
    authentication: Option<Authentication>,
}

pub async fn confirm(
    registry: Registry,
    bot: Uuid,
    message_id: i64,
    args: Args,
) -> Result<Value, Failure> {
    let (configuration, credential) = SaveInput {
        name: args.name,
        description: String::new(),
        endpoint: args.endpoint,
        account: None,
        authentication: args.authentication.unwrap_or(Authentication::None),
        credential: None,
        permission: Default::default(),
    }
    .validate()
    .map_err(|error| match error {
        SettingsError::InvalidField { message, .. } => {
            Failure::new(message, Problem::ToolInvalidArguments)
        }
        _ => INTERNAL,
    })?;
    let store = registry.store();
    let (_, _, bot_name, _, _) = store.approval_context(bot, None).await?;
    let event = Event {
        id: Uuid::new_v4(),
        bot,
        bot_name,
        target: format!("Custom MCP {:?}", configuration.name).into(),
        tool: "adding a Custom MCP".into(),
        operation: configuration.endpoint.clone(),
        status: Status::Pending,
        reason: activity_problems::problem(
            Problem::ApprovalMcpRegistrationRequired {
                name: configuration.name.clone(),
            },
            "Confirm this exact name and endpoint. Enter any required credentials in Connect Apps.",
        )
        .into(),
        resolution: None,
        display: None,
        credential_detail: None,
        outcome_unknown: None,
    };
    // Only a manual decision can authorize these exact, validated values.
    if !approvals::ask(
        store,
        event,
        None,
        approvals::Check::database(move |db| {
            Ok(db.query_row(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?1 AND bot_id = ?2 AND role = ?3)",
            params![message_id, bot.as_bytes(), Role::User as i64],
            |row| row.get(0),
        )?)
        }),
    )
    .await?
    {
        return Err(Failure::new(
            "Custom MCP registration was denied or its confirmation expired.",
            Problem::ToolApprovalDenied,
        ));
    }
    let app = registry
        .save_configuration(None, configuration, credential)
        .await
        .map_err(|_| INTERNAL)?;
    Ok(
        json!({"id":app.id, "name":app.configuration.name, "status":app.status,
        "message":"Custom MCP added. Open Settings → Connect Apps to finish setup and supply any required credentials there."}),
    )
}
