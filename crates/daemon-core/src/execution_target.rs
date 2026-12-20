//! Resolve an explicit Execution Target and pin its identity for the entire call.

use uuid::Uuid;

use crate::desktop_tools::TargetDevices;

/// The wire value for the shared Bot Computer target.
pub const BOT_COMPUTER: &str = "bot_computer";
/// The display value reserved for the shared Bot Computer target.
pub const BOT_COMPUTER_DISPLAY: &str = "bot-computer";

/// Returns whether a selector is one of the names reserved by the target contract.
pub fn is_reserved_target_name(target: &str) -> bool {
    matches!(
        target.trim().to_ascii_lowercase().as_str(),
        "host" | BOT_COMPUTER | BOT_COMPUTER_DISPLAY
    )
}

/// Returns whether a selector is the retired host target.
pub fn is_host(target: &str) -> bool {
    target.trim().eq_ignore_ascii_case("host")
}

/// Class of target for policy decisions before a specific session is selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaceKind {
    BotComputer,
    Device,
}

/// A place obtained by resolving an explicit Execution Target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Place {
    /// The shared Bot Computer, whose file operations use Agent Workspace directly.
    BotComputer,
    /// Paired identity, including the session observed at resolution time.
    Device(ResolvedDevice),
}

impl Place {
    /// Ensure that the arguments still name the destination admitted for this call.
    pub fn matches(&self, selector: &str) -> bool {
        let selector = selector.trim();
        match self {
            Self::BotComputer => selector.eq_ignore_ascii_case(BOT_COMPUTER),
            Self::Device(device) => Uuid::parse_str(selector).is_ok_and(|id| id == device.id),
        }
    }

    /// Return the stable wire selector for this resolved target.
    pub fn selector(&self) -> String {
        match self {
            Self::BotComputer => BOT_COMPUTER.into(),
            Self::Device(device) => device.id.to_string(),
        }
    }
}

/// Keep the selected identity even when offline so a failed read records its source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedDevice {
    id: Uuid,
    name: String,
    session: Option<Uuid>,
    local: bool,
    account: Option<String>,
    accessible_scope: Option<String>,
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

    pub fn is_local(&self) -> bool {
        self.local
    }

    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    pub fn accessible_scope(&self) -> Option<&str> {
        self.accessible_scope.as_deref()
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
    /// A retired or display-only target name was supplied.
    Reserved,
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Missing => {
                "Ask in Chat which target to use, bot_computer or a stable Target Device ID."
            }
            Self::Unknown => {
                "That Target Device ID is unknown or revoked. Ask in Chat which device to use."
            }
            Self::Ambiguous => {
                "That device name is ambiguous. Ask in Chat which paired device to use."
            }
            Self::Reserved => {
                "That target name is reserved. Use bot_computer or a stable Target Device ID."
            }
        })
    }
}

impl std::error::Error for ResolveError {}

impl TargetDevices {
    /// Resolve the Bot Computer wire value or a stable paired Target Device ID.
    ///
    /// # Errors
    /// Rejects missing, reserved, ambiguous, unknown or revoked selectors.
    pub fn resolve(&self, selector: &str) -> Result<Place, ResolveError> {
        let selector = selector.trim();
        if selector.is_empty() {
            return Err(ResolveError::Missing);
        }
        if selector.eq_ignore_ascii_case(BOT_COMPUTER) {
            return Ok(Place::BotComputer);
        }
        if is_reserved_target_name(selector) {
            return Err(ResolveError::Reserved);
        }
        let id = Uuid::parse_str(selector).map_err(|_| ResolveError::Unknown)?;
        if let Some(local) = self.local_device().filter(|local| local.id == id) {
            return Ok(Place::Device(ResolvedDevice {
                id,
                name: local.name.clone(),
                session: None,
                local: true,
                account: Some(local.account.clone()),
                accessible_scope: Some(local.accessible_scope.clone()),
            }));
        }
        let devices = self.paired_devices();
        let device = devices
            .iter()
            .find(|device| device.id == id && device.revoked_at.is_none())
            .ok_or(ResolveError::Unknown)?;
        Ok(Place::Device(ResolvedDevice {
            id,
            name: device.name.clone(),
            session: self.presence(id).map(|(session, _)| session),
            local: false,
            account: device.account.clone(),
            accessible_scope: device.accessible_scope.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{BOT_COMPUTER, Place, ResolveError, is_reserved_target_name};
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
        let place = devices.resolve(&format!("  {id} ")).unwrap();
        assert!(place.matches(&id.to_string()));
        assert!(!place.matches(BOT_COMPUTER));
        let Place::Device(device) = place else {
            panic!("expected device")
        };
        assert_eq!(device.id(), id);
        assert_eq!(device.session(), Some(session));
        assert!(
            matches!(devices.resolve(&other.to_string()), Ok(Place::Device(d)) if d.id() == other)
        );
        assert_eq!(devices.resolve("Mac mini"), Err(ResolveError::Unknown));
    }

    #[tokio::test]
    async fn unknown_and_offline_targets_are_distinct_even_with_an_online_sender() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let sender = pair(&store, "Mac Studio").await;
        let devices = TargetDevices::new(store.clone());
        let _connection = devices.connect(sender, None, false);
        let resolve = |selector| devices.resolve(selector);
        let unknown = Uuid::new_v4().to_string();
        assert_eq!(resolve(&unknown), Err(ResolveError::Unknown));
        let mini = pair(&store, "Mac mini").await;
        let mini_selector = mini.to_string();
        assert!(matches!(resolve(&mini_selector), Ok(Place::Device(d)) if d.session().is_none()));
        assert_eq!(resolve("Mac Studio"), Err(ResolveError::Unknown));
        let _mini_connection = devices.connect(mini, None, false);
        store.revoke_device(mini, 3).await.unwrap();
        assert_eq!(resolve(&mini_selector), Err(ResolveError::Unknown));
    }

    #[test]
    fn local_daemon_target_resolves_by_its_stable_instance_identity() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let id = Uuid::from_u128(0x1234);
        let devices = TargetDevices::with_local_device(
            store,
            id,
            "This computer",
            "daemon-user",
            "daemon account filesystem",
        );
        let Place::Device(device) = devices.resolve(&id.to_string()).unwrap() else {
            panic!("expected the local Target Device")
        };
        assert!(device.is_local());
        assert_eq!(device.id(), id);
        assert_eq!(device.account(), Some("daemon-user"));
        assert_eq!(device.session(), None);
    }

    #[test]
    fn only_the_bot_computer_wire_value_resolves_to_the_shared_target() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let devices = TargetDevices::new(Store::open(file.path()).unwrap());
        assert!(matches!(
            devices.resolve(BOT_COMPUTER),
            Ok(Place::BotComputer)
        ));
        assert_eq!(devices.resolve("bot-computer"), Err(ResolveError::Reserved));
        assert_eq!(devices.resolve("host"), Err(ResolveError::Reserved));
        assert_eq!(devices.resolve(" "), Err(ResolveError::Missing));
        assert_eq!(devices.resolve("localhost"), Err(ResolveError::Unknown));
    }

    #[test]
    fn target_names_are_reserved_without_becoming_wire_selectors() {
        assert!(is_reserved_target_name(" host "));
        assert!(is_reserved_target_name("bot-computer"));
        assert!(is_reserved_target_name(BOT_COMPUTER));
        assert!(!is_reserved_target_name("Laptop"));
    }

    #[tokio::test]
    async fn paired_devices_resolve_only_by_stable_id() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let id = pair(&store, "Laptop").await;
        let devices = TargetDevices::new(store);
        assert!(
            matches!(devices.resolve(&id.to_string()), Ok(Place::Device(device)) if device.id() == id)
        );
        assert_eq!(devices.resolve("Laptop"), Err(ResolveError::Unknown));
    }
}
