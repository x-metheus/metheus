use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use metheus_daemon_instance::{
    LockedDaemonHome, MANAGED_SESSION_PATH_ENV, MANAGED_SHUTDOWN_TOKEN_ENV, ManagedSessionIdentity,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) fn shutdown_token() -> Result<Option<Zeroizing<String>>> {
    match env::var(MANAGED_SHUTDOWN_TOKEN_ENV) {
        Ok(token) if !token.is_empty() => Ok(Some(Zeroizing::new(token))),
        Err(env::VarError::NotPresent) => Ok(None),
        _ => anyhow::bail!("managed_shutdown_token_invalid"),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionFile<'a> {
    #[serde(flatten)]
    identity: ManagedSessionIdentity,
    token: &'a str,
    address: SocketAddr,
}

#[derive(Deserialize)]
struct SessionBoot {
    #[serde(rename = "bootId")]
    boot_id: Uuid,
}

pub(crate) struct ManagedSession<'home> {
    path: Option<PathBuf>,
    pub(crate) identity: ManagedSessionIdentity,
    _home: &'home LockedDaemonHome,
}

impl<'home> ManagedSession<'home> {
    /// Publishes a session for a managed launch and keeps the Daemon Home locked until cleanup.
    pub(crate) fn publish(
        home: &'home LockedDaemonHome,
        instance_id: Uuid,
        token: &str,
        address: SocketAddr,
    ) -> Result<Option<Self>> {
        let Some(path) = env::var_os(MANAGED_SESSION_PATH_ENV).map(PathBuf::from) else {
            return Ok(None);
        };
        Self::publish_at(home, path, instance_id, token, address).map(Some)
    }

    fn publish_at(
        home: &'home LockedDaemonHome,
        path: PathBuf,
        instance_id: Uuid,
        token: &str,
        address: SocketAddr,
    ) -> Result<Self> {
        let identity = ManagedSessionIdentity {
            instance_id,
            boot_id: Uuid::new_v4(),
        };
        let session = SessionFile {
            identity,
            token,
            address,
        };
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temp =
            tempfile::NamedTempFile::new_in(parent).context("managed_session_write_failed")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))
                .context("managed_session_write_failed")?;
        }
        serde_json::to_writer(temp.as_file(), &session).context("managed_session_write_failed")?;
        temp.as_file()
            .sync_all()
            .context("managed_session_write_failed")?;
        temp.persist(&path)
            .map_err(|failure| failure.error)
            .context("managed_session_write_failed")?;
        Ok(Self {
            path: Some(path),
            identity,
            _home: home,
        })
    }

    /// Removes the session while the Daemon Home still belongs to this boot.
    pub(crate) fn cleanup(mut self) {
        self.remove_file();
    }

    fn remove_file(&mut self) {
        let Some(path) = self.path.take() else {
            return;
        };
        let Ok(file) = File::open(&path) else {
            return;
        };
        let belongs_to_this_boot = serde_json::from_reader::<_, SessionBoot>(BufReader::new(file))
            .is_ok_and(|session| session.boot_id == self.identity.boot_id);
        if belongs_to_this_boot
            && let Err(error) = fs::remove_file(&path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "Could not remove the managed session file");
        }
    }
}

impl Drop for ManagedSession<'_> {
    fn drop(&mut self) {
        self.remove_file();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metheus_daemon_instance::DaemonHome;

    #[test]
    fn a_managed_session_records_the_bound_loopback_address() {
        let directory = tempfile::tempdir().unwrap();
        let home = DaemonHome::at(directory.path()).unwrap().lock().unwrap();
        let path = directory.path().join("managed-session.json");
        let instance_id = Uuid::new_v4();
        let address = "127.0.0.1:32145".parse().unwrap();
        let session =
            ManagedSession::publish_at(&home, path.clone(), instance_id, "token", address).unwrap();
        let record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(record["address"], "127.0.0.1:32145");
        assert_eq!(record["instanceId"], instance_id.to_string());
        assert_eq!(record["bootId"], session.identity.boot_id.to_string());
        assert_eq!(record["token"], "token");
        session.cleanup();
        assert!(!path.exists());
    }
}
