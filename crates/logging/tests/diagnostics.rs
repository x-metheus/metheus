use std::{fs, panic, process::Command};

use metheus_logging::Diagnostics;
use serde_json::{Value, json};

#[test]
fn panic_hook_overwrites_the_last_panic_and_a_new_process_reads_it() {
    const DIRECTORY: &str = "METHEUS_TEST_PANIC_DIRECTORY";
    const VERSION: &str = "METHEUS_TEST_PANIC_VERSION";
    if let Some(directory) = std::env::var_os(DIRECTORY) {
        let directory = std::path::PathBuf::from(directory);
        let diagnostics = Diagnostics::new(Some(&directory));
        if let Ok(version) = std::env::var(VERSION) {
            diagnostics.install_panic_hook(&version);
            let line = line!() + 1;
            let _ = panic::catch_unwind(|| panic!("fixture private panic payload"));
            let panic = diagnostics.last_panic().expect("read the recorded panic");
            assert_eq!(panic.version, version);
            assert_eq!(
                panic.location,
                format!("crates/logging/tests/diagnostics.rs:{line}")
            );
        } else {
            let panic = diagnostics.last_panic().expect("read panic across restart");
            assert_eq!(panic.version, "2.0.0");
        }
        return;
    }

    let profile = tempfile::tempdir().expect("create a temporary profile");
    let directory = profile.path().join("data");
    let run = |version: Option<&str>| {
        let mut child = Command::new(std::env::current_exe().expect("locate test executable"));
        child
            .args([
                "--exact",
                "panic_hook_overwrites_the_last_panic_and_a_new_process_reads_it",
            ])
            .env(DIRECTORY, &directory)
            .env_remove(VERSION);
        if let Some(version) = version {
            child.env(VERSION, version);
        }
        let output = child.output().expect("run scripted panic handler");
        assert!(output.status.success(), "{output:?}");
    };
    run(Some("1.0.0"));
    run(Some("2.0.0"));
    run(None);

    let record = fs::read(directory.join("last-panic.json")).expect("read the last panic file");
    let mut panic: Value = serde_json::from_slice(&record).expect("parse the last panic record");
    let timestamp = panic.as_object_mut().unwrap().remove("timestamp").unwrap();
    let timestamp = timestamp.as_str().unwrap();
    assert!(timestamp.ends_with('Z'));
    assert!(chrono::DateTime::parse_from_rfc3339(timestamp).is_ok());
    let location = panic["location"].as_str().unwrap();
    assert!(location.starts_with("crates/logging/tests/diagnostics.rs:"));
    assert_eq!(panic, json!({ "version": "2.0.0", "location": location }));
}

#[test]
fn panic_file_accepts_only_workspace_source_locations() {
    let profile = tempfile::tempdir().expect("create a temporary profile");
    let file = profile.path().join("last-panic.json");
    let diagnostics = Diagnostics::new(Some(profile.path()));
    for (location, expected) in [
        (
            "apps/agent-daemon/src/main.rs:12",
            "apps/agent-daemon/src/main.rs:12",
        ),
        (
            r"crates\logging\src\lib.rs:25",
            "crates/logging/src/lib.rs:25",
        ),
        (
            "/Users/private/workspace/apps/agent-daemon/src/main.rs:12",
            "redacted",
        ),
        ("/home/private/src/main.rs:12", "redacted"),
        (r"C:\Users\private\src\main.rs:12", "redacted"),
        (r"\\server\Users\private\src\main.rs:12", "redacted"),
        (".cargo/registry/src/package/lib.rs:12", "redacted"),
        ("/rustc/abc/library/std/src/lib.rs:12", "redacted"),
        ("apps/agent-daemon/../../src/main.rs:12", "redacted"),
        ("crates/logging/.cargo/src/main.rs:12", "redacted"),
        ("external/src/lib.rs:12", "redacted"),
        ("apps/agent-daemon/src/main.rs:private", "redacted"),
    ] {
        fs::write(
            &file,
            serde_json::to_vec(&json!({
                "version": "private version",
                "location": location,
                "timestamp": "2026-01-02T01:00:00+01:00",
                "message": "private panic payload"
            }))
            .unwrap(),
        )
        .expect("seed the last panic file");
        let panic = diagnostics.last_panic().expect("read the seeded panic");
        assert_eq!(panic.location, expected, "input {location:?}");
        assert_eq!(panic.version, "invalid");
        assert_eq!(panic.timestamp, "2026-01-02T00:00:00Z");
    }
}
