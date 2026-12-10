use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cap_fs_ext::{FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, Metadata};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{Config, Instance, WORKSPACE};

const INSTANCE_ID: &str = "instance-id";
const SETTINGS_TOKEN: &str = "settings-token";
const BACKUPS: &str = "backups";
const DAEMON_LOCK: &str = "daemon.lock";
#[cfg(unix)]
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;

/// Prepares the private backup directory beside a database, creating it on demand.
///
/// # Errors
/// Returns an I/O error if the directory cannot be created or made private.
pub fn prepare_database_backups(database_parent: &Path) -> io::Result<PathBuf> {
    let directory = database_parent.join(BACKUPS);
    private_directory(&directory)?;
    #[cfg(unix)]
    tighten_backup_files(&directory)?;
    Ok(directory)
}

/// Tightens an existing backup directory and its regular files on Unix.
///
/// Call after validating the database schema, before serving requests.
///
/// # Errors
/// Returns an I/O error if existing backup permissions cannot be tightened.
pub fn tighten_database_backup_permissions(database_parent: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let directory = database_parent.join(BACKUPS);
        if directory.is_dir() {
            set_mode(&directory, PRIVATE_DIRECTORY_MODE)?;
            tighten_backup_files(&directory)?;
        }
    }
    #[cfg(not(unix))]
    let _ = database_parent;
    Ok(())
}

#[cfg(unix)]
fn tighten_backup_files(directory: &Path) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            set_mode(&entry.path(), 0o600)?;
        }
    }
    Ok(())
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

    /// Creates the private file log directory without acquiring the daemon lock.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if Daemon Home is missing or the directory cannot be made private.
    pub fn log_dir(&self) -> io::Result<PathBuf> {
        let path = self.logs_path();
        private_directory(&path)?;
        Ok(path)
    }

    /// Loads optional daemon configuration for startup or desktop attachment.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration cannot be read or parsed.
    pub fn config(&self) -> Result<Config, DaemonHomeError> {
        let config = match read_regular_file(&self.path.join("config.toml")) {
            Ok(config) => config,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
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
        let mut decoded = Zeroizing::new([0; 32]);
        if !matches!(
            URL_SAFE_NO_PAD.decode_slice(token.as_bytes(), decoded.as_mut()),
            Ok(32)
        ) {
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
        private_directory(&self.path)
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
    /// Bootstraps missing files and loads startup settings, identity, and operator credentials.
    ///
    /// The generator supplies 32 random bytes encoded as unpadded base64url when `settings-token` is missing.
    /// Keep the guard alive while serving requests and using the database.
    ///
    /// # Errors
    ///
    /// Returns an error if config, paths, or credentials are invalid or cannot be prepared.
    pub fn initialize(
        &mut self,
        generate_token: impl FnOnce() -> io::Result<String>,
    ) -> Result<Instance, DaemonHomeError> {
        let config = self.config()?;
        let workspace = self.workspace(&config.workspace)?;
        #[cfg(unix)]
        for name in ["cache", "logs"] {
            // The consumers handle unavailable optional directories when they need them.
            let path = self.home.path.join(name);
            if path.is_dir() {
                set_mode(&path, 0o700).map_err(|error| {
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
        self.prepare_database()
            .map_err(|error| DaemonHomeError::caused_by("daemon_database_unavailable", error))?;
        Ok(Instance {
            config,
            workspace,
            id,
            token,
        })
    }

    /// Loads startup settings while holding the Daemon Home lock.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration cannot be read or parsed.
    pub fn config(&self) -> Result<Config, DaemonHomeError> {
        self.home.config()
    }

    /// Returns the path of the locked Daemon Home.
    pub fn path(&self) -> &Path {
        &self.home.path
    }

    /// Returns the directory handle used to acquire the Daemon Home lock.
    pub fn directory(&self) -> &Dir {
        &self.directory
    }

    /// Returns the path of the SQLite database inside the locked home.
    pub fn database(&self) -> PathBuf {
        self.home.path.join("metheus.sqlite3")
    }

    /// Creates the private cache directory on demand.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the directory cannot be created or made private.
    pub fn cache_dir(&self) -> io::Result<PathBuf> {
        let path = self.home.path.join("cache");
        private_directory(&path)?;
        Ok(path)
    }

    /// Creates the private file log directory on demand.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the directory cannot be created or made private.
    pub fn log_dir(&self) -> io::Result<PathBuf> {
        self.home.log_dir()
    }

    fn workspace(&self, configured: &Path) -> Result<PathBuf, DaemonHomeError> {
        let home = self
            .home
            .path
            .canonicalize()
            .map_err(|error| DaemonHomeError::caused_by("daemon_home_unavailable", error))?;
        let default = home.join(WORKSPACE);
        let workspace = if configured.is_absolute() {
            let workspace = configured.canonicalize().map_err(|error| {
                DaemonHomeError::caused_by("external_workspace_unavailable", error)
            })?;
            if !workspace.is_dir() {
                return Err(DaemonHomeError::new("workspace_must_be_a_directory"));
            }
            if workspace.starts_with(&home) || home.starts_with(&workspace) {
                return Err(DaemonHomeError::new(
                    "external_workspace_must_be_disjoint_from_daemon_home",
                ));
            }
            workspace
        } else if configured
            .components()
            .filter(|part| *part != Component::CurDir)
            .eq(Path::new(WORKSPACE).components())
        {
            default.clone()
        } else {
            return Err(DaemonHomeError::new(
                "workspace_must_be_workspace_or_an_absolute_path",
            ));
        };
        match default.canonicalize() {
            Ok(path) if path != default => {
                return Err(DaemonHomeError::new("default_workspace_unavailable"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(DaemonHomeError::caused_by(
                    "default_workspace_unavailable",
                    error,
                ));
            }
        }
        private_directory(&default)
            .map_err(|error| DaemonHomeError::caused_by("default_workspace_unavailable", error))?;
        Ok(workspace)
    }

    fn prepare_database(&self) -> io::Result<()> {
        let database = self.database();
        match private_file_options()
            .write(true)
            .create_new(true)
            .open(&database)
        {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        private_file(&database)?;
        #[cfg(unix)]
        for name in [
            "metheus.sqlite3-wal",
            "metheus.sqlite3-shm",
            "metheus.sqlite3-journal",
        ] {
            match private_file(&self.home.path.join(name)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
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
                self.write_bootstrap(name, &path, value.as_bytes())
                    .map_err(|error| DaemonHomeError::caused_by("daemon_bootstrap_failed", error))
            }
            Err(error) => Err(DaemonHomeError::caused_by(invalid_code, error)),
        }
    }

    fn write_bootstrap(&self, name: &str, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let temp = self
            .home
            .path
            .join(format!(".{name}.{}.tmp", Uuid::new_v4()));
        let mut file = private_file_options()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let written = (|| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(bytes)?;
            file.sync_all()
        })();
        drop(file);
        let installed = written.and_then(|()| fs::rename(&temp, path));
        if installed.is_err() {
            let _ = fs::remove_file(temp);
        }
        installed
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
    {
        use cap_fs_ext::OsMetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "daemon lock must be a singly linked regular file",
        ));
    }
    Ok(())
}

fn private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(PRIVATE_DIRECTORY_MODE)
            .create(path)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    match created {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if !fs::metadata(path)?.is_dir() {
                return Err(error);
            }
        }
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    set_mode(path, PRIVATE_DIRECTORY_MODE)?;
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

fn private_file_options() -> OpenOptions {
    let options = OpenOptions::new();
    #[cfg(unix)]
    let options = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = options;
        options.mode(0o600);
        options
    };
    options
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut home = home.lock().unwrap();
        let instance = home
            .initialize(|| Ok(URL_SAFE_NO_PAD.encode([0; 32])))
            .unwrap();
        assert_eq!(instance.config.listen_port, 8765);
        assert!(!instance.config.host_tools_enabled);
        assert_eq!(
            instance.workspace,
            path.join("workspace").canonicalize().unwrap()
        );
        assert_eq!(fs::metadata(home.database()).unwrap().len(), 0);
        for name in ["backups", "cache", "logs", "config.toml"] {
            assert!(!path.join(name).exists(), "unexpected {name}");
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

    #[cfg(unix)]
    #[test]
    fn startup_tightens_existing_permissions_before_sqlite_opens_any_files() {
        use std::os::unix::fs::PermissionsExt;

        let profile = tempfile::tempdir().unwrap();
        let path = profile.path().join(".metheus");
        fs::create_dir(&path).unwrap();
        set_mode(&path, 0o755).unwrap();
        let directories = ["workspace", "cache", "logs", "backups", "backups/operator"];
        for name in directories {
            fs::create_dir(path.join(name)).unwrap();
            set_mode(&path.join(name), 0o755).unwrap();
        }
        let files = [
            (
                "settings-token",
                "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
            ),
            ("instance-id", "00000000-0000-4000-8000-000000000000"),
            ("metheus.sqlite3", ""),
            ("metheus.sqlite3-wal", ""),
            ("metheus.sqlite3-shm", ""),
            ("metheus.sqlite3-journal", ""),
            ("backups/automatic.bak", "snapshot"),
            ("backups/manual.sqlite3", "operator snapshot"),
        ];
        for (name, contents) in files {
            fs::write(path.join(name), contents).unwrap();
            set_mode(&path.join(name), 0o644).unwrap();
        }
        std::os::unix::fs::symlink(path.join("backups/operator"), path.join("backups/link"))
            .unwrap();
        let mut home = DaemonHome::at(&path).unwrap().lock().unwrap();
        home.initialize(|| panic!("the fixture already has a token"))
            .unwrap();
        let unix_mode = |name| fs::metadata(path.join(name)).unwrap().permissions().mode() & 0o777;
        for name in [".", "workspace", "cache", "logs"] {
            assert_eq!(unix_mode(name), 0o700, "{name}");
        }
        assert_eq!(unix_mode("backups"), 0o755);
        for (name, _) in files {
            let expected = if name.starts_with("backups/") {
                0o644
            } else {
                0o600
            };
            assert_eq!(unix_mode(name), expected, "{name}");
        }

        tighten_database_backup_permissions(&path).unwrap();
        assert_eq!(unix_mode("backups"), 0o700);
        assert_eq!(unix_mode("backups/operator"), 0o755);
        for name in ["backups/automatic.bak", "backups/manual.sqlite3"] {
            assert_eq!(unix_mode(name), 0o600, "{name}");
        }
    }
}
