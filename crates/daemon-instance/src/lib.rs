//! Daemon Home and Managed Agent Daemon session contracts shared with the desktop.

mod home;
mod managed_session;

/// The local daemon cannot open a previous database format in this Daemon Home.
pub const DATABASE_REBUILD_REQUIRED: u8 = 78;

pub use home::{
    DEFAULT_LISTEN_PORT, DaemonHome, DaemonHomeError, DaemonIdentity, LockedDaemonHome,
};
pub use managed_session::{
    MANAGED_SESSION_PATH_ENV, MANAGED_SHUTDOWN_TOKEN_ENV, MANAGED_SHUTDOWN_TOKEN_HEADER,
    ManagedProcess, ManagedSessionIdentity, SessionFile, generate_token, valid_token,
};
