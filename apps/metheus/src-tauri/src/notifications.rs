use serde::Deserialize;
use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    BackgroundResult,
    ActionableFailure,
    ApprovalRequired,
    DesktopApprovalRequired,
    CredentialRequestRequired,
}

#[tauri::command]
pub(super) fn show_device_notification(
    app: AppHandle,
    bot_name: String,
    kind: Kind,
) -> Result<(), String> {
    let body = match kind {
        Kind::BackgroundResult => "A background result is ready in Chat.",
        Kind::ActionableFailure => "An operation failed. Open Chat for details.",
        Kind::ApprovalRequired => "An operation is waiting for approval in Chat.",
        Kind::DesktopApprovalRequired => {
            "An operation is waiting for approval on its target desktop."
        }
        Kind::CredentialRequestRequired => "A Credential Request is waiting in Chat.",
    };
    app.notification()
        .builder()
        .title(format!("{bot_name} · Metheus"))
        .body(body)
        .show()
        .map_err(|error| error.to_string())
}
