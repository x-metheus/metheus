use std::fs;
use std::process::Command;

use cap_std::ambient_authority;
use metheus_daemon_instance::DaemonHome;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED,
};
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;

use super::super::super::publication::StagingCleanupError;
use super::super::super::windows_security::{LocalAllocation, wide_string};
use super::super::{ExternalKeyFile, ProtectionError, export_from};
use super::*;

#[test]
fn export_creates_a_private_file_that_the_explicit_source_can_read() {
    let profile = tempfile::tempdir().expect("temporary profile");
    let home = DaemonHome::at(profile.path().join(".metheus"))
        .expect("Daemon Home")
        .lock()
        .expect("lock Daemon Home");
    let destination = profile.path().join("vault.key");
    let key = [0xe3; 32];
    export_from(&home, &destination, || Ok(MasterKey::new(key))).expect("export Vault key");
    let source = ExternalKeyFile::select(home.path(), &destination).expect("explicit source");
    assert!(*source.load().expect("read exported key") == key);
    assert_owner_only(&destination);

    let result = export_from(&home, &destination, || {
        panic!("a destination collision must fail before loading the key")
    });
    assert!(result.is_err());
    assert!(*source.load().expect("read original export") == key);
}

#[test]
fn export_keeps_a_file_created_at_the_destination_during_transfer() {
    let profile = tempfile::tempdir().expect("temporary profile");
    let home = DaemonHome::at(profile.path().join(".metheus"))
        .expect("Daemon Home")
        .lock()
        .expect("lock Daemon Home");
    let destination = profile.path().join("vault.key");

    let result = export_from(&home, &destination, || {
        fs::write(&destination, b"existing fixture").expect("create competing file");
        Ok(MasterKey::new([0xe3; 32]))
    });
    assert!(matches!(
        result.expect_err("no replacement").downcast_ref::<io::Error>(),
        Some(error) if error.kind() == io::ErrorKind::AlreadyExists
    ));
    assert_eq!(
        fs::read(destination).expect("read destination"),
        b"existing fixture"
    );
    assert_eq!(
        fs::read_dir(profile.path()).expect("list profile").count(),
        2
    );
}

#[test]
fn export_reports_file_left_behind_when_delete_disposition_fails() {
    let profile = tempfile::tempdir().expect("temporary profile");
    let directory =
        Dir::open_ambient_dir(profile.path(), ambient_authority()).expect("open profile");
    let destination = profile.path().join("vault.key");
    fs::write(&destination, b"existing fixture").expect("create competing file");
    let staging_name = ".vault-key-cleanup-test.tmp";
    let staging = profile.path().join(staging_name);
    let security = OwnerSecurity::for_sid(&account_sid().expect("current account SID"))
        .expect("owner-only permissions");
    let marker = b"credential vault cleanup fixture";
    let mut file =
        create_private(&directory, staging_name, &security).expect("create staging file");
    file.write_all(marker).expect("write synthetic key");
    let published = RenameInformation::new(OsStr::new("vault.key"))
        .unwrap()
        .publish(&file);
    assert_eq!(
        published.as_ref().unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    drop(file);

    // A handle opened without DELETE access makes the real disposition call fail.
    let read_only = File::open(&staging).expect("open staging file without DELETE access");
    let error = finish_publication(published, staging_name.to_owned(), |_| {
        delete_on_close(&read_only)
    })
    .expect_err("failed cleanup must override the publication result");
    drop(read_only);
    let cleanup = StagingCleanupError::from_io_error(&error).expect("distinct cleanup failure");
    assert!(cleanup.to_string().contains(staging_name));
    assert!(
        !cleanup
            .to_string()
            .contains(std::str::from_utf8(marker).unwrap())
    );
    assert!(fs::read(&staging).unwrap() == marker);
    assert_owner_only(&staging);
    assert_eq!(fs::read(&destination).unwrap(), b"existing fixture");
}

#[test]
fn export_rejects_a_junction_into_daemon_home_before_loading_the_key() {
    let profile = tempfile::tempdir().expect("temporary profile");
    let home = DaemonHome::at(profile.path().join(".metheus"))
        .expect("Daemon Home")
        .lock()
        .expect("lock Daemon Home");
    let junction = profile.path().join("junction");
    let output = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/j"])
        .arg(&junction)
        .arg(home.path())
        .output()
        .expect("run mklink to create a Windows junction");
    assert!(output.status.success(), "mklink failed: {output:?}");

    let result = export_from(&home, &junction.join("vault.key"), || {
        panic!("a destination redirected into Daemon Home must fail before loading the key")
    });
    assert!(matches!(
        result
            .expect_err("inside-home destination")
            .downcast_ref::<ProtectionError>(),
        Some(ProtectionError::KeyPathInvalid)
    ));
    let key_in_home = home.path().join("vault.key");
    assert!(!key_in_home.exists());
    fs::write(&key_in_home, [0xe3; 32]).expect("seed a key inside Daemon Home");
    assert!(matches!(
        ExternalKeyFile::select(home.path(), &junction.join("vault.key")),
        Err(ProtectionError::KeyPathInvalid)
    ));
    fs::remove_dir(junction).expect("remove test junction");
}

fn assert_owner_only(destination: &Path) {
    let file = File::open(destination).expect("open exported key for ACL inspection");
    let mut owner = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    let mut control = 0;
    let mut revision = 0;
    let mut ace = ptr::null_mut();
    let sid = wide_string(&account_sid().expect("current account SID"));
    let mut expected_owner = ptr::null_mut();

    // SAFETY: The file remains open. The returned owner, ACL and ACE are borrowed
    // from the descriptor's allocation. Each successful Win32 allocation is
    // immediately transferred to a guard.
    unsafe {
        assert_eq!(
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            ),
            ERROR_SUCCESS
        );
        let descriptor = LocalAllocation::new(descriptor).expect("allocated descriptor");
        assert_ne!(ConvertStringSidToSidW(sid.as_ptr(), &mut expected_owner), 0);
        let expected_owner = LocalAllocation::new(expected_owner).expect("allocated SID");
        assert!(!owner.is_null() && !dacl.is_null());
        assert_ne!(EqualSid(owner, expected_owner.as_ptr()), 0);
        assert_ne!(
            GetSecurityDescriptorControl(descriptor.as_ptr(), &mut control, &mut revision),
            0
        );
        assert_ne!(control & SE_DACL_PROTECTED, 0);
        assert_eq!((*dacl).AceCount, 1);
        assert_ne!(GetAce(dacl, 0, &mut ace), 0);
        assert!(!ace.is_null());
        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
        assert_eq!(u32::from((*ace).Header.AceType), ACCESS_ALLOWED_ACE_TYPE);
        assert_ne!(
            EqualSid(
                ptr::addr_of_mut!((*ace).SidStart).cast(),
                expected_owner.as_ptr()
            ),
            0
        );
    }
}
