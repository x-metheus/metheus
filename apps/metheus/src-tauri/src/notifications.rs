use crate::shell_error::ShellError;
use metheus_protocol::ShellProblem::ShellNotificationFailed;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, EventTarget, Manager};
use tauri_plugin_notification::NotificationExt;
use tauri_specta::Event;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct NotificationTarget {
    bot: Uuid,
    request_id: Option<Uuid>,
    tool_id: Option<Uuid>,
}

/// The Conversation target of an activated Device Notification.
#[derive(Clone, Serialize, Type, Event)]
#[serde(transparent)]
pub(super) struct DeviceNotificationOpened(NotificationTarget);

pub(super) fn install(app: &AppHandle) -> tauri_plugin_notification::Result<()> {
    let handle = app.clone();
    app.notification().on_action(move |action| {
        if action.action_id() != "tap" {
            return;
        }
        let Some(target) = action
            .notification()
            .and_then(|notice| notice.extra().get("conversation"))
        else {
            return;
        };
        let Ok(target) = serde_json::from_value::<NotificationTarget>(target.clone()) else {
            return;
        };
        if let Some(window) = handle.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            let _ = DeviceNotificationOpened(target).emit_to(&handle, EventTarget::webview("main"));
        }
    })
}

#[tauri::command]
#[specta::specta]
pub(super) fn show_device_notification(
    app: AppHandle,
    title: String,
    body: String,
    target: Option<NotificationTarget>,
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
