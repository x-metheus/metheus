use crate::connection_ipc::ConnectionScope;
use crate::daemon_proxy::{require_main, CurrentProxy};
use crate::shell_error::ShellError;
use metheus_protocol::{NotificationDestination, ShellProblem::ShellNotificationFailed};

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
    #[serde(default)]
    destination: NotificationDestination,
    request_id: Option<Uuid>,
    tool_id: Option<Uuid>,
}

/// The desktop target of an activated Device Notification.
#[derive(Clone, Deserialize, Serialize, Type, Event)]
pub(super) struct DeviceNotificationOpened {
    scope: ConnectionScope,
    #[serde(flatten)]
    target: NotificationTarget,
}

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
        let Ok(target) = serde_json::from_value::<DeviceNotificationOpened>(target.clone()) else {
            return;
        };
        if handle
            .state::<CurrentProxy>()
            .get()
            .paired_connection(&target.scope)
            .is_err()
        {
            return;
        }
        if let Some(window) = handle.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            let _ = target.emit_to(&handle, EventTarget::webview("main"));
        }
    })
}

#[tauri::command]
#[specta::specta]
pub(super) fn show_device_notification(
    webview: tauri::Webview,
    scope: ConnectionScope,
    title: String,
    body: String,
    target: Option<NotificationTarget>,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    webview
        .state::<CurrentProxy>()
        .get()
        .paired_connection(&scope)?;
    let notification = webview
        .app_handle()
        .notification()
        .builder()
        .title(title)
        .body(body);
    let notification = if let Some(target) = target {
        notification.extra("conversation", DeviceNotificationOpened { scope, target })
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_activation_preserves_the_destination_and_connection_scope() {
        let payload = json!({
            "bot": Uuid::nil(), "requestId": null, "toolId": null,
            "scope": {"expectedOrigin": "https://daemon.example", "connectionGeneration": "2"},
            "destination": "scheduled_tasks",
        });
        let opened: DeviceNotificationOpened = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(opened.target.destination, NotificationDestination::ScheduledTasks);
        assert_eq!(serde_json::to_value(opened).unwrap(), payload);

        let mut legacy = payload;
        legacy.as_object_mut().unwrap().remove("destination");
        let opened: DeviceNotificationOpened = serde_json::from_value(legacy).unwrap();
        assert_eq!(opened.target.destination, NotificationDestination::Conversation);
    }
}
