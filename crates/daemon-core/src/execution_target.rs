//! Resolution of a named Execution Target to a host or live Target Device session.

use uuid::Uuid;

use crate::desktop_tools::TargetDevices;

/// The daemon reserves this target name at pairing and at dispatch.
pub fn is_host(target: &str) -> bool {
    target.trim().eq_ignore_ascii_case("host")
}

/// Class of target for policy decisions before a specific session is selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaceKind {
    Host,
    Device,
}

/// A place obtained by resolving an explicit Execution Target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Place {
    /// The Agent Daemon host.
    Host(Host),
    /// A paired Target Device, pinned to the session used during resolution.
    Device(DeviceSession),
}

impl Place {
    /// Resolve an explicit host selection without requiring a device directory.
    pub fn resolve_host() -> Self {
        Self::Host(Host(()))
    }
}

/// Proof that the caller selected the Agent Daemon host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Host(());

/// Identity and session selected together by target resolution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceSession {
    id: Uuid,
    session: Uuid,
}

impl DeviceSession {
    /// The paired device's persistent identity.
    pub fn id(self) -> Uuid {
        self.id
    }

    /// The connection that must still be current at dispatch.
    pub fn session(self) -> Uuid {
        self.session
    }
}

/// Why an explicit Execution Target could not be resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolveError {
    /// No target was specified.
    Missing,
    /// No active pairing matches the target.
    Unknown,
    /// More than one paired device matches the target.
    Ambiguous,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Missing => "Ask in Chat which paired desktop to use.",
            Self::Unknown => {
                "That paired desktop is unknown or revoked. Ask in Chat which device to use."
            }
            Self::Ambiguous => {
                "That device name is ambiguous. Ask in Chat which paired desktop to use."
            }
        })
    }
}

impl std::error::Error for ResolveError {}

/// Keep the selected identity even when offline so a failed read still records its source.
#[derive(Debug, Eq, PartialEq)]
pub struct ResolvedDevice {
    pub id: Uuid,
    pub name: String,
    pub session: Option<DeviceSession>,
}

impl TargetDevices {
    /// Match the full paired name before pinning its current session.
    ///
    /// # Errors
    /// Rejects missing, ambiguous, unknown, reserved or revoked names.
    pub fn resolve_device(&self, selector: &str) -> Result<ResolvedDevice, ResolveError> {
        let selector = selector.trim().to_lowercase();
        if selector.is_empty() {
            return Err(ResolveError::Missing);
        }
        let devices = self.paired_devices();
        let mut matches = devices.iter().filter(|device| {
            device.revoked_at.is_none()
                && !is_host(&device.name)
                && device.name.trim().to_lowercase() == selector
        });
        let device = matches.next().ok_or(ResolveError::Unknown)?;
        if matches.next().is_some() {
            return Err(ResolveError::Ambiguous);
        }
        let id = device.id;
        Ok(ResolvedDevice {
            id,
            name: device.name.clone(),
            session: self
                .presence(id)
                .map(|(session, _)| DeviceSession { id, session }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ResolveError;
    use crate::{desktop_tools::TargetDevices, store::Store};
    use ring::digest::{SHA256, digest};
    use uuid::Uuid;

    async fn pair(store: &Store, name: &str) -> Uuid {
        let code = digest(&SHA256, name.as_bytes());
        let token = digest(&SHA256, Uuid::new_v4().as_bytes());
        store
            .issue_pairing_code(code, name.into(), 1, 10)
            .await
            .unwrap();
        store
            .exchange_pairing_code(code, token, None, 2)
            .await
            .unwrap()
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn paired_device_resolves_to_its_live_session() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let id = pair(&store, "Mac mini").await;
        let other = pair(&store, "this computer").await;
        let devices = TargetDevices::new(store);
        let _other = devices.connect(other, None, false);
        let _connection = devices.connect(id, None, false);
        let (session, _) = devices.presence(id).unwrap();
        let device = devices
            .resolve_device("  MAC mini ")
            .unwrap()
            .session
            .unwrap();
        assert_eq!(device.id(), id);
        assert_eq!(device.session(), session);
        assert_eq!(devices.resolve_device("this computer").unwrap().id, other);
        assert_eq!(devices.resolve_device("Mac"), Err(ResolveError::Unknown));
    }

    #[tokio::test]
    async fn unknown_and_offline_targets_are_distinct_even_with_an_online_sender() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let sender = pair(&store, "Mac Studio").await;
        let devices = TargetDevices::new(store.clone());
        let _connection = devices.connect(sender, None, false);
        let resolve = |name| devices.resolve_device(name);
        assert_eq!(resolve("Mac mini"), Err(ResolveError::Unknown));
        let mini = pair(&store, "Mac mini").await;
        assert_eq!(resolve("Mac mini").unwrap().session, None);
        pair(&store, "mac STUDIO").await;
        assert_eq!(resolve("Mac Studio"), Err(ResolveError::Ambiguous));
        let _mini_connection = devices.connect(mini, None, false);
        store.revoke_device(mini, 3).await.unwrap();
        assert_eq!(resolve("Mac mini"), Err(ResolveError::Unknown));
    }

    #[test]
    fn host_is_not_a_device() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let devices = TargetDevices::new(Store::open(file.path()).unwrap());
        assert_eq!(devices.resolve_device("host"), Err(ResolveError::Unknown));
    }
}
