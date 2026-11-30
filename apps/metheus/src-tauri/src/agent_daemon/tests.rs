use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use metheus_daemon_instance::{health_proof, token_digest, SERVICE};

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
fn local_launch_rejects_an_invalid_linear_staging_origin() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let daemon = launcher(fixture.path(), &directory);
    daemon.root().unwrap().initialize(|_| Ok(())).unwrap();
    fs::write(
        directory.join("config.toml"),
        "linear_staging_broker_origin = \"http://127.0.0.1\"\n",
    )
    .unwrap();
    assert!(daemon
        .start_if_needed(true)
        .unwrap_err()
        .contains("linear_staging_broker_origin_must_be_https_origin"));
    assert!(daemon.child.lock().unwrap().is_none());
}

#[test]
fn a_listener_reporting_the_expected_id_with_invalid_or_stale_proof_receives_no_token() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("instance");
    let daemon = launcher(fixture.path(), &directory);
    let root = daemon.root().unwrap();
    root.initialize(|_| Ok(())).unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    configure(&directory, address.port());
    let instance = root.open().unwrap();
    let id = instance.id;
    let stale = health_proof(
        token_digest(&instance.token),
        id,
        address.port(),
        &random_challenge().unwrap(),
    )
    .unwrap();
    let server = std::thread::spawn(move || {
        for proof in ["wrong", stale.as_str(), "wrong"] {
            let (stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                assert!(!line.is_empty());
                request.push_str(&line);
            }
            assert!(request.starts_with("GET /health?challenge="));
            assert!(!request.to_ascii_lowercase().contains("authorization"));
            let body = serde_json::json!({"service": SERVICE, "instanceId": id, "proof": proof});
            write!(
                reader.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.to_string().len()
            )
            .unwrap();
            let mut unexpected = String::new();
            assert_eq!(
                reader.read_line(&mut unexpected).unwrap(),
                0,
                "unexpected request: {unexpected}"
            );
        }
    });
    tauri::async_runtime::block_on(async {
        assert_eq!(
            daemon.wait_for_daemon(address).await.unwrap_err(),
            UNVERIFIED
        );
        assert_eq!(
            daemon
                .connect_saved_listener(id, &format!("http://{address}"))
                .await
                .err()
                .unwrap(),
            UNVERIFIED
        );
        assert_eq!(
            daemon.pairing_code("Metheus").await.err().unwrap(),
            UNVERIFIED
        );
    });
    server.join().unwrap();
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
        .initialize(|_| Ok(()))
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
            "listen_port = {port}\nworkspace = {}\nhost_tools_enabled = true\nlinear_staging_broker_origin = \"https://broker.invalid\"\n",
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
        attached.connect_saved_listener(id, &origin).await.unwrap();
        assert!(attached
            .connect_saved_listener(Uuid::nil(), &origin)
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
        let mut session = attached.connect_saved_listener(id, &origin).await.unwrap();
        let instance = attached.root().unwrap().open().unwrap();
        let devices: serde_json::Value = session
            .request(
                Request::get("/api/devices/paired").header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", instance.token.as_str()),
                ),
                Bytes::new(),
                "the daemon refused to list paired devices",
            )
            .await
            .unwrap();
        assert_eq!(
            devices["devices"][0]["name"],
            format!("Metheus ({})", std::env::consts::OS)
        );
        let bearer = format!("Bearer {}", paired.token);
        let permissions: serde_json::Value = session
            .request(
                Request::get("/settings/bot-permissions").header(header::AUTHORIZATION, &bearer),
                Bytes::new(),
                "the daemon refused to read bot permissions",
            )
            .await
            .unwrap();
        assert_eq!(permissions["mode"], "automatic_review");
        let catalog: Vec<serde_json::Value> = session
            .request(
                Request::get("/settings/mcp").header(header::AUTHORIZATION, &bearer),
                Bytes::new(),
                "the daemon refused to read the MCP catalog",
            )
            .await
            .unwrap();
        let official = &catalog
            .iter()
            .find(|app| app["official"]["serviceId"] == "linear")
            .unwrap()["official"];
        assert_eq!(official["stagingValidation"], true);
        assert!(official.get("setupReason").is_none());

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

        let mut session = attached.connect_saved_listener(id, &origin).await.unwrap();
        tokio::time::timeout(REQUEST_TIMEOUT, async {
            let mut response = session
                .send(
                    Request::get("/api/desktop-tools").header(
                        header::AUTHORIZATION,
                        format!("Bearer {}", manually_paired.token),
                    ),
                    Bytes::new(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), hyper::StatusCode::OK);
            let mut event = Vec::new();
            while !event.contains(&b'\n') {
                let frame = response.body_mut().frame().await.unwrap().unwrap();
                if let Ok(bytes) = frame.into_data() {
                    event.extend_from_slice(&bytes);
                }
            }
            assert!(event.starts_with(b"event: ready\n"));
        })
        .await
        .unwrap();
    });
}
