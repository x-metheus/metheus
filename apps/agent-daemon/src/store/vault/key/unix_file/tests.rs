use std::fs as std_fs;

#[cfg(target_os = "macos")]
use std::process::Command;

use cap_std::ambient_authority;

use super::super::publication::StagingCleanupError;
use super::*;

#[test]
fn publication_collision_preserves_destination_and_cleans_staging_file() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let directory = Dir::open_ambient_dir(&parent, ambient_authority()).unwrap();
    let destination = parent.join("vault.key");
    std_fs::write(&destination, b"existing fixture").unwrap();

    let result = write_private(&directory, &destination, &MasterKey::new([0x73; 32]));
    #[cfg(target_os = "linux")]
    assert!(result.is_ok(), "Linux should use the winner: {result:?}");
    #[cfg(target_os = "macos")]
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std_fs::read(&destination).unwrap(), b"existing fixture");
    assert_eq!(std_fs::read_dir(&parent).unwrap().count(), 1);
    assert!(remove_staging(&directory, ".vault-key-absent.tmp").is_ok());
}

#[test]
fn publication_collision_reports_failed_cleanup_and_leaves_private_staging_file() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let directory = Dir::open_ambient_dir(&parent, ambient_authority()).unwrap();
    let destination = parent.join("vault.key");
    std_fs::write(&destination, b"existing fixture").unwrap();
    let marker = *b"credential vault cleanup fixture";
    let key = MasterKey::new(marker);
    let mut staging = None;

    let error = publish(&directory, &destination, &key, |name| {
        assert!(name.starts_with(".vault-key-") && name.ends_with(".tmp"));
        staging = Some(parent.join(name));
        // Linux failure injection is independent of the test user's privileges.
        #[cfg(target_os = "linux")]
        {
            Err(io::ErrorKind::PermissionDenied.into())
        }
        #[cfg(target_os = "macos")]
        {
            let path = parent.join(name);
            let set_flag = |flag| {
                assert!(
                    Command::new("/usr/bin/chflags")
                        .arg(flag)
                        .arg(&path)
                        .status()
                        .unwrap()
                        .success()
                );
            };
            set_flag("uchg");
            let cleanup = remove_staging(&directory, name);
            set_flag("nouchg");
            cleanup
        }
    })
    .unwrap_err();
    let cleanup = StagingCleanupError::from_io_error(&error).expect("distinct cleanup failure");
    let staging = staging.expect("cleanup attempted for the staging file");
    assert!(
        cleanup
            .to_string()
            .contains(staging.file_name().unwrap().to_str().unwrap())
    );
    assert!(
        !cleanup
            .to_string()
            .contains(std::str::from_utf8(&marker).unwrap())
    );
    assert!(std_fs::read(&staging).unwrap() == marker);
    assert_eq!(
        std_fs::metadata(&staging).unwrap().permissions().mode() & 0o777,
        KEY_MODE
    );
    assert_eq!(std_fs::read(&destination).unwrap(), b"existing fixture");
}
