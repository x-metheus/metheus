use crate::shell_error::ShellError;

use serde::{Deserialize, Serialize};
use specta::Type;
#[cfg(target_os = "macos")]
use tauri::menu::{Menu, SubmenuBuilder, HELP_SUBMENU_ID, WINDOW_SUBMENU_ID};
use tauri::AppHandle;
#[cfg(any(target_os = "macos", test))]
use tauri::{menu::MenuEvent, EventTarget, Manager, Runtime};
use tauri_specta::Event;

#[cfg(any(target_os = "macos", test))]
const OPEN_ABOUT_MENU_ID: &str = "open-about";
#[cfg(any(target_os = "macos", test))]
const CHECK_FOR_UPDATES_MENU_ID: &str = "check-for-updates";

/// Opens the desktop About dialog from the application menu.
#[derive(Debug, Clone, Serialize, Type, Event)]
pub(super) struct AboutRequested;

#[cfg(any(target_os = "macos", test))]
pub(super) fn route_menu_event<R: Runtime>(app: &AppHandle<R>, event: MenuEvent) {
    let check = match event.id().as_ref() {
        OPEN_ABOUT_MENU_ID => false,
        CHECK_FOR_UPDATES_MENU_ID => true,
        _ => return,
    };
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        if let Err(error) = AboutRequested.emit_to(app, EventTarget::webview("main")) {
            tracing::warn!(%error, "Could not request About in the main WebView");
        }
        if check {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                // The manual check publishes its coded result to About.
                let _ = crate::updates::check_manually(&app).await;
            });
        }
    }
}

#[derive(Debug, Deserialize, Type)]
#[cfg_attr(
    not(target_os = "macos"),
    expect(
        dead_code,
        reason = "The shared IPC contract includes macOS menu labels on all desktops"
    )
)]
#[serde(rename_all = "camelCase")]
pub(super) struct ApplicationMenuLabels {
    application: String,
    about: String,
    check_for_updates: String,
    services: String,
    hide: String,
    hide_others: String,
    quit: String,
    file: String,
    close_window: String,
    edit: String,
    undo: String,
    redo: String,
    cut: String,
    copy: String,
    paste: String,
    select_all: String,
    view: String,
    fullscreen: String,
    window: String,
    minimize: String,
    zoom: String,
    help: String,
}

/// Set the translated native macOS menu labels.
#[tauri::command]
#[specta::specta]
pub(super) fn set_application_menu_labels(
    app: AppHandle,
    labels: ApplicationMenuLabels,
) -> Result<(), ShellError> {
    #[cfg(target_os = "macos")]
    labels.install(&app).map_err(|error| {
        ShellError::new(
            metheus_protocol::ShellProblem::ShellApplicationMenuFailed,
            "Could not set application menu labels",
        )
        .detail(error)
    })?;
    #[cfg(not(target_os = "macos"))]
    let _ = (app, labels);
    Ok(())
}

#[cfg(target_os = "macos")]
impl ApplicationMenuLabels {
    fn install(self, app: &AppHandle) -> tauri::Result<()> {
        let application = SubmenuBuilder::new(app, self.application)
            .text(OPEN_ABOUT_MENU_ID, self.about)
            .text(CHECK_FOR_UPDATES_MENU_ID, self.check_for_updates)
            .separator()
            .services_with_text(self.services)
            .separator()
            .hide_with_text(self.hide)
            .hide_others_with_text(self.hide_others)
            .separator()
            .quit_with_text(self.quit)
            .build()?;
        let file = SubmenuBuilder::new(app, self.file)
            .close_window_with_text(&self.close_window)
            .build()?;
        let edit = SubmenuBuilder::new(app, self.edit)
            .undo_with_text(self.undo)
            .redo_with_text(self.redo)
            .separator()
            .cut_with_text(self.cut)
            .copy_with_text(self.copy)
            .paste_with_text(self.paste)
            .select_all_with_text(self.select_all)
            .build()?;
        let view = SubmenuBuilder::new(app, self.view)
            .fullscreen_with_text(self.fullscreen)
            .build()?;
        let window = SubmenuBuilder::with_id(app, WINDOW_SUBMENU_ID, self.window)
            .minimize_with_text(self.minimize)
            .maximize_with_text(self.zoom)
            .separator()
            .close_window_with_text(self.close_window)
            .build()?;
        let help = SubmenuBuilder::with_id(app, HELP_SUBMENU_ID, self.help).build()?;
        app.set_menu(Menu::with_items(
            app,
            &[&application, &file, &edit, &view, &window, &help],
        )?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{route_menu_event, AboutRequested};
    use std::sync::mpsc;
    use tauri::menu::{MenuEvent, MenuId};
    use tauri::test::{mock_app, MockRuntime};
    use tauri::{Listener, WebviewUrl, WebviewWindowBuilder};

    #[test]
    fn about_menu_command_requests_about_in_the_main_webview() {
        let app = mock_app();
        tauri_specta::Builder::<MockRuntime>::new()
            .events(tauri_specta::collect_events![AboutRequested])
            .mount_events(&app);
        let window = WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
            .build()
            .expect("create mock main WebView");
        let (sent, received) = mpsc::channel();
        window.as_ref().listen("about-requested", move |event| {
            sent.send(event.payload().to_owned())
                .expect("About listener is still active");
        });

        route_menu_event(
            app.handle(),
            MenuEvent {
                id: MenuId::new("other"),
            },
        );
        assert!(
            received.try_recv().is_err(),
            "unrelated menu item opened About"
        );
        route_menu_event(
            app.handle(),
            MenuEvent {
                id: MenuId::new("open-about"),
            },
        );
        assert_eq!(
            received.try_recv().expect("About requested in main"),
            "null"
        );
    }
}
