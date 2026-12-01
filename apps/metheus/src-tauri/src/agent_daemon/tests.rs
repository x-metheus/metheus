use std::net::TcpListener;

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

fn launcher(profile: &Path, root: &Path) -> LocalDaemon {
    LocalDaemon::new(profile.into(), None, Ok(Some(root.into())), None)
}

fn configure(root: &Path, port: u16) {
    fs::write(root.join("config.toml"), format!("listen_port = {port}\n")).unwrap();
}

#[test]
fn an_unselected_or_disabled_local_launch_leaves_an_empty_root_alone() {
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().join("instance");
    let daemon = launcher(profile.path(), &root);
    assert!(daemon.start_if_needed(false).unwrap().is_none());
    daemon.set_autostart(false).unwrap();
    assert!(daemon.start_if_needed(true).unwrap().is_none());
    assert!(!root.exists());
}

#[test]
fn local_launch_rejects_an_unknown_config_setting() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let daemon = launcher(fixture.path(), &directory);
    daemon.root().unwrap().initialize().unwrap();
    fs::write(directory.join("config.toml"), "unknown_setting = true\n").unwrap();
    assert!(daemon
        .start_if_needed(true)
        .unwrap_err()
        .contains("instance_config_invalid_toml"));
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
    let root = daemon.root().unwrap();
    root.initialize().unwrap();
    let id = root.open().unwrap().id;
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
fn a_reinitialized_local_instance_prompts_the_desktop_to_pair_again() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let root = Root::resolve(Some(&directory)).unwrap();
    root.initialize().unwrap();
    let saved = root.open().unwrap().id;
    fs::rename(&directory, fixture.path().join("old")).unwrap();
    root.initialize().unwrap();
    let replacement = root.open().unwrap().id;
    assert_ne!(saved, replacement);
    tauri::async_runtime::block_on(async {
        let listener = AsyncTcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        configure(&directory, address.port());
        let daemon = LocalDaemon::new(
            fixture.path().into(),
            None,
            Ok(Some(directory)),
            Some((saved, local_origin(address))),
        );
        let server = tokio::spawn(async move {
            report_health(&listener, SERVICE, replacement).await;
            report_health(&listener, SERVICE, replacement).await;
        });
        let Err(error) = daemon.readiness(address, false).await else {
            panic!("the replacement instance was accepted as the saved instance")
        };
        assert!(error.contains("Pair this desktop again"));
        assert!(
            !daemon
                .readiness(address, true)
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
        launcher(&profile, &profile.join("instance"))
            .start_if_needed(false)
            .unwrap();
        return;
    }
    let profile = tempfile::tempdir().unwrap();
    let directory = profile.path().join("instance");
    Root::resolve(Some(&directory))
        .unwrap()
        .initialize()
        .unwrap();
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    configure(&directory, port);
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
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let owner = StopOnDrop(launcher(&fixture.path().join("owner"), &directory));
    assert!(owner
        .0
        .command(&directory)
        .unwrap()
        .arg("--init")
        .status()
        .unwrap()
        .success());
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let workspace = fixture.path().join("shared-workspace");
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
        let address = owner.0.start_if_needed(true).unwrap().unwrap();
        let id = owner.0.wait_for_daemon(address).await.unwrap().unwrap();
        assert_eq!(address.port(), port);
        assert!(fs::read_to_string(directory.join("logs/agent-daemon.log"))
            .unwrap()
            .contains("Agent Daemon ready"));

        let args = ["--instance-root".into(), directory.as_os_str().to_owned()];
        let attached = LocalDaemon::new(
            fixture.path().join("attached"),
            None,
            explicit_root(&args),
            None,
        );
        attached.set_autostart(false).unwrap();
        assert_eq!(attached.start_if_needed(true).unwrap(), Some(address));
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
        let instance = attached.root().unwrap().open().unwrap();
        let devices: serde_json::Value = request_json(
            client
                .get(format!("{origin}/api/devices/paired"))
                .bearer_auth(instance.token.as_str()),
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
            owner
                .0
                .command(&directory)
                .unwrap()
                .current_dir(fixture.path())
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
