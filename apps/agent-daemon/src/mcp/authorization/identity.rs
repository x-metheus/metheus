//! Read stable account information supplied directly by the OAuth issuer.

use serde::Deserialize;
use serde_json::Value;

use crate::mcp::Identity;

#[derive(Deserialize)]
struct Account {
    #[serde(alias = "account_id")]
    user_id: Value,
    #[serde(default)]
    workspace_id: String,
    #[serde(default, alias = "account_name")]
    user_name: Option<String>,
    #[serde(default, alias = "account_email")]
    user_email: Option<String>,
    #[serde(default)]
    workspace_name: Option<String>,
}

/// Identity fields are read from the verified token exchange. An opaque access
/// token and an unverified ID token supply no account identity.
pub(super) fn from_token_fields(
    fields: &serde_json::Value,
    workspace_required: bool,
) -> Option<Identity> {
    let account = Account::deserialize(fields).ok()?;
    let account_id = match account.user_id {
        Value::String(id) => identifier(&id)?,
        Value::Number(id) if id.is_u64() => id.to_string(),
        _ => return None,
    };
    let workspace_id = match account.workspace_id.as_str() {
        "" if !workspace_required => String::new(),
        workspace => identifier(workspace)?,
    };
    let account_name = display_name(account.user_name, &account_id);
    let workspace_name = display_name(account.workspace_name, &workspace_id);
    let account_email = display_name(account.user_email, "");
    Some(Identity::new(
        account_id,
        account_name,
        account_email,
        workspace_id,
        workspace_name,
    ))
}

fn identifier(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 512
        && value
            .chars()
            .all(|item| !item.is_whitespace() && !item.is_control()))
    .then(|| value.to_owned())
}

fn display_name(value: Option<String>, fallback: &str) -> String {
    value
        .map(|value| {
            value
                .trim()
                .chars()
                .filter(|character| !character.is_control())
                .take(160)
                .collect()
        })
        .filter(|value: &String| !value.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}
