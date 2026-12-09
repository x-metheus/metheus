use std::path::PathBuf;

use metheus_daemon_instance::DaemonHome;
use metheus_protocol::ShellProblem::ShellLogFolderOpenFailed;
use serde::Deserialize;
use specta::Type;
use tauri::{Manager, Runtime, State, Webview};

use crate::{
    connection_ipc::{BootstrapState, ConnectionGeneration},
    daemon_proxy,
    shell_error::ShellError,
    ShellState,
};

/// The fixed log folders that may be opened from the main WebView.
#[derive(Debug, Deserialize, Type)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum LogFolder {
    App,
    LocalDaemon {
        connection_generation: ConnectionGeneration,
    },
}

fn open_failed() -> ShellError {
    ShellError::new(ShellLogFolderOpenFailed, "Could not open the log folder")
}

fn local_log_directory(
    bootstrap: &BootstrapState,
    generation: ConnectionGeneration,
    resolve: impl FnOnce() -> Result<PathBuf, ShellError>,
) -> Result<PathBuf, ShellError> {
    if bootstrap.connection_generation != generation || !bootstrap.local_daemon.paired {
        return Err(daemon_proxy::connection_changed());
    }
    resolve()
}

/// Open a log directory using the OS file manager. Paths stay in the native shell.
#[tauri::command]
#[specta::specta]
pub(crate) async fn open_log_folder<R: Runtime>(
    webview: Webview<R>,
    shell: State<'_, ShellState>,
    folder: LogFolder,
) -> Result<(), ShellError> {
    daemon_proxy::require_main(&webview)?;
    let open = |path| tauri_plugin_opener::open_path(path, None::<&str>).map_err(|_| open_failed());
    match folder {
        LogFolder::App => open(
            super::directory(&webview.config().identifier)
                .filter(|path| path.is_dir())
                .ok_or_else(open_failed)?,
        ),
        LogFolder::LocalDaemon {
            connection_generation,
        } => {
            // Serialize against a switch to remote before resolving Daemon Home.
            let commit = shell.commit.lock().await;
            let path = local_log_directory(&commit.bootstrap, connection_generation, || {
                let home = DaemonHome::default_home().map_err(|_| open_failed())?;
                home.log_dir().map_err(|_| open_failed())
            })?;
            open(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{connection::Connection, connection_ipc::LocalDaemonInfo};

    #[test]
    fn only_the_current_local_pairing_can_resolve_the_daemon_log_directory() {
        let remote = Connection {
            base_url: "https://daemon.example".into(),
            token: "fixture-token".into(),
            local_instance_id: None,
            native_credential: None,
        };
        let local_info = LocalDaemonInfo {
            base_url: "http://127.0.0.1:8765".into(),
            mode: None,
            problem: None,
            paired: false,
            managed: false,
        };
        let mut bootstrap = BootstrapState::initial(
            "1.2.3".into(),
            Some(&remote),
            local_info.clone(),
            None,
            None,
        );
        let generation = ConnectionGeneration::INITIAL;
        let must_not_resolve = || panic!("Daemon Home must stay untouched");
        assert!(local_log_directory(&bootstrap, generation, must_not_resolve).is_err());
        let local = Connection {
            base_url: local_info.base_url.clone(),
            local_instance_id: Some(uuid::Uuid::nil()),
            ..remote
        };
        bootstrap.replace_connection(
            Some(&local),
            LocalDaemonInfo {
                paired: true,
                ..local_info
            },
            None,
        );
        assert!(local_log_directory(&bootstrap, generation, must_not_resolve).is_err());
        assert_eq!(
            local_log_directory(&bootstrap, generation.next(), || Ok(PathBuf::from("logs")))
                .expect("current local pairing can resolve the log folder"),
            PathBuf::from("logs"),
        );
    }
}
