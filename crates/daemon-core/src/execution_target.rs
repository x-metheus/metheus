//! Resolution of a named Execution Target to a host or live Target Device session.

use uuid::Uuid;

use crate::desktop_tools::TargetDevices;
use crate::store::Device;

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
    /// The paired device has no live session.
    Offline,
    /// A sender-relative name was used without a sender.
    MissingSender,
    /// The sending device no longer has an active pairing.
    RevokedSender,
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
            Self::Offline => "That paired desktop is offline. Ask in Chat which device to use.",
            Self::MissingSender => "A paired desktop must send the request.",
            Self::RevokedSender => "The sending desktop was revoked.",
        })
    }
}

impl std::error::Error for ResolveError {}

impl TargetDevices {
    /// Resolve the target named by a Bot, using the sender for “this computer”.
    ///
    /// # Errors
    /// Rejects missing, ambiguous, unknown, revoked or offline devices.
    pub fn resolve_target(
        &self,
        target: &str,
        sender: Option<Uuid>,
    ) -> Result<Place, ResolveError> {
        if is_host(target) {
            return Ok(Place::resolve_host());
        }
        let devices = self.paired_devices();
        let index = resolve_device(&devices, target, sender)?;
        self.resolve_session(&devices[index]).map(Place::Device)
    }

    /// Pin the connection of a device selected from the paired-device snapshot.
    ///
    /// # Errors
    /// Rejects revoked or offline devices.
    pub fn resolve_session(&self, device: &Device) -> Result<DeviceSession, ResolveError> {
        if device.revoked_at.is_some() {
            return Err(ResolveError::Unknown);
        }
        let id = device.id;
        let (session, _) = self.presence(id).ok_or(ResolveError::Offline)?;
        Ok(DeviceSession { id, session })
    }
}

/// Whether a normalized alias matches a whole prefix of a normalized device name.
pub fn device_alias(name: &str, alias: &str) -> bool {
    name.strip_prefix(alias)
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

/// Select a paired device in a snapshot before considering session presence.
///
/// # Errors
/// Rejects missing, ambiguous, unknown or revoked devices.
pub fn resolve_device(
    devices: &[Device],
    selector: &str,
    sender: impl Into<Option<Uuid>>,
) -> Result<usize, ResolveError> {
    let selector = selector.trim().to_lowercase();
    let mut eligible = devices
        .iter()
        .enumerate()
        .filter(|(_, device)| device.revoked_at.is_none() && !is_host(&device.name));
    if matches!(
        selector.as_str(),
        "this computer" | "this desktop" | "这台电脑"
    ) {
        let sender = sender.into().ok_or(ResolveError::MissingSender)?;
        return eligible
            .find_map(|(index, device)| (device.id == sender).then_some(index))
            .ok_or(ResolveError::RevokedSender);
    }
    if selector.is_empty() {
        return Err(ResolveError::Missing);
    }
    let mut exact = None;
    let mut alias = None;
    let mut ambiguous_alias = false;
    for (index, device) in eligible {
        let name = device.name.to_lowercase();
        if name == selector {
            if exact.replace(index).is_some() {
                return Err(ResolveError::Ambiguous);
            }
        } else if device_alias(&name, &selector) {
            ambiguous_alias |= alias.replace(index).is_some();
        }
    }
    if exact.is_none() && ambiguous_alias {
        return Err(ResolveError::Ambiguous);
    }
    exact.or(alias).ok_or(ResolveError::Unknown)
}

#[cfg(test)]
mod tests {
    use super::{Place, ResolveError};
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
        let devices = TargetDevices::new(store);
        let _connection = devices.connect(id, None, false);
        let (session, _) = devices.presence(id).unwrap();
        let place = devices.resolve_target("Mac mini", None).unwrap();
        let Place::Device(device) = place else {
            panic!("expected a Target Device")
        };
        assert_eq!(device.id(), id);
        assert_eq!(device.session(), session);
        assert_eq!(devices.resolve_target("this computer", Some(id)), Ok(place));
    }

    #[tokio::test]
    async fn unknown_and_offline_targets_are_distinct_even_with_an_online_sender() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let sender = pair(&store, "Mac Studio").await;
        let devices = TargetDevices::new(store.clone());
        let _connection = devices.connect(sender, None, false);
        let resolve = |name| devices.resolve_target(name, Some(sender));
        assert_eq!(resolve("Mac mini"), Err(ResolveError::Unknown));
        let mini = pair(&store, "Mac mini").await;
        assert_eq!(resolve("Mac mini"), Err(ResolveError::Offline));
        assert_eq!(resolve("Mac"), Err(ResolveError::Ambiguous));
        let _mini_connection = devices.connect(mini, None, false);
        store.revoke_device(mini, 3).await.unwrap();
        assert_eq!(resolve("Mac mini"), Err(ResolveError::Unknown));
    }

    #[test]
    fn host_needs_no_paired_device_or_sender() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let devices = TargetDevices::new(Store::open(file.path()).unwrap());
        assert!(matches!(
            devices.resolve_target("host", None),
            Ok(Place::Host(_))
        ));
    }
}
