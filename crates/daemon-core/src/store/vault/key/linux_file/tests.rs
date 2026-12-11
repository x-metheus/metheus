use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::thread;

use super::super::KeySource;
use super::{KeyUse, LinuxKeyFile, ProtectionError, config_root};

fn fixture(root: &Path) -> (PathBuf, PathBuf) {
    let daemon_home = root.join(".metheus");
    fs::create_dir(&daemon_home).unwrap();
    (daemon_home, root.join("config/nested"))
}

fn default_source(daemon_home: &Path, config: &Path) -> KeySource {
    KeySource::Linux(LinuxKeyFile::select_in(daemon_home, config))
}

#[test]
fn linux_vault_key_creates_privately_at_first_write_and_survives_restart() {
    let temp = tempfile::tempdir().unwrap();
    let (daemon_home, config) = fixture(temp.path());
    let directory = config.join("metheus");
    let path = directory.join("vault.key");
    let source = default_source(&daemon_home, &config);

    assert!(matches!(
        source.acquire(KeyUse::Existing),
        Err(ProtectionError::KeyUnavailable)
    ));
    assert!(!config.exists());

    let key = source.acquire(KeyUse::FirstWrite).unwrap();
    assert!(*key == fs::read(&path).unwrap().as_slice());
    assert_eq!(
        fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A previous process may have published the key and exited before committing any ciphertext.
    let restarted = default_source(&daemon_home, &config);
    assert!(*restarted.acquire(KeyUse::FirstWrite).unwrap() == *key);
    assert!(*restarted.acquire(KeyUse::Existing).unwrap() == *key);

    fs::remove_file(&path).unwrap();
    assert!(matches!(
        restarted.acquire(KeyUse::Existing),
        Err(ProtectionError::KeyUnavailable)
    ));
    assert!(!path.exists());
}

#[test]
fn linux_vault_key_uses_the_xdg_config_root_only_when_absolute() {
    let home = || Some(PathBuf::from("/account"));
    assert_eq!(
        config_root(Some(PathBuf::from("/service-config")), || None).unwrap(),
        Path::new("/service-config")
    );
    for xdg in [None, Some(PathBuf::new()), Some(PathBuf::from("relative"))] {
        assert_eq!(
            config_root(xdg, home).unwrap(),
            Path::new("/account/.config")
        );
    }
}

#[test]
fn linux_vault_key_competing_writers_share_the_published_key() {
    let temp = tempfile::tempdir().unwrap();
    let (daemon_home, config) = fixture(temp.path());
    let source = default_source(&daemon_home, &config);
    let ready = Barrier::new(4);
    let keys = thread::scope(|scope| {
        let writers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    ready.wait();
                    source.acquire(KeyUse::FirstWrite).unwrap()
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|writer| writer.join().unwrap())
            .collect::<Vec<_>>()
    });
    let directory = config.join("metheus");
    let persisted = fs::read(directory.join("vault.key")).unwrap();
    assert!(keys.iter().all(|key| key.as_slice() == persisted));
    assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
}

#[test]
fn linux_vault_key_rejects_a_default_redirected_into_daemon_home() {
    let temp = tempfile::tempdir().unwrap();
    let (daemon_home, config) = fixture(temp.path());
    let target = daemon_home.join("redirected");
    fs::create_dir(&target).unwrap();
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    symlink(&target, &config).unwrap();

    assert!(matches!(
        LinuxKeyFile::select_in(&daemon_home, &config),
        Err(ProtectionError::KeyPathInvalid)
    ));
    assert!(!target.join("metheus").exists());

    fs::remove_file(&config).unwrap();
    let source = default_source(&daemon_home, &config);
    symlink(&target, &config).unwrap();
    assert!(matches!(
        source.acquire(KeyUse::FirstWrite),
        Err(ProtectionError::KeyPathInvalid)
    ));
    assert!(!target.join("metheus").exists());
}

#[test]
fn linux_vault_key_never_replaces_an_invalid_key_file() {
    let temp = tempfile::tempdir().unwrap();
    let (daemon_home, config) = fixture(temp.path());
    let source = default_source(&daemon_home, &config);
    source.acquire(KeyUse::FirstWrite).unwrap();
    let path = config.join("metheus/vault.key");
    fs::write(&path, b"short key").unwrap();

    assert!(matches!(
        source.acquire(KeyUse::FirstWrite),
        Err(ProtectionError::KeyInvalid)
    ));
    assert_eq!(fs::read(path).unwrap(), b"short key");
}

#[test]
fn linux_vault_key_explicit_read_only_file_takes_precedence() {
    let temp = tempfile::tempdir().unwrap();
    let (daemon_home, config) = fixture(temp.path());
    default_source(&daemon_home, &config)
        .acquire(KeyUse::FirstWrite)
        .unwrap();
    let explicit = temp.path().join("external.key");
    let bytes = [0x52; 32];
    fs::write(&explicit, bytes).unwrap();
    fs::set_permissions(&explicit, fs::Permissions::from_mode(0o400)).unwrap();

    let source = KeySource::select(&daemon_home, Some(&explicit));
    assert!(*source.acquire(KeyUse::FirstWrite).unwrap() == bytes);
    assert_eq!(
        fs::metadata(&explicit).unwrap().permissions().mode() & 0o777,
        0o400
    );

    fs::remove_file(&explicit).unwrap();
    let restarted = KeySource::select(&daemon_home, Some(&explicit));
    assert!(matches!(
        restarted.acquire(KeyUse::FirstWrite),
        Err(ProtectionError::KeyUnavailable)
    ));
    assert!(!explicit.exists());
}
