use std::error::Error;
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::{Dir, Metadata};
use metheus_private_fs::{create_private_dir, is_singly_linked_file};
use serde::{Deserialize, de::DeserializeOwned};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::valid_token;

const INSTANCE_ID: &str = "instance-id";
const SETTINGS_TOKEN: &str = "settings-token";
const DAEMON_LOCK: &str = "daemon.lock";

/// The port used when `config.toml` does not set `listen_port`.
pub const DEFAULT_LISTEN_PORT: u16 = 8765;

#[derive(Deserialize)]
#[serde(default)]
struct ListenConfig {
    listen_port: u16,
}

impl Default for ListenConfig {
    fn default() -> Self {
        Self {
            listen_port: DEFAULT_LISTEN_PORT,
        }
    }
}

/// The persisted Daemon Home identity and operator credential.
pub struct DaemonIdentity {
    /// Stable identity for the lifetime of this Daemon Home.
    pub id: Uuid,
    /// Token used by a verified local client for operator authentication.
    pub token: Zeroizing<String>,
}

impl fmt::Debug for DaemonIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DaemonIdentity")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// The flat directory containing the Agent Daemon's configuration and state.
#[derive(Clone, Debug)]
pub struct DaemonHome {
    path: PathBuf,
}

/// Exclusive access to a Daemon Home until the operating system lock is dropped.
#[derive(Debug)]
pub struct LockedDaemonHome {
    home: DaemonHome,
    directory: Dir,
    _lock: File,
}

/// A startup failure with a stable diagnostic code and optional underlying cause.
#[derive(Debug)]
pub struct DaemonHomeError {
    code: &'static str,
    source: Option<Box<dyn Error + Send + Sync>>,
}

impl DaemonHomeError {
    fn new(code: &'static str) -> Self {
        Self { code, source: None }
    }

    fn caused_by(code: &'static str, source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            code,
            source: Some(Box::new(source)),
        }
    }

    /// Returns the diagnostic code used in startup logs.
    pub fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for DaemonHomeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code)
    }
}

impl Error for DaemonHomeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref().map(|source| source as &dyn Error)
    }
}

impl DaemonHome {
    /// Resolves the Daemon Home under the current account's home directory.
    ///
    /// # Errors
    ///
    /// Returns `daemon_home_unavailable` if the account's home is missing or relative.
    pub fn default_home() -> Result<Self, DaemonHomeError> {
        let home =
            std::env::home_dir().ok_or_else(|| DaemonHomeError::new("daemon_home_unavailable"))?;
        Self::from_path(home.join(".metheus"))
    }

    /// Constructs a Daemon Home directly for in-process fixtures.
    ///
    /// # Errors
    ///
    /// Returns `daemon_home_unavailable` if the supplied path is relative.
    #[cfg(any(test, feature = "test-util"))]
    pub fn at(path: impl Into<PathBuf>) -> Result<Self, DaemonHomeError> {
        Self::from_path(path.into())
    }

    fn from_path(path: PathBuf) -> Result<Self, DaemonHomeError> {
        if !path.is_absolute() {
            return Err(DaemonHomeError::new("daemon_home_unavailable"));
        }
        Ok(Self { path })
    }

    /// Returns the file log directory path without accessing the filesystem.
    pub fn logs_path(&self) -> PathBuf {
        self.path.join("logs")
    }

    /// Reads the configured listen port for desktop attachment, ignoring other settings.
    ///
    /// # Errors
    ///
    /// Returns a coded error if `config.toml` cannot be read or the port cannot be parsed.
    pub fn listen_port(&self) -> Result<u16, DaemonHomeError> {
        self.read_config::<ListenConfig>()
            .map(|config| config.listen_port)
    }

    fn read_config<T: DeserializeOwned + Default>(&self) -> Result<T, DaemonHomeError> {
        let config = match read_regular_file(&self.path.join("config.toml")) {
            Ok(config) => config,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                return Err(DaemonHomeError::caused_by(
                    "daemon_config_invalid_toml",
                    error,
                ));
            }
            Err(error) => {
                return Err(DaemonHomeError::caused_by(
                    "daemon_config_read_failed",
                    error,
                ));
            }
        };
        toml::from_str(&config)
            .map_err(|error| DaemonHomeError::caused_by("daemon_config_invalid_toml", error))
    }

    /// Reads the persisted identity used to verify a local Agent Daemon.
    ///
    /// # Errors
    ///
    /// Returns `instance_id_invalid` if the file is unreadable or does not contain a UUID.
    pub fn instance_id(&self) -> Result<Uuid, DaemonHomeError> {
        let id = self.read_bootstrap_file(INSTANCE_ID, "instance_id_invalid")?;
        Uuid::parse_str(&id)
            .map_err(|error| DaemonHomeError::caused_by("instance_id_invalid", error))
    }

    /// Reads the operator token only while the home still has the verified identity.
    ///
    /// # Errors
    ///
    /// Returns an error if the token or identity is invalid, or the identity has changed.
    pub fn settings_token_for(&self, id: Uuid) -> Result<Zeroizing<String>, DaemonHomeError> {
        let token = self.settings_token()?;
        if self.instance_id()? != id {
            return Err(DaemonHomeError::new("instance_id_changed"));
        }
        Ok(token)
    }

    fn settings_token(&self) -> Result<Zeroizing<String>, DaemonHomeError> {
        let token = self.read_bootstrap_file(SETTINGS_TOKEN, "settings_token_invalid")?;
        if !valid_token(&token) {
            return Err(DaemonHomeError::new("settings_token_invalid"));
        }
        Ok(token)
    }

    /// Creates the Daemon Home and acquires its non-blocking exclusive startup lock.
    ///
    /// # Errors
    ///
    /// Returns `daemon_already_running` on contention or a filesystem error on failure.
    pub fn lock(self) -> Result<LockedDaemonHome, DaemonHomeError> {
        create_private_dir(&self.path)
            .map_err(|error| DaemonHomeError::caused_by("daemon_home_unavailable", error))?;
        let directory = Dir::open_ambient_dir(&self.path, cap_std::ambient_authority())
            .map_err(|error| DaemonHomeError::caused_by("daemon_home_unavailable", error))?;
        let lock = open_daemon_lock(&directory)
            .map_err(|error| DaemonHomeError::caused_by("daemon_lock_unavailable", error))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(DaemonHomeError::new("daemon_already_running"));
            }
            Err(TryLockError::Error(error)) => {
                return Err(DaemonHomeError::caused_by("daemon_lock_unavailable", error));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            lock.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|error| DaemonHomeError::caused_by("daemon_lock_unavailable", error))?;
        }
        Ok(LockedDaemonHome {
            home: self,
            directory,
            _lock: lock,
        })
    }

    fn read_bootstrap_file(
        &self,
        name: &str,
        invalid_code: &'static str,
    ) -> Result<Zeroizing<String>, DaemonHomeError> {
        let mut value = Zeroizing::new(
            read_regular_file(&self.path.join(name))
                .map_err(|error| DaemonHomeError::caused_by(invalid_code, error))?,
        );
        let length = value.trim_end_matches(['\r', '\n']).len();
        value.truncate(length);
        Ok(value)
    }
}

impl LockedDaemonHome {
    /// Reads `config.toml` with the daemon's schema and defaults.
    ///
    /// # Errors
    ///
    /// Returns a coded error if the file cannot be read or fails to parse as `T`.
    pub fn read_config<T: DeserializeOwned + Default>(&self) -> Result<T, DaemonHomeError> {
        self.home.read_config()
    }

    /// Bootstraps the persisted identity and operator credential while the home is locked.
    ///
    /// The generator supplies 32 random bytes encoded as unpadded base64url when `settings-token` is missing.
    ///
    /// # Errors
    ///
    /// Returns a coded error if credentials or directory permissions cannot be prepared.
    pub fn initialize(
        &mut self,
        generate_token: impl FnOnce() -> io::Result<String>,
    ) -> Result<DaemonIdentity, DaemonHomeError> {
        #[cfg(unix)]
        for name in ["cache", "logs"] {
            // The consumers handle unavailable optional directories when they need them.
            let path = self.home.path.join(name);
            if path.is_dir() {
                metheus_private_fs::set_private_dir_permissions(&path).map_err(|error| {
                    DaemonHomeError::caused_by("daemon_directory_permissions_failed", error)
                })?;
            }
        }

        self.ensure_bootstrap_file(SETTINGS_TOKEN, "settings_token_invalid", generate_token)?;
        let token = self.home.settings_token()?;
        self.ensure_bootstrap_file(INSTANCE_ID, "instance_id_invalid", || {
            Ok(Uuid::new_v4().to_string())
        })?;
        let id = self.home.instance_id()?;
        Ok(DaemonIdentity { id, token })
    }

    /// Returns the path of the locked Daemon Home.
    pub fn path(&self) -> &Path {
        &self.home.path
    }

    /// Returns the directory handle used to acquire the Daemon Home lock.
    pub fn directory(&self) -> &Dir {
        &self.directory
    }

    /// Creates the private cache directory on demand.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the directory cannot be created or made private.
    pub fn cache_dir(&self) -> io::Result<PathBuf> {
        let path = self.home.path.join("cache");
        create_private_dir(&path)?;
        Ok(path)
    }

    /// Creates the private file log directory on demand.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the directory cannot be created or made private.
    pub fn log_dir(&self) -> io::Result<PathBuf> {
        let path = self.home.logs_path();
        create_private_dir(&path)?;
        Ok(path)
    }

    fn ensure_bootstrap_file(
        &self,
        name: &str,
        invalid_code: &'static str,
        generate: impl FnOnce() -> io::Result<String>,
    ) -> Result<(), DaemonHomeError> {
        let path = self.home.path.join(name);
        match private_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let value = Zeroizing::new(generate().map_err(|error| {
                    DaemonHomeError::caused_by("daemon_bootstrap_failed", error)
                })?);
                self.write_bootstrap(name, value.as_bytes())
                    .map_err(|error| DaemonHomeError::caused_by("daemon_bootstrap_failed", error))
            }
            Err(error) => Err(DaemonHomeError::caused_by(invalid_code, error)),
        }
    }

    fn write_bootstrap(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let home = self.path();
        // tempfile passes both paths directly to Win32. Canonicalize for the extended-length prefix.
        #[cfg(windows)]
        let home = &home.canonicalize()?;
        let mut file = NamedTempFile::new_in(home)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Restore owner permissions even under a restrictive process umask.
            file.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        file.persist(home.join(name)).map_err(|error| error.error)?;
        Ok(())
    }
}

fn open_daemon_lock(directory: &Dir) -> io::Result<File> {
    let mut options = cap_std::fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;

        options.mode(0o600).custom_flags(nix::libc::O_NONBLOCK);
    }
    let lock = directory.open_with(DAEMON_LOCK, &options);
    #[cfg(unix)]
    let lock = lock.or_else(|error| {
        use nix::sys::stat::{FchmodatFlags, Mode, fchmodat};

        if error.kind() != io::ErrorKind::PermissionDenied {
            return Err(error);
        }
        // Repair an unreadable lock by name. Swapping the entry between the check and
        // chmod requires the daemon owner's access to the 0700 Daemon Home, which
        // already permits chmod. The check on the opened handle still rejects aliases.
        require_single_link_lock(&directory.symlink_metadata(DAEMON_LOCK)?)?;
        fchmodat(
            directory,
            DAEMON_LOCK,
            Mode::S_IRUSR | Mode::S_IWUSR,
            FchmodatFlags::NoFollowSymlink,
        )?;
        directory.open_with(DAEMON_LOCK, &options)
    });
    let lock = lock?;
    require_single_link_lock(&lock.metadata()?)?;
    Ok(lock.into_std())
}

fn require_single_link_lock(metadata: &Metadata) -> io::Result<()> {
    #[cfg(windows)]
    if metheus_private_fs::is_alias(metadata) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if !is_singly_linked_file(metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "daemon lock must be a singly linked regular file",
        ));
    }
    Ok(())
}

fn require_regular_file(path: &Path) -> io::Result<()> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    Ok(())
}

fn read_regular_file(path: &Path) -> io::Result<String> {
    require_regular_file(path)?;
    fs::read_to_string(path)
}

fn private_file(path: &Path) -> io::Result<()> {
    require_regular_file(path)?;
    #[cfg(unix)]
    set_mode(path, 0o600)?;
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

    #[test]
    fn configless_home_applies_defaults_and_creates_disposable_directories_on_demand() {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join(".metheus");
        let home = DaemonHome::at(&path).unwrap();
        assert_eq!(home.logs_path(), path.join("logs"));
        assert!(
            !path.exists(),
            "resolving the log path must not create Daemon Home"
        );
        assert_eq!(home.listen_port().unwrap(), DEFAULT_LISTEN_PORT);
        let mut home = home.lock().unwrap();
        let instance = home
            .initialize(|| Ok(URL_SAFE_NO_PAD.encode([0; 32])))
            .unwrap();
        for name in ["cache", "logs", "config.toml"] {
            assert!(!path.join(name).exists(), "unexpected {name}");
        }
        #[cfg(unix)]
        for name in [SETTINGS_TOKEN, INSTANCE_ID] {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(path.join(name)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
        assert_eq!(home.cache_dir().unwrap(), path.join("cache"));
        assert_eq!(home.log_dir().unwrap(), path.join("logs"));
        assert!(path.join("cache").is_dir() && path.join("logs").is_dir());
        assert!(!path.join("config.toml").exists());
        drop(home);

        let mut home = DaemonHome::at(&path).unwrap().lock().unwrap();
        let restarted = home
            .initialize(|| panic!("a valid token must persist"))
            .unwrap();
        assert_eq!(restarted.id, instance.id);
        assert_eq!(restarted.token.as_str(), instance.token.as_str());
    }

    #[cfg(windows)]
    #[test]
    fn first_start_persists_bootstrap_files_in_a_long_daemon_home_path() {
        use std::os::windows::ffi::OsStrExt;
        use std::path::{Component, Prefix};

        const MAX_PATH: usize = 260;
        let profile = tempfile::tempdir().unwrap();
        let component = "nested-profile-".repeat(6);
        let nested_profile = profile
            .path()
            .join(&component)
            .join(&component)
            .join(&component);
        fs::create_dir_all(&nested_profile).expect("create the existing Windows profile");
        let path = nested_profile.join(".metheus");
        assert!(
            matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(..))),
            "the fixture must use an ordinary absolute Windows path: {path:?}"
        );
        for name in [INSTANCE_ID, SETTINGS_TOKEN] {
            assert!(
                path.join(name).as_os_str().encode_wide().count() > MAX_PATH,
                "the unprefixed {name} path must exceed MAX_PATH"
            );
        }

        let home = DaemonHome::at(path).unwrap();
        let mut locked = home.clone().lock().unwrap();
        let token = URL_SAFE_NO_PAD.encode([7; 32]);
        let instance = locked.initialize(|| Ok(token.clone())).unwrap();
        drop(locked);

        assert_eq!(home.instance_id().unwrap(), instance.id);
        assert_eq!(
            home.settings_token_for(instance.id).unwrap().as_str(),
            token
        );
    }

    #[test]
    fn rejects_a_hard_link_as_the_daemon_lock() {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join(".metheus");
        fs::create_dir(&path).unwrap();
        let target = profile.path().join("other-file");
        fs::write(&target, "keep fixture").unwrap();
        fs::hard_link(&target, path.join("daemon.lock")).unwrap();

        let error = DaemonHome::at(path).unwrap().lock().unwrap_err();
        assert_eq!(error.code(), "daemon_lock_unavailable");
        assert_eq!(fs::read_to_string(target).unwrap(), "keep fixture");
    }

    #[test]
    fn reads_only_complete_unpadded_base64url_operator_tokens() {
        let directory = tempfile::tempdir().unwrap();
        let home = DaemonHome::at(directory.path()).unwrap();
        let id = Uuid::new_v4();
        fs::write(directory.path().join(INSTANCE_ID), id.to_string()).unwrap();
        let path = directory.path().join(SETTINGS_TOKEN);
        let token = URL_SAFE_NO_PAD.encode([255; 32]);
        fs::write(&path, format!("{token}\r\n")).unwrap();
        assert_eq!(home.settings_token_for(id).unwrap().as_str(), token);

        for invalid in [
            token[..token.len() - 1].to_owned(),
            format!("{token}="),
            "!".repeat(43),
            "B".repeat(43),
            "aB".repeat(32),
        ] {
            fs::write(&path, invalid).unwrap();
            assert_eq!(
                home.settings_token_for(id).unwrap_err().code(),
                "settings_token_invalid"
            );
        }
    }

    #[test]
    fn a_replaced_home_cannot_supply_the_token_for_a_verified_identity() {
        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join(".metheus");
        let home = DaemonHome::at(&path).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join(INSTANCE_ID), Uuid::new_v4().to_string()).unwrap();
        let original = URL_SAFE_NO_PAD.encode([1; 32]);
        fs::write(path.join(SETTINGS_TOKEN), &original).unwrap();
        let verified = home.instance_id().unwrap();
        assert_eq!(
            home.settings_token_for(verified).unwrap().as_str(),
            original
        );

        fs::rename(&path, profile.path().join("old-home")).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join(SETTINGS_TOKEN), URL_SAFE_NO_PAD.encode([2; 32])).unwrap();
        assert_eq!(
            home.settings_token_for(verified).unwrap_err().code(),
            "instance_id_invalid"
        );
        fs::write(path.join(INSTANCE_ID), Uuid::new_v4().to_string()).unwrap();
        assert_eq!(
            home.settings_token_for(verified).unwrap_err().code(),
            "instance_id_changed"
        );
    }
}
