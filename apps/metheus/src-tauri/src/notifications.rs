use crate::shell_error::ShellError;
use metheus_protocol::ShellProblem::ShellNotificationFailed;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Target {
    bot: Uuid,
    request_id: Option<Uuid>,
    tool_id: Option<Uuid>,
}

pub(super) fn install(app: &AppHandle) -> tauri_plugin_notification::Result<()> {
    let handle = app.clone();
    app.notification().on_action(move |action| {
        if action.action_id() != "tap" {
            return;
        }
        let Some(target) = action.notification().and_then(|notice| notice.extra().get("conversation")) else {
            return;
        };
        let Ok(target) = serde_json::from_value::<Target>(target.clone()) else {
            return;
        };
        if let Some(window) = handle.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            let target = serde_json::to_string(&target).expect("notification targets serialize");
            let _ = window.eval(format!("window.dispatchEvent(new CustomEvent('metheus-notification-open', {{detail:{target}}}));"));
        }
    })
}

#[tauri::command]
pub(super) fn show_device_notification(
    app: AppHandle,
    title: String,
    body: String,
    target: Option<Target>,
) -> Result<(), ShellError> {
    let notification = app.notification().builder().title(title).body(body);
    let notification = if let Some(target) = target {
        notification.extra("conversation", target)
    } else {
        notification
    };
    notification.show().map_err(|error| {
        ShellError::new(
            ShellNotificationFailed,
            "Could not show the device notification",
        )
        .detail(error)
    })
}
