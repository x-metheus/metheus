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

fn require_local_pairing(
    bootstrap: &BootstrapState,
    generation: ConnectionGeneration,
) -> Result<(), ShellError> {
    if bootstrap.connection_generation != generation || !bootstrap.local_daemon.paired {
        return Err(daemon_proxy::connection_changed());
    }
    Ok(())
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
            {
                let commit = shell.commit.lock().await;
                require_local_pairing(&commit.bootstrap, connection_generation)?;
            }
            let app = webview.app_handle().clone();
            tokio::task::spawn_blocking(move || {
                let home = DaemonHome::default_home().map_err(|_| open_failed())?;
                let path = home.logs_path();
                if !path.is_dir() {
                    return Err(open_failed());
                }
                {
                    let shell = app.state::<ShellState>();
                    let commit = shell.commit.blocking_lock();
                    require_local_pairing(&commit.bootstrap, connection_generation)?;
                }
                open(path)
            })
            .await
            .map_err(|_| open_failed())?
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
            mode: Some(crate::agent_daemon::LocalLifecycleMode::Background),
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
        assert!(require_local_pairing(&bootstrap, generation).is_err());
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
        assert!(require_local_pairing(&bootstrap, generation).is_err());
        assert!(require_local_pairing(&bootstrap, generation.next()).is_ok());
    }
}
