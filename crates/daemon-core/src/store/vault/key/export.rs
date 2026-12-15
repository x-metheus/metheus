use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context as _, Result};
use metheus_daemon_instance::LockedDaemonHome;
use rusqlite::{Connection, OpenFlags};

use super::super::{cipher::FieldCipher, visit_secret_values};
use super::publication::StagingCleanupError;
#[cfg(target_os = "macos")]
use super::unix_file::write_private;
use super::{ExternalKeyFile, KeySource, KeyUse, MasterKey, ProtectionError};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::write_private;

/// Transfers an existing native key while holding the stopped instance's home lock.
pub fn export_native_key(home: &LockedDaemonHome, destination: &Path) -> Result<()> {
    anyhow::ensure!(
        home.read_config::<crate::config::Config>()?
            .vault_key_file
            .is_none(),
        "vault_export_source_is_external_file"
    );
    export_from(home, destination, || {
        KeySource::select(home.path(), None).acquire(KeyUse::Existing)
    })
}

fn export_from(
    home: &LockedDaemonHome,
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
        ExternalKeyFile::open_export_destination(home.directory(), destination)?;
    let name = destination
        .file_name()
        .ok_or(ProtectionError::KeyPathInvalid)?;
    match directory.symlink_metadata(name) {
        Ok(_) => anyhow::bail!("vault_export_destination_exists"),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => anyhow::bail!("vault_export_destination_unavailable"),
    }
    let key = load()?;
    authenticate_saved_values(&crate::instance::database_path(home.path()), &key)?;
    let result = write_private(&directory, &destination, &key);
    if let Err(error) = &result
        && let Some(cleanup) = StagingCleanupError::from_io_error(error)
    {
        const CODE: &str = "vault_export_cleanup_failed";
        cleanup.log(
            CODE,
            "In the original destination directory, remove only the named staging file without opening it, then retry.",
        );
        return result.context(CODE);
    }
    result.context("vault_export_write_failed")
}

fn authenticate_saved_values(database: &Path, key: &MasterKey) -> Result<()> {
    match database.try_exists() {
        Ok(false) => return Ok(()),
        Err(error) => return Err(error).context("vault_export_database_unavailable"),
        Ok(true) => {}
    }
    // The caller holds the stopped instance's home lock. Read committed WAL
    // frames through SQLite without opening for writes or running migrations.
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .context("vault_export_database_unavailable")?;
    db.pragma_update(None, "secure_delete", true)
        .context("vault_export_database_unavailable")?;
    let encrypted_fields: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('vault_fields') WHERE name = 'secret_ciphertext')",
        [],
        |row| row.get(0),
    ).context("vault_export_database_unavailable")?;
    if encrypted_fields {
        let cipher = FieldCipher::new(key)?;
        visit_secret_values(&db, || Ok(&cipher), drop)?;
    }
    Ok(())
}

#[cfg(test)]
mod database_tests {
    use std::fs;

    use metheus_daemon_instance::DaemonHome;
    use rusqlite::{config::DbConfig, params};

    use super::*;
    use crate::store::schema;

    #[test]
    fn stopped_export_rejects_a_wrong_key_for_ciphertext_in_the_wal() {
        let profile = tempfile::tempdir().unwrap();
        let home = DaemonHome::at(profile.path().join(".metheus"))
            .unwrap()
            .lock()
            .unwrap();
        let path = crate::instance::database_path(home.path());
        let wal = path.with_file_name("metheus.sqlite3-wal");
        fs::File::create(&path).unwrap();
        let db = schema::open(&path).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .unwrap();

        let key = MasterKey::new([0x51; 32]);
        let other = MasterKey::new([0x52; 32]);
        let empty_destination = profile.path().join("empty.key");
        export_from(&home, &empty_destination, || Ok(other.clone())).unwrap();

        let cipher = FieldCipher::new(&key).unwrap();
        let ciphertext = cipher
            .seal("vault:fixture", "password", "export fixture")
            .unwrap();
        db.execute(
            "INSERT INTO vault_credentials (handle, revision, metadata, created_at, updated_at)
                    VALUES ('vault:fixture', 1, '{}', 'now', 'now')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO vault_fields (handle, name, label, secret, secret_ciphertext)
                    VALUES ('vault:fixture', 'password', 'Password', 1, ?1)",
            params![ciphertext],
        )
        .unwrap();
        drop(db);

        let original_database = fs::read(&path).unwrap();
        let original_wal = fs::read(&wal).unwrap();
        let destination = profile.path().join("vault.key");
        let error = export_from(&home, &destination, || Ok(other)).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<ProtectionError>(),
            Some(ProtectionError::CiphertextUnreadable)
        ));
        assert!(!destination.exists());
        export_from(&home, &destination, || Ok(key.clone())).unwrap();
        assert!(fs::read(destination).unwrap() == key.as_ref());
        assert!(fs::read(path).unwrap() == original_database);
        assert!(fs::read(wal).unwrap() == original_wal);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::process::Command;

    use metheus_daemon_instance::DaemonHome;

    use super::*;

    #[test]
    fn export_preserves_the_original_bytes_in_a_private_non_replacing_file() {
        let profile = tempfile::tempdir().unwrap();
        let home = DaemonHome::at(profile.path().join(".metheus"))
            .unwrap()
            .lock()
            .unwrap();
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

        let result = export_from(&home, &destination, || {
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
        let home = DaemonHome::at(home_path.clone()).unwrap().lock().unwrap();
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
