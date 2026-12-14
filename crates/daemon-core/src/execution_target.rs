//! Resolve an explicit Execution Target and pin its identity for the entire call.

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
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Place {
    /// The Agent Daemon host.
    Host(Host),
    /// Paired identity, including the session observed at resolution time.
    Device(ResolvedDevice),
}

impl Place {
    /// Ensure that the arguments still name the destination admitted for this call.
    pub fn matches(&self, selector: &str) -> bool {
        match self {
            Self::Host(_) => is_host(selector),
            Self::Device(device) => {
                device.name.trim().to_lowercase() == selector.trim().to_lowercase()
            }
        }
    }
}

/// Proof that the caller selected the Agent Daemon host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Host(());

/// Keep the selected identity even when offline so a failed read records its source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedDevice {
    id: Uuid,
    name: String,
    session: Option<Uuid>,
}

impl ResolvedDevice {
    pub fn id(&self) -> Uuid {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    /// Never substitute a later connection for this one.
    pub fn session(&self) -> Option<Uuid> {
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
            Self::Missing => "Ask in Chat which target to use, host or a named paired device.",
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

impl TargetDevices {
    /// Resolve the reserved host name or match the full paired name and pin its session.
    ///
    /// # Errors
    /// Rejects missing, ambiguous, unknown or revoked names.
    pub fn resolve(&self, selector: &str) -> Result<Place, ResolveError> {
        if is_host(selector) {
            return Ok(Place::Host(Host(())));
        }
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
        Ok(Place::Device(ResolvedDevice {
            id,
            name: device.name.clone(),
            session: self.presence(id).map(|(session, _)| session),
        }))
    }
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
        let other = pair(&store, "this computer").await;
        let devices = TargetDevices::new(store);
        let _other = devices.connect(other, None, false);
        let _connection = devices.connect(id, None, false);
        let (session, _) = devices.presence(id).unwrap();
        let place = devices.resolve("  MAC mini ").unwrap();
        assert!(place.matches("Mac mini"));
        assert!(!place.matches("host"));
        let Place::Device(device) = place else {
            panic!("expected device")
        };
        assert_eq!(device.id(), id);
        assert_eq!(device.session(), Some(session));
        assert!(
            matches!(devices.resolve("this computer"), Ok(Place::Device(d)) if d.id() == other)
        );
        assert_eq!(devices.resolve("Mac"), Err(ResolveError::Unknown));
    }

    #[tokio::test]
    async fn unknown_and_offline_targets_are_distinct_even_with_an_online_sender() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let sender = pair(&store, "Mac Studio").await;
        let devices = TargetDevices::new(store.clone());
        let _connection = devices.connect(sender, None, false);
        let resolve = |name| devices.resolve(name);
        assert_eq!(resolve("Mac mini"), Err(ResolveError::Unknown));
        let mini = pair(&store, "Mac mini").await;
        assert!(matches!(resolve("Mac mini"), Ok(Place::Device(d)) if d.session().is_none()));
        pair(&store, "mac STUDIO").await;
        assert_eq!(resolve("Mac Studio"), Err(ResolveError::Ambiguous));
        let _mini_connection = devices.connect(mini, None, false);
        store.revoke_device(mini, 3).await.unwrap();
        assert_eq!(resolve("Mac mini"), Err(ResolveError::Unknown));
    }

    #[test]
    fn only_an_explicit_host_selector_resolves_to_the_host() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let devices = TargetDevices::new(Store::open(file.path()).unwrap());
        assert!(matches!(devices.resolve(" Host "), Ok(Place::Host(_))));
        assert_eq!(devices.resolve(" "), Err(ResolveError::Missing));
        assert_eq!(devices.resolve("localhost"), Err(ResolveError::Unknown));
    }
}
