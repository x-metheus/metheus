use std::net::{Ipv4Addr, SocketAddr};

use metheus_daemon_instance::DaemonHome;
use metheus_protocol::target_device::{Approval, ContentItem};
use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER, SERVICE};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};

use super::*;

#[tokio::test(flavor = "current_thread")]
async fn stopping_desktop_tools_awaits_teardown_and_invalidates_the_generation() {
    let tools = DesktopTools::default();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let (finished, mut finished_task) = oneshot::channel();
    let task = tauri::async_runtime::spawn(async move {
        stopped.cancelled().await;
        tokio::task::yield_now().await;
        finished.send(()).expect("teardown observed");
    });
    *tools.running.lock().expect("desktop tools lifecycle") = Some(Running { stop, task });
    tools.stop().await;
    assert_eq!(finished_task.try_recv(), Ok(()));
    assert!(tools
        .running
        .lock()
        .expect("desktop tools lifecycle")
        .is_none());
}

#[tokio::test]
async fn retired_dialog_does_not_hold_the_replacement_approval_gate() {
    let (dialog, callback) = oneshot::channel();
    let first = Running::spawn(|stop, approval| async move {
        dialog.send(approval.lock_owned().await).unwrap();
        stop.cancelled().await;
    });
    let _undismissed = callback.await.unwrap();
    first.stop.cancel();
    first.task.await.unwrap();
    let replacement = Running::spawn(|_, approval| async move {
        let _guard = approval.try_lock().expect("replacement has its own gate");
    });
    replacement.task.await.unwrap();
}

#[test]
fn native_repeat_request_and_display_language_decode_the_unknown_outcome_warning() {
    let id = Uuid::new_v4();
    let confirmation = Uuid::new_v4();
    let request: Call = serde_json::from_value(serde_json::json!({
        "id": id, "name":"write", "arguments":{"path":"Documents/draft.txt","content":"fixture"},
    }))
    .unwrap();
    assert!(matches!(request.approval, Approval::Ordinary));
    let request: Call = serde_json::from_value(serde_json::json!({
        "id": id, "name":"write", "arguments":{"path":"Documents/draft.txt","content":"fixture"},
        "outcomeUnknown":true, "confirmation":confirmation,
    }))
    .unwrap();
    assert!(matches!(request.approval, Approval::OutcomeUnknown { .. }));
    assert_eq!(request.approval.confirmation(), Some(confirmation));
    for invalid in [
        serde_json::json!({"outcomeUnknown":true}),
        serde_json::json!({"confirmation":confirmation}),
        serde_json::json!({"outcomeUnknown":false, "confirmation":confirmation}),
    ] {
        let mut request = serde_json::json!({"id": id, "name":"write", "arguments":{}});
        request
            .as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(serde_json::from_value::<Request>(request).is_err());
    }
    for (locale, warning) in [
        ("en", "The previous attempt may already have taken effect."),
        ("zh-Hans", "上一次尝试可能已经生效。"),
        ("zh-Hant", "上一次嘗試可能已經生效。"),
        (
            "ja",
            "前回の試行ですでに変更が反映されている可能性があります。",
        ),
    ] {
        let language: DisplayLanguage = serde_json::from_value(serde_json::json!(locale)).unwrap();
        assert!(
            language.outcome_unknown_warning().starts_with(warning),
            "{locale}"
        );
    }
}

fn listen(address: SocketAddr) -> TcpListener {
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind(address).unwrap();
    socket.listen(8).unwrap()
}

struct Fixture {
    _directory: tempfile::TempDir,
    local: LocalDaemon,
    instance_id: Uuid,
    connection: Connection,
}

impl Fixture {
    fn new(address: SocketAddr) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(".metheus");
        std::fs::create_dir(&path).unwrap();
        let instance_id = Uuid::new_v4();
        std::fs::write(path.join("instance-id"), instance_id.to_string()).unwrap();
        std::fs::write(
            path.join("config.toml"),
            format!("listen_port = {}\n", address.port()),
        )
        .unwrap();
        Self {
            local: LocalDaemon::new(directory.path().into(), None, DaemonHome::at(path), None),
            connection: Connection {
                base_url: format!("http://{address}"),
                local_instance_id: Some(instance_id),
                token: "synthetic-fixture-token".into(),
                native_credential: None,
            },
            _directory: directory,
            instance_id,
        }
    }
}

async fn request(socket: &mut BufReader<TcpStream>) -> Option<(String, bool, Option<String>)> {
    let mut line = String::new();
    if socket.read_line(&mut line).await.unwrap() == 0 {
        return None;
    }
    let request_line = std::mem::take(&mut line);
    let mut bearer = false;
    let mut protocol_version = None;
    loop {
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            return Some((request_line, bearer, protocol_version));
        }
        if let Some((name, value)) = line.split_once(':') {
            bearer |= name.eq_ignore_ascii_case("authorization");
            if name.eq_ignore_ascii_case(PROTOCOL_VERSION_HEADER) {
                protocol_version = Some(value.trim().to_owned());
            }
        }
        line.clear();
    }
}

async fn reply(socket: &mut BufReader<TcpStream>, status: &str, body: &str) {
    socket
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
}

async fn report_health(listener: &TcpListener, id: Uuid) {
    let mut socket = BufReader::new(listener.accept().await.unwrap().0);
    let (line, bearer, version) = request(&mut socket).await.unwrap();
    assert_eq!(line.trim_end(), "GET /health HTTP/1.1");
    assert!(!bearer, "the health request carried authorization");
    assert_eq!(
        version, None,
        "the health request carried a protocol version"
    );
    let body = serde_json::json!({"service": SERVICE, "instanceId": id, "protocolVersion": PROTOCOL_VERSION});
    reply(&mut socket, "200 OK", &body.to_string()).await;
}

async fn send_sse(socket: &mut BufReader<TcpStream>, frame: &str) {
    socket
        .write_all(format!("{:x}\r\n{frame}\r\n", frame.len()).as_bytes())
        .await
        .unwrap();
}

async fn open_channel(
    fixture: &Fixture,
    listener: &TcpListener,
    client: &Client,
    approval: &Arc<tokio::sync::Mutex<()>>,
) -> (Peer, Events, BufReader<TcpStream>) {
    let (channel, socket) = tokio::join!(
        Peer::connect(client, &fixture.local, &fixture.connection, approval),
        async {
            report_health(listener, fixture.instance_id).await;
            let mut socket = BufReader::new(listener.accept().await.unwrap().0);
            let (line, bearer, version) = request(&mut socket).await.unwrap();
            assert!(
                line.starts_with("GET /api/desktop-tools?") && line.contains("credentials=false")
            );
            assert!(bearer, "the matching listener should receive authorization");
            assert_eq!(version, Some(PROTOCOL_VERSION.to_string()));
            let id = fixture.instance_id;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
                .await
                .unwrap();
            send_sse(
                &mut socket,
                &format!("event: ready\ndata: {{\"device\":\"{id}\",\"session\":\"{id}\"}}\n\n"),
            )
            .await;
            socket
        }
    );
    let (peer, events) = channel.ok().expect("the authentic channel should connect");
    (peer, events, socket)
}

fn assert_no_pending_connections(listener: TcpListener) {
    let listener = listener.into_std().unwrap();
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "the client sent a request after rejecting health"
    );
}

#[tokio::test]
async fn local_channel_never_sends_a_bearer_to_a_replacement_with_the_wrong_id() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let address = listener.local_addr().unwrap();
        let fixture = Fixture::new(address);
        let (verified, ()) = tokio::join!(
            fixture
                .local
                .verified_client(fixture.instance_id, &fixture.connection.base_url),
            report_health(&listener, fixture.instance_id),
        );
        assert!(verified.is_ok());

        // Serve the replacement identity at the same address without releasing the port.
        let client = remote_client(CONNECT_TIMEOUT).unwrap();
        let approval = Arc::default();
        let (channel, ()) = tokio::join!(
            Peer::connect(&client, &fixture.local, &fixture.connection, &approval),
            report_health(&listener, Uuid::nil()),
        );
        assert!(channel.is_err());
        assert_no_pending_connections(listener);
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

#[tokio::test]
async fn local_submissions_never_send_a_bearer_to_a_replacement_with_the_wrong_id() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let address = listener.local_addr().unwrap();
        let fixture = Fixture::new(address);
        let (mut peer, _events, _socket) = open_channel(
            &fixture,
            &listener,
            &remote_client(CONNECT_TIMEOUT).unwrap(),
            &Arc::default(),
        )
        .await;
        peer.connection.native_credential = Some("inert-native-fixture".into());

        assert!(peer
            .authorize_credentials(&fixture.local, Uuid::new_v4(), 1, None)
            .await
            .is_none());
        let id = Uuid::new_v4();
        let ((approved, submitted), ()) = tokio::join!(
            async {
                let approved = peer.authorize(&fixture.local, id, None).await;
                let submitted = peer.submit(&fixture.local, id, &Execution::Denied {}).await;
                peer.disconnect(&fixture.local).await;
                (approved, submitted)
            },
            async {
                for _ in 0..3 {
                    report_health(&listener, Uuid::nil()).await;
                }
            }
        );
        assert!(!approved && !submitted);
        assert_no_pending_connections(listener);
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

async fn accept_update(listener: &TcpListener, id: Uuid, expected: &str, body: &[u8]) {
    report_health(listener, id).await;
    let mut socket = BufReader::new(listener.accept().await.unwrap().0);
    let (line, bearer, version) = request(&mut socket).await.unwrap();
    assert_eq!(line.trim_end(), expected);
    assert!(
        bearer,
        "the authentic listener should receive authorization"
    );
    assert_eq!(version, Some(PROTOCOL_VERSION.to_string()));
    let mut payload = vec![0; body.len()];
    socket.read_exact(&mut payload).await.unwrap();
    assert_eq!(payload, body);
    reply(&mut socket, "204 No Content", "").await;
}

#[tokio::test]
async fn authentic_local_channel_reports_approved_work_when_disabled_after_reconnect() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let fixture = Fixture::new(listener.local_addr().unwrap());
        let client = remote_client(CONNECT_TIMEOUT).unwrap();
        let approval = Arc::default();
        let (_, mut events, socket) = open_channel(&fixture, &listener, &client, &approval).await;
        drop(socket);
        assert!(events.next().await.is_none());

        let (peer, mut events, mut socket) =
            open_channel(&fixture, &listener, &client, &approval).await;
        send_sse(&mut socket, ": still connected\n\n").await;
        assert_eq!(events.next().await.unwrap().0, "keepalive");

        let id = Uuid::new_v4();
        let session = fixture.instance_id;
        let fixture = Arc::new(fixture);
        let peer = Arc::new(peer);
        let stopped = CancellationToken::new();
        let (enabled, availability) = watch::channel(true);
        let (approved, approval_received) = oneshot::channel();
        let (finish, finished) = oneshot::channel();
        let mut completion = Some((approved, finished));
        tokio::join!(
            async {
                Peer::run_requests(&mut events, &stopped, availability, |request| {
                    let Request::Call(request) = request else { panic!("expected a typed request") };
                    assert_eq!(request.id, id, "the disabled session accepted a new request");
                    let (approved, finished) = completion.take().unwrap();
                    let (peer, fixture) = (peer.clone(), fixture.clone());
                    async move {
                        assert!(peer.authorize(&fixture.local, request.id, request.approval.confirmation()).await);
                        approved.send(()).unwrap();
                        finished.await.unwrap();
                        peer.submit(
                            &fixture.local,
                            request.id,
                            &Execution::Completed {
                                output: ContentItem::Text { text: "finished".into() }.into(),
                            },
                        )
                        .await
                    }
                })
                .await;
                drop(events);
                peer.disconnect(&fixture.local).await;
            },
            async {
                send_sse(&mut socket, &format!("event: request\ndata: {{\"id\":\"{id}\",\"name\":\"read\",\"arguments\":{{\"path\":\"Documents/sample.txt\"}}}}\n\n")).await;
                let call_path = format!("{CHANNEL_PATH}/{session}/{id}");
                accept_update(
                    &listener,
                    session,
                    &format!("POST {call_path}/authorize HTTP/1.1"),
                    b"",
                )
                .await;
                approval_received.await.unwrap();
                enabled.send_replace(false);
                let other = Uuid::new_v4();
                send_sse(&mut socket, &format!("event: request\ndata: {{\"id\":\"{other}\",\"name\":\"read\",\"arguments\":{{\"path\":\"Documents/sample.txt\"}}}}\n\n")).await;
                finish.send(()).unwrap();
                let result = serde_json::to_vec(&Execution::Completed {
                    output: ContentItem::Text { text: "finished".into() }.into(),
                })
                .unwrap();
                accept_update(
                    &listener,
                    session,
                    &format!("POST {call_path} HTTP/1.1"),
                    &result,
                )
                .await;
                accept_update(
                    &listener,
                    session,
                    &format!("DELETE {CHANNEL_PATH}/{session} HTTP/1.1"),
                    b"",
                )
                .await;
            }
        );
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

#[tokio::test]
async fn manually_paired_selected_instance_opens_its_desktop_channel() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let address = listener.local_addr().unwrap();
        let mut fixture = Fixture::new(address);
        let origin = format!("http://localhost:{}", address.port());
        let (paired, ()) = tokio::join!(
            fixture
                .local
                .exchange_pairing_code(&origin, "fixture-code", None),
            async {
                report_health(&listener, fixture.instance_id).await;
                let mut socket = BufReader::new(listener.accept().await.unwrap().0);
                let (line, bearer, version) = request(&mut socket).await.unwrap();
                assert_eq!(line.trim_end(), "POST /api/pairing/exchange HTTP/1.1");
                assert!(
                    !bearer,
                    "pairing exchange should only send the single-use code"
                );
                assert_eq!(
                    version, None,
                    "pairing bootstrap carried a protocol version"
                );
                const EXPECTED: &[u8] = br#"{"code":"fixture-code"}"#;
                let mut body = [0; EXPECTED.len()];
                socket.read_exact(&mut body).await.unwrap();
                assert_eq!(body, *EXPECTED);
                let response = serde_json::json!({"token": fixture.connection.token});
                reply(&mut socket, "200 OK", &response.to_string()).await;
            }
        );
        fixture.connection = paired.expect("the selected instance should accept manual pairing");
        assert_eq!(
            fixture.connection.local_instance_id,
            Some(fixture.instance_id)
        );
        assert_eq!(fixture.connection.base_url, format!("http://{address}"));
        let (peer, _, _) = open_channel(
            &fixture,
            &listener,
            &remote_client(CONNECT_TIMEOUT).unwrap(),
            &Arc::default(),
        )
        .await;
        assert_eq!(peer.ready.device, fixture.instance_id);
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

#[tokio::test]
async fn manual_and_link_pairing_do_not_send_the_code_to_a_listener_with_the_wrong_id() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let fixture = Fixture::new(listener.local_addr().unwrap());
        let (paired, ()) = tokio::join!(
            fixture
                .local
                .exchange_pairing_code(&fixture.connection.base_url, "fixture-code", None),
            report_health(&listener, Uuid::nil()),
        );
        assert!(paired.is_err());
        let link = crate::pairing_request(&format!(
            "metheus://pair?service={}&code=fixture-code",
            fixture.connection.base_url
        ))
        .unwrap();
        let (paired, ()) = tokio::join!(
            fixture.local.exchange_pairing_link(link),
            report_health(&listener, Uuid::nil()),
        );
        assert!(paired.is_err());
        assert_no_pending_connections(listener);
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

#[tokio::test]
async fn manual_pairing_requires_the_selected_local_origin() {
    let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
    let unrelated = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    unrelated.set_nonblocking(true).unwrap();
    let fixture = Fixture::new(listener.local_addr().unwrap());
    for origin in [
        format!("http://{}", unrelated.local_addr().unwrap()),
        "https://example.invalid".into(),
    ] {
        let pairing = fixture
            .local
            .exchange_pairing_code(&origin, "fixture-code", None)
            .await;
        let Err(error) = pairing else {
            panic!("unrelated origin accepted: {origin}")
        };
        assert_eq!(
            serde_json::to_value(error).unwrap()["code"],
            "shell_daemon_address_invalid"
        );
    }
    assert!(
        matches!(unrelated.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[tokio::test]
async fn remote_http_link_reopens_a_container_channel_without_local_identity_or_credentials() {
    tokio::time::timeout(CONNECT_TIMEOUT * 2, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let address = listener.local_addr().unwrap();
        let mut fixture = Fixture::new(address);
        // The container publishes a different port from the local Agent Daemon.
        let local = listen((Ipv4Addr::LOCALHOST, 0).into());
        let desktop = Fixture::new(local.local_addr().unwrap());
        let link = crate::pairing_request(&format!(
            "metheus://pair?service=http://{address}&code=fixture-code"
        ))
        .unwrap();
        let (paired, ()) = tokio::join!(desktop.local.exchange_pairing_link(link), async {
            report_health(&listener, fixture.instance_id).await;
            let mut socket = BufReader::new(listener.accept().await.unwrap().0);
            let (line, bearer, _) = request(&mut socket).await.unwrap();
            assert_eq!(line.trim_end(), "POST /api/pairing/exchange HTTP/1.1");
            assert!(!bearer);
            const EXPECTED: &[u8] = br#"{"code":"fixture-code"}"#;
            let mut body = [0; EXPECTED.len()];
            socket.read_exact(&mut body).await.unwrap();
            assert_eq!(body, *EXPECTED);
            // A plain listener cannot opt this connection into credential delivery.
            let response = serde_json::json!({"token": fixture.connection.token, "nativeCredentialEnrolled": true});
            reply(&mut socket, "200 OK", &response.to_string()).await;
        });
        let saved = serde_json::to_string(&paired.unwrap()).unwrap();
        fixture.connection = crate::decode_connection(&saved).unwrap();
        assert!(fixture.connection.saved_local_instance().is_none());
        assert!(fixture.connection.native_credential.is_none());
        // Even with a matching local port at restart, the saved pairing stays remote.
        fixture.instance_id = Uuid::new_v4();
        let (peer, _, _) = open_channel(
            &fixture,
            &listener,
            &remote_client(CONNECT_TIMEOUT).unwrap(),
            &Arc::default(),
        )
        .await;
        assert_eq!(peer.ready.device, fixture.instance_id);
        assert_no_pending_connections(local);
    })
    .await
    .expect("pair and reconnect over private HTTP");
}
