use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context as _, Result};
use cap_std::fs::Dir;
use metheus_daemon_instance::LockedDaemonHome;

use super::{ExternalKeyFile, KeySource, KeyUse, MasterKey, ProtectionError};

#[cfg(target_os = "macos")]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
use unix::write_private;
#[cfg(windows)]
use windows::write_private;

/// Transfers an existing native key while holding the stopped instance's home lock.
pub(crate) fn export_native_key(home: &LockedDaemonHome, destination: &Path) -> Result<()> {
    anyhow::ensure!(
        home.config()?.vault_key_file.is_none(),
        "vault_export_source_is_external_file"
    );
    export_from(home.directory(), destination, || {
        KeySource::select(home.path(), None).acquire(KeyUse::Existing)
    })
}

fn export_from(
    daemon_home: &Dir,
    destination: &Path,
    load: impl FnOnce() -> Result<MasterKey, ProtectionError>,
) -> Result<()> {
    if !destination.is_absolute()
        || destination
            .file_name()
            .is_none_or(|name| cfg!(windows) && name.as_encoded_bytes().contains(&b':'))
    {
        return Err(ProtectionError::KeyPathInvalid.into());
    }
    let (directory, destination) =
        ExternalKeyFile::open_export_destination(daemon_home, destination)?;
    let name = destination
        .file_name()
        .ok_or(ProtectionError::KeyPathInvalid)?;
    match directory.symlink_metadata(name) {
        Ok(_) => anyhow::bail!("vault_export_destination_exists"),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => anyhow::bail!("vault_export_destination_unavailable"),
    }
    let key = load()?;
    write_private(&directory, &destination, &key).context("vault_export_write_failed")
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::process::Command;

    use cap_std::ambient_authority;
    use metheus_daemon_instance::DaemonHome;

    use super::*;

    #[test]
    fn export_preserves_the_original_bytes_in_a_private_non_replacing_file() {
        let profile = tempfile::tempdir().unwrap();
        let home = profile.path().join(".metheus");
        fs::create_dir(&home).unwrap();
        let home = Dir::open_ambient_dir(home, ambient_authority()).unwrap();
        let destination = profile.path().join("vault.key");
        let key = [0xe3; 32];
        assert!(
            Command::new("/bin/chmod")
                .args(["+a", "everyone allow read,file_inherit"])
                .arg(profile.path())
                .status()
                .unwrap()
                .success()
        );

        export_from(&home, &destination, || Ok(MasterKey::new(key))).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), key);
        let metadata = fs::metadata(&destination).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(metadata.nlink(), 1);
        let listing = Command::new("/bin/ls")
            .arg("-le")
            .arg(&destination)
            .output()
            .unwrap();
        assert!(listing.status.success());
        assert!(!String::from_utf8_lossy(&listing.stdout).contains("everyone"));

        assert!(
            export_from(&home, &destination, || panic!(
                "a destination collision must fail before reading the key"
            ))
            .is_err()
        );
        assert_eq!(fs::read(&destination).unwrap(), key);
    }

    #[test]
    fn export_keeps_a_file_created_at_the_destination_during_transfer() {
        let profile = tempfile::tempdir().unwrap();
        let home = DaemonHome::at(profile.path().join(".metheus"))
            .unwrap()
            .lock()
            .unwrap();
        let destination = profile.path().join("vault.key");

        let result = export_from(home.directory(), &destination, || {
            fs::write(&destination, b"existing fixture").unwrap();
            Ok(MasterKey::new([0x11; 32]))
        });
        assert!(matches!(
            result.unwrap_err().downcast_ref::<std::io::Error>(),
            Some(error) if error.kind() == ErrorKind::AlreadyExists
        ));
        assert_eq!(fs::read(destination).unwrap(), b"existing fixture");
        assert_eq!(fs::read_dir(profile.path()).unwrap().count(), 2);
    }

    #[test]
    fn export_does_not_read_keychain_when_an_external_file_is_configured() {
        let profile = tempfile::tempdir().unwrap();
        let home = DaemonHome::at(profile.path().join(".metheus"))
            .unwrap()
            .lock()
            .unwrap();
        fs::write(
            home.path().join("config.toml"),
            "vault_key_file = '/offline/key'\n",
        )
        .unwrap();
        let destination = profile.path().join("vault.key");

        assert_eq!(
            export_native_key(&home, &destination)
                .unwrap_err()
                .to_string(),
            "vault_export_source_is_external_file"
        );
        assert!(!destination.exists());
    }

    #[test]
    fn export_rejects_a_redirect_into_daemon_home_before_loading_the_key() {
        let profile = tempfile::tempdir().unwrap();
        let home_path = profile.path().join(".metheus");
        fs::create_dir(&home_path).unwrap();
        let home = Dir::open_ambient_dir(&home_path, ambient_authority()).unwrap();
        let alias = profile.path().join("alias");
        symlink(&home_path, &alias).unwrap();

        let result = export_from(&home, &alias.join("vault.key"), || {
            panic!("an inside-home destination must fail before reading the key")
        });
        assert!(matches!(
            result.unwrap_err().downcast_ref::<ProtectionError>(),
            Some(ProtectionError::KeyPathInvalid)
        ));
        assert!(!home_path.join("vault.key").exists());
    }
}
