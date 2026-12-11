use metheus_daemon_instance::{MANAGED_SESSION_PATH_ENV, MANAGED_SHUTDOWN_TOKEN_ENV};
use metheus_local_tools::Shell;

/// The shared launcher already excludes provider credentials.
pub fn shell() -> Shell {
    Shell::default().without_env([
        crate::config::DESKTOP_INGRESS_ENV,
        MANAGED_SHUTDOWN_TOKEN_ENV,
        MANAGED_SESSION_PATH_ENV,
    ])
}
