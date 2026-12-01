use std::net::TcpListener;
use std::path::Path;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener as AsyncTcpListener;

use super::*;

struct StopOnDrop(LocalDaemon);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if let Ok(Some(process)) = self.0.child.get_mut() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

fn launcher(profile: &Path, home: &Path) -> LocalDaemon {
    LocalDaemon::new(profile.into(), None, DaemonHome::at(home), None)
}

fn configure(home: &Path, port: u16) {
    fs::write(home.join("config.toml"), format!("listen_port = {port}\n")).unwrap();
}

fn available_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn an_unselected_or_disabled_local_launch_leaves_the_daemon_home_alone() {
    let profile = tempfile::tempdir().unwrap();
    let home = profile.path().join(".metheus");
    let daemon = launcher(profile.path(), &home);
    assert!(daemon
        .start_if_needed(LaunchIntent::Reconnect)
        .unwrap()
        .is_none());
    assert!(!home.exists());

    fs::create_dir(&home).unwrap();
    configure(&home, available_port());
    daemon.set_autostart(false).unwrap();
    assert!(daemon
        .start_if_needed(LaunchIntent::Pair)
        .unwrap()
        .is_none());
    assert_eq!(fs::read_dir(home).unwrap().count(), 1);
}

#[test]
fn local_launch_rejects_an_unknown_config_setting() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let daemon = launcher(fixture.path(), &directory);
    fs::create_dir(&directory).unwrap();
    fs::write(directory.join("config.toml"), "unknown_setting = true\n").unwrap();
    assert!(daemon
        .start_if_needed(LaunchIntent::Pair)
        .unwrap_err()
        .contains("daemon_config_invalid_toml"));
    assert!(daemon.child.lock().unwrap().is_none());
}

async fn report_health(listener: &AsyncTcpListener, service: &str, id: Uuid) {
    let (stream, _) = tokio::time::timeout(REQUEST_TIMEOUT * 2, listener.accept())
        .await
        .expect("expected health connection before deadline")
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    tokio::time::timeout(REQUEST_TIMEOUT, reader.read_line(&mut line))
        .await
        .expect("health request line")
        .unwrap();
    assert_eq!(line.trim_end(), "GET /health HTTP/1.1");
    loop {
        line.clear();
        let read = tokio::time::timeout(REQUEST_TIMEOUT, reader.read_line(&mut line))
            .await
            .expect("health request header")
            .unwrap();
        assert_ne!(read, 0);
        if line == "\r\n" {
            break;
        }
        assert!(
            !line.to_ascii_lowercase().starts_with("authorization:"),
            "the health request carried authorization"
        );
    }
    let body = serde_json::json!({"service": service, "instanceId": id}).to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    reader
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
}

#[test]
fn a_listener_with_a_mismatched_health_identity_receives_no_settings_token() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let daemon = launcher(fixture.path(), &directory);
    fs::create_dir(&directory).unwrap();
    let id = Uuid::new_v4();
    fs::write(directory.join("instance-id"), id.to_string()).unwrap();
    fs::write(directory.join("settings-token"), "fixture-token").unwrap();
    tauri::async_runtime::block_on(async {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        configure(&directory, address.port());
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                report_health(&listener, SERVICE, Uuid::nil()).await;
            }
            report_health(&listener, "unrelated-service", id).await;
            listener
        });
        assert_eq!(
            daemon.wait_for_daemon(address).await.unwrap_err(),
            UNVERIFIED
        );
        assert_eq!(
            daemon
                .verified_client(id, &local_origin(address))
                .await
                .unwrap_err(),
            UNVERIFIED
        );
        for _ in 0..2 {
            assert_eq!(
                daemon.pairing_code("Metheus").await.err().unwrap(),
                UNVERIFIED
            );
        }
        let listener = tokio::time::timeout(REQUEST_TIMEOUT * 2, server)
            .await
            .expect("mock health server finished")
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err(),
            "the launcher sent a request after rejecting health"
        );
    });
}

#[test]
fn an_offline_replacement_is_detected_with_autostart_disabled() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join(".metheus");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("instance-id"), Uuid::new_v4().to_string()).unwrap();
    let port = available_port();
    configure(&home, port);
    let daemon = LocalDaemon::new(
        fixture.path().into(),
        None,
        DaemonHome::at(home),
        Some((Uuid::nil(), format!("http://127.0.0.1:{port}"))),
    );
    daemon.set_autostart(false).unwrap();

    let error = daemon.start_if_needed(LaunchIntent::Reconnect).unwrap_err();
    assert!(error.contains("Pair this desktop again"));
}

#[test]
fn a_reinitialized_local_instance_prompts_the_desktop_to_pair_again() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    fs::create_dir(&directory).unwrap();
    let saved = Uuid::new_v4();
    fs::write(directory.join("instance-id"), saved.to_string()).unwrap();
    fs::rename(&directory, fixture.path().join("old")).unwrap();
    fs::create_dir(&directory).unwrap();
    let replacement = Uuid::new_v4();
    fs::write(directory.join("instance-id"), replacement.to_string()).unwrap();
    tauri::async_runtime::block_on(async {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        configure(&directory, address.port());
        let daemon = LocalDaemon::new(
            fixture.path().into(),
            None,
            DaemonHome::at(directory),
            Some((saved, local_origin(address))),
        );
        let server = tokio::spawn(async move {
            report_health(&listener, SERVICE, replacement).await;
            report_health(&listener, SERVICE, replacement).await;
        });
        let Err(error) = daemon.readiness(address, LaunchIntent::Reconnect).await else {
            panic!("the replacement instance was accepted as the saved instance")
        };
        assert!(error.contains("Pair this desktop again"));
        assert!(
            !daemon
                .readiness(address, LaunchIntent::Pair)
                .await
                .unwrap()
                .unwrap()
                .attached
        );
        tokio::time::timeout(REQUEST_TIMEOUT * 2, server)
            .await
            .expect("replacement health server finished")
            .unwrap();
    });
}

#[cfg(unix)]
#[test]
fn daemon_stderr_reaches_the_original_sink_after_the_launcher_exits() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    const PROFILE: &str = "METHEUS_TEST_DAEMON_STDERR_PROFILE";
    if let Some(profile) = std::env::var_os(PROFILE) {
        let profile = PathBuf::from(profile);
        launcher(&profile, &profile.join(".metheus"))
            .start_if_needed(LaunchIntent::Pair)
            .unwrap();
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join(".metheus");
    fs::create_dir(&directory).unwrap();
    configure(&directory, available_port());
    let fixture = profile.path().join("stderr-fixture");
    fs::write(
        &fixture,
        r#"#!/bin/sh
while [ ! -f "$METHEUS_TEST_DAEMON_STDERR_PROFILE/launcher-exited" ]; do
    [ -d "$METHEUS_TEST_DAEMON_STDERR_PROFILE" ] || exit 1
    sleep 0.02
done
printf 'daemon fallback after launcher exit\n' >&2
"#,
    )
    .unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    let mut parent = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "agent_daemon::tests::daemon_stderr_reaches_the_original_sink_after_the_launcher_exits",
        ])
        .env(PROFILE, profile.path())
        .env("METHEUS_AGENT_DAEMON_BIN", fixture)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(parent.wait().unwrap().success());
    fs::write(profile.path().join("launcher-exited"), []).unwrap();
    let mut stderr = String::new();
    parent
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(stderr, "daemon fallback after launcher exit\n");
}

#[test]
#[ignore = "set METHEUS_AGENT_DAEMON_BIN to a locally built daemon"]
fn native_launcher_starts_and_attaches_to_the_selected_instance() {
    const PROFILE: &str = "METHEUS_TEST_NATIVE_LAUNCHER_PROFILE";
    let Some(profile) = std::env::var_os(PROFILE).map(PathBuf::from) else {
        let profile = tempfile::tempdir().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "agent_daemon::tests::native_launcher_starts_and_attaches_to_the_selected_instance",
            ])
            .env(PROFILE, profile.path())
            .env("HOME", profile.path())
            .env("USERPROFILE", profile.path())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "isolated native launcher test failed: {status}"
        );
        return;
    };
    let directory = profile.join(".metheus");
    fs::create_dir(&directory).unwrap();
    let owner = StopOnDrop(LocalDaemon::new(
        profile.join("owner"),
        None,
        DaemonHome::default_home(),
        None,
    ));
    let port = available_port();
    let workspace = profile.join("shared-workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(
        directory.join("config.toml"),
        format!(
            "listen_port = {port}\nworkspace = {}\nhost_tools_enabled = true\n",
            serde_json::to_string(&workspace).unwrap()
        ),
    )
    .unwrap();
    tauri::async_runtime::block_on(async {
        let address = owner
            .0
            .start_if_needed(LaunchIntent::Pair)
            .unwrap()
            .unwrap();
        let id = owner.0.wait_for_daemon(address).await.unwrap().unwrap();
        assert_eq!(address.port(), port);
        assert_eq!(
            fs::read_to_string(directory.join("instance-id")).unwrap(),
            id.to_string()
        );
        let settings_token = fs::read_to_string(directory.join("settings-token")).unwrap();
        assert!(directory.join("metheus.sqlite3").is_file());
        assert!(fs::read_to_string(directory.join("logs/agent-daemon.log"))
            .unwrap()
            .contains("Agent Daemon ready"));

        let attached = launcher(&profile.join("attached"), &directory);
        attached.set_autostart(false).unwrap();
        assert_eq!(
            attached.start_if_needed(LaunchIntent::Pair).unwrap(),
            Some(address)
        );
        assert_eq!(attached.wait_for_daemon(address).await.unwrap(), Some(id));
        assert!(attached.child.lock().unwrap().is_none());
        let origin = format!("http://{address}");
        attached.verified_client(id, &origin).await.unwrap();
        assert!(attached
            .verified_client(Uuid::nil(), &origin)
            .await
            .is_err());

        let pairing = attached.pairing_code("Metheus").await.unwrap();
        assert_eq!(pairing.local_instance_id, Some(id));
        let paired = attached
            .exchange_pairing_code(
                &pairing.service_url,
                &pairing.code,
                pairing.local_instance_id,
            )
            .await
            .unwrap();
        assert_eq!(paired.local_instance_id, Some(id));
        let client = attached.verified_client(id, &origin).await.unwrap();
        let devices: serde_json::Value = request_json(
            client
                .get(format!("{origin}/api/devices/paired"))
                .bearer_auth(settings_token),
            "the daemon refused to list paired devices",
        )
        .await
        .unwrap();
        assert_eq!(
            devices["devices"][0]["name"],
            format!("Metheus ({})", std::env::consts::OS)
        );
        let permissions: serde_json::Value = request_json(
            client
                .get(format!("{origin}/settings/bot-permissions"))
                .bearer_auth(&paired.token),
            "the daemon refused to read bot permissions",
        )
        .await
        .unwrap();
        assert_eq!(permissions["mode"], "automatic_review");
        let catalog: Vec<serde_json::Value> = request_json(
            client
                .get(format!("{origin}/settings/mcp"))
                .bearer_auth(&paired.token),
            "the daemon refused to read the MCP catalog",
        )
        .await
        .unwrap();
        assert!(catalog
            .iter()
            .any(|app| app["official"]["setupReason"].is_string()));

        let mut child = owner.0.child.lock().unwrap().take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        *owner.0.child.lock().unwrap() = Some(
            LocalDaemon::command()
                .unwrap()
                .current_dir(&profile)
                .spawn()
                .unwrap(),
        );
        assert_eq!(owner.0.wait_for_daemon(address).await.unwrap(), Some(id));
        let code = owner
            .0
            .pairing_code("Standalone desktop")
            .await
            .unwrap()
            .code;
        let manually_paired = attached
            .exchange_pairing_code(&origin, &code, None)
            .await
            .unwrap();
        assert_eq!(manually_paired.local_instance_id, Some(id));
        assert!(attached.child.lock().unwrap().is_none());

        let client = attached.verified_client(id, &origin).await.unwrap();
        tokio::time::timeout(REQUEST_TIMEOUT, async {
            let mut response = client
                .get(format!("{origin}/api/desktop-tools"))
                .bearer_auth(&manually_paired.token)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            let mut event = Vec::new();
            while !event.contains(&b'\n') {
                let chunk = response.chunk().await.unwrap().unwrap();
                event.extend_from_slice(&chunk);
            }
            assert!(event.starts_with(b"event: ready\n"));
        })
        .await
        .unwrap();
    });
}
