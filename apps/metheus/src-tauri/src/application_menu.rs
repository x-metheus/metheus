use crate::shell_error::ShellError;

use serde::Deserialize;
use specta::Type;
#[cfg(target_os = "macos")]
use tauri::menu::{AboutMetadata, Menu, SubmenuBuilder, HELP_SUBMENU_ID, WINDOW_SUBMENU_ID};
use tauri::AppHandle;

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
        let application = SubmenuBuilder::new(app, &self.application);
        let about = AboutMetadata {
            name: Some(self.application),
            version: Some(app.package_info().version.to_string()),
            copyright: app.config().bundle.copyright.clone(),
            authors: app.config().bundle.publisher.clone().map(|name| vec![name]),
            ..Default::default()
        };
        let application = application
            .about_with_text(self.about, Some(about))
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
