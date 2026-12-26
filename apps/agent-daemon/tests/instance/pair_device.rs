use crate::test_http::TestRequest;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use super::{DEADLINE, configured_home, daemon, listening, occupied_daemon_port};

const ID: &str = "2d62032d-9c0d-4d38-b21d-4762d93e6334";
const TOKEN: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const NAME: &str = "Work \"laptop\" – 東京";

fn command(profile: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_pair-device"));
    command
        .env("HOME", profile)
        .env("USERPROFILE", profile)
        .arg(NAME)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn headers(socket: &mut BufReader<TcpStream>) -> String {
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        assert_ne!(socket.read_line(&mut request).await.unwrap(), 0);
    }
    request
}

async fn respond(socket: &mut BufReader<TcpStream>, body: Value) {
    let body = body.to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}

async fn exchange(serve: impl AsyncFnOnce(BufReader<TcpStream>, &Path)) -> Output {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    fs::write(home.join("instance-id"), ID).unwrap();
    fs::write(home.join("settings-token"), TOKEN).unwrap();
    let listener = occupied_daemon_port(&home);
    listener.set_nonblocking(true).unwrap();
    let listener = TcpListener::from_std(listener).unwrap();
    let child = command(profile.path()).spawn().unwrap();
    timeout(DEADLINE, async {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        let get = headers(&mut socket).await;
        assert!(get.starts_with("GET /health HTTP/1.1\r\n"));
        assert!(!get.contains(TOKEN));
        assert!(!get.to_ascii_lowercase().contains("authorization:"));
        serve(socket, &home).await;
        let output = child.wait_with_output().await.unwrap();
        assert!(matches!(
            listener.into_std().unwrap().accept(),
            Err(e) if e.kind() == ErrorKind::WouldBlock
        ));
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains(TOKEN));
        }
        output
    })
    .await
    .expect("pair-device deadline")
}

fn health() -> Value {
    json!({"service":"metheus-agent-daemon", "instanceId":ID, "protocolVersion": metheus_protocol::PROTOCOL_VERSION})
}

async fn receive_pairing_request(socket: &mut BufReader<TcpStream>) {
    respond(socket, health()).await;
    let post = headers(socket).await;
    assert!(post.starts_with("POST /api/pairing/codes HTTP/1.1\r\n"));
    assert!(post.contains(&format!("Authorization: Bearer {TOKEN}\r\n")));
    assert!(post.contains("Content-Type: application/json\r\n"));
    let length = post
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
        .unwrap();
    let mut body = vec![0; length.parse().unwrap()];
    socket.read_exact(&mut body).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"name": NAME})
    );
}

#[tokio::test]
async fn pairs_only_on_the_connection_that_reported_the_home_identity() {
    let output = exchange(async |mut socket, _| {
        receive_pairing_request(&mut socket).await;
        respond(
            &mut socket,
            json!({"code":"1Erxv0P3SNWRE7Oo15cyIA", "expiresAt":123}),
        )
        .await;
    })
    .await;
    assert!(output.status.success());
    assert_eq!(output.stdout, b"1Erxv0P3SNWRE7Oo15cyIA\n");
    assert!(output.stderr.is_empty());
}

#[tokio::test]
async fn rejects_other_instances_and_services_before_reading_the_token() {
    for invalid in [
        json!({"service":"metheus-agent-daemon", "instanceId":uuid::Uuid::nil(), "protocolVersion": metheus_protocol::PROTOCOL_VERSION}),
        json!({"service":"other", "instanceId":ID, "protocolVersion": metheus_protocol::PROTOCOL_VERSION}),
    ] {
        let output = exchange(async |mut socket, home| {
            fs::remove_file(home.join("settings-token")).unwrap();
            respond(&mut socket, invalid).await;
            let mut remaining = Vec::new();
            socket.read_to_end(&mut remaining).await.unwrap();
            assert!(remaining.is_empty());
        })
        .await;
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, b"Unexpected Agent Daemon identity\n");
    }
}

#[tokio::test]
async fn refuses_a_replacement_daemon_home_during_health_check() {
    let output = exchange(async |mut socket, home| {
        fs::write(home.join("instance-id"), uuid::Uuid::nil().to_string()).unwrap();
        respond(&mut socket, health()).await;
        let mut remaining = Vec::new();
        socket.read_to_end(&mut remaining).await.unwrap();
        assert!(remaining.is_empty());
    })
    .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, b"instance_id_changed\n");
}

#[tokio::test]
async fn never_reconnects_after_the_verified_daemon_stops() {
    // The listening socket remains open to catch connections a replacement
    // daemon would receive after the original TCP session disappears.
    let output = exchange(async |mut socket, _| {
        respond(&mut socket, health()).await;
    })
    .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[tokio::test]
async fn sends_no_credentials_when_health_announces_connection_close() {
    let output = exchange(async |mut socket, _| {
        let body = health().to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
        let mut remaining = Vec::new();
        socket.read_to_end(&mut remaining).await.unwrap();
        assert!(remaining.is_empty());
    })
    .await;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn never_prints_an_operator_token_echoed_by_the_server() {
    for status in [403, 200] {
        let output = exchange(async |mut socket, _| {
            receive_pairing_request(&mut socket).await;
            let body = json!({"code":TOKEN}).to_string();
            let response = format!(
                "HTTP/1.1 {status} {TOKEN}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        })
        .await;
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        if status == 403 {
            assert_eq!(output.stderr, b"Pairing code request failed (HTTP 403)\n");
        }
    }
}

#[tokio::test]
async fn printed_code_pairs_the_named_device_with_a_running_agent_daemon() {
    let profile = tempfile::tempdir().unwrap();
    let home = configured_home(profile.path());
    let occupied = occupied_daemon_port(&home);
    let mut launch = daemon(profile.path());
    launch
        .env("METHEUS_LISTEN_PORT", "0")
        .env("METHEUS_NO_SELF_UPDATE", "true");
    let (_daemon, endpoint) = listening(launch).await;
    let port = endpoint.rsplit_once(':').unwrap().1;
    drop(occupied);
    let output = command(profile.path())
        .env("METHEUS_LISTEN_PORT", port)
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let code = std::str::from_utf8(&output.stdout).unwrap().trim_end();
    let paired: Value = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{endpoint}/api/pairing/exchange"))
        .json(&json!({"code":code}))
        .checked_json()
        .await;
    assert_eq!(paired["device"]["name"], NAME);
}

#[test]
fn requires_exactly_one_device_name() {
    for args in [vec![], vec!["First", "Second"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_pair-device"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, b"Usage: pair-device \"Device name\"\n");
    }
}
