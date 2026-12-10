use std::fs;

use metheus_private_fs::{Cleanup, FileLease, open_absolute_dir, sweep};

const DAEMON: Cleanup = Cleanup::OverwriteFields {
    prefix: "field-",
    max_bytes: 3,
};
const DESKTOP: Cleanup = Cleanup::TruncateWritten { max_bytes: 3 };
const EXECUTION_PREFIX: &str = "execution-";

#[test]
fn private_lease_refuses_existing_field_and_removes_files_on_drop() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let dir = open_absolute_dir(&root).unwrap();
    for (name, cleanup) in [("field-1", DAEMON), ("1", DESKTOP)] {
        let mut lease = FileLease::new(&dir, &root, EXECUTION_PREFIX, cleanup).unwrap();
        let path = lease.write(name, "fixture credential").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "fixture credential");
        assert!(lease.write(name, "replacement").is_err());
        assert!(lease.write("../outside", "replacement").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(lease.path()), 0o700);
            assert_eq!(mode(&path), 0o600);
        }
        let directory = lease.path().to_owned();
        let nested = directory.join("nested/child");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("file"), "nested fixture").unwrap();
        drop(lease);
        assert!(!directory.exists(), "lease did not remove {directory:?}");
    }
}

#[cfg(unix)]
#[test]
fn dropping_a_lease_preserves_a_replacement_directory() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let dir = open_absolute_dir(&root).unwrap();
    let mut lease = FileLease::new(&dir, &root, EXECUTION_PREFIX, DESKTOP).unwrap();
    lease.write("1", "fixture credential").unwrap();
    let original = lease.path().to_owned();
    let moved = root.join("moved");
    fs::rename(&original, &moved).unwrap();
    fs::create_dir_all(original.join("nested")).unwrap();
    let retained = original.join("nested/file");
    fs::write(&retained, "keep fixture").unwrap();

    drop(lease);

    assert_eq!(fs::read_to_string(retained).unwrap(), "keep fixture");
    assert!(!moved.exists());
}

#[cfg(unix)]
#[test]
fn sweep_bounds_overwrites_and_never_overwrites_aliased_files() {
    use std::io::Read as _;
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap().join("credentials");
    let stale = root.join("execution-stale");
    let outside = fixture.path().join("keep");
    fs::create_dir_all(&stale).unwrap();
    fs::write(&outside, "outside fixture").unwrap();
    symlink(&outside, stale.join("field-symlink")).unwrap();
    fs::hard_link(&outside, stale.join("field-hardlink")).unwrap();
    let ordinary = stale.join("field-0");
    fs::write(&ordinary, "fixture").unwrap();
    let mut held = fs::File::open(&ordinary).unwrap();
    let outside_dir = outside.parent().unwrap();
    let alias = root.join("execution-alias");
    symlink(outside_dir, &alias).unwrap();
    symlink(outside_dir, stale.join("nested-alias")).unwrap();
    assert!(open_absolute_dir(&alias).is_err());

    let dir = open_absolute_dir(&root).unwrap();
    sweep(&dir, EXECUTION_PREFIX, DAEMON).unwrap();
    let mut bytes = Vec::new();
    held.read_to_end(&mut bytes).unwrap();
    assert_eq!(
        bytes, b"\0\0\0ture",
        "overwrite must stop at the byte limit"
    );
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside fixture");
    assert!(!stale.exists());
    assert!(fs::symlink_metadata(&alias).is_err());
}

#[cfg(windows)]
#[test]
fn sweep_removes_a_nested_junction_and_preserves_its_target() {
    use std::process::Command;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let stale = root.join("execution-stale");
    let target = root.join("target");
    fs::create_dir_all(stale.join("nested")).unwrap();
    fs::create_dir_all(target.join("workspace")).unwrap();
    let retained = target.join("field-0");
    fs::write(&retained, "keep fixture").unwrap();
    let output = Command::new("cmd.exe")
        .args([
            "/d",
            "/c",
            "mklink",
            "/J",
            r"execution-stale\nested\junction",
            "target",
        ])
        .current_dir(fixture.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mklink failed with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        fs::read_to_string(stale.join("nested/junction/field-0")).unwrap(),
        "keep fixture",
    );

    let aliased_workspace = stale.join("nested/junction/workspace");
    assert!(
        aliased_workspace.is_dir(),
        "junction must lead to the workspace fixture"
    );
    assert!(open_absolute_dir(&aliased_workspace).is_err());

    sweep(&open_absolute_dir(&root).unwrap(), EXECUTION_PREFIX, DAEMON).unwrap();

    assert!(!stale.exists());
    assert_eq!(fs::read_to_string(retained).unwrap(), "keep fixture");
}

#[test]
fn desktop_sweep_only_removes_execution_directories() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let stale = root.join("execution-stale");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("1"), "stale fixture").unwrap();
    let retained = root.join("execution-file");
    fs::write(&retained, "keep fixture").unwrap();

    sweep(
        &open_absolute_dir(&root).unwrap(),
        EXECUTION_PREFIX,
        DESKTOP,
    )
    .unwrap();

    assert!(!stale.exists());
    assert_eq!(fs::read_to_string(&retained).unwrap(), "keep fixture");
}

#[test]
fn desktop_lease_truncates_the_original_file_after_rename() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let mut lease = FileLease::new(
        &open_absolute_dir(&root).unwrap(),
        &root,
        EXECUTION_PREFIX,
        DESKTOP,
    )
    .unwrap();
    let path = lease.write("1", "fixture credential").unwrap();
    let moved = root.join("renamed");
    fs::rename(path, &moved).unwrap();
    drop(lease);
    assert_eq!(fs::metadata(&moved).unwrap().len(), 0);
}
