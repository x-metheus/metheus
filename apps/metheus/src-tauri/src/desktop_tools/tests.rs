use std::net::{Ipv4Addr, SocketAddr};

use metheus_daemon_instance::{health_proof, token_digest, Instance, Root, SERVICE};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};

use super::*;

fn listen(address: SocketAddr) -> TcpListener {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_reuseaddr(true).unwrap();
    socket.bind(address).unwrap();
    socket.listen(8).unwrap()
}

struct Fixture {
    _directory: tempfile::TempDir,
    local: LocalDaemon,
    instance: Instance,
    connection: Connection,
}

impl Fixture {
    fn new(address: SocketAddr) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("instance");
        let root = Root::resolve(Some(&path)).unwrap();
        root.initialize(|_| Ok(())).unwrap();
        std::fs::write(
            path.join("config.toml"),
            format!("listen_port = {}\n", address.port()),
        )
        .unwrap();
        let instance = root.open().unwrap();
        Self {
            local: LocalDaemon::new(directory.path().into(), None, Ok(Some(path)), None),
            connection: Connection {
                base_url: format!("http://{address}"),
                local_instance_id: Some(instance.id),
                token: "synthetic-fixture-token".into(),
            },
            _directory: directory,
            instance,
        }
    }
}

async fn request(socket: &mut BufReader<TcpStream>) -> Option<(String, bool)> {
    let mut line = String::new();
    if socket.read_line(&mut line).await.unwrap() == 0 {
        return None;
    }
    let request_line = std::mem::take(&mut line);
    let mut bearer = false;
    loop {
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            return Some((request_line, bearer));
        }
        if let Some((name, _)) = line.split_once(':') {
            bearer |= name.eq_ignore_ascii_case("authorization");
        }
        line.clear();
    }
}

async fn reply(socket: &mut BufReader<TcpStream>, status: &str, body: &str) {
    socket
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
}

async fn prove(socket: &mut BufReader<TcpStream>, instance: &Instance) {
    let (line, bearer) = request(socket).await.unwrap();
    assert!(!bearer, "the health request carried authorization");
    let challenge = line
        .strip_prefix("GET /health?challenge=")
        .and_then(|line| line.split_once(' '))
        .expect("the listener should receive a health challenge")
        .0;
    let proof = health_proof(
        token_digest(&instance.token),
        instance.id,
        instance.config.listen_port,
        challenge,
    )
    .unwrap();
    let body = serde_json::json!({"service": SERVICE, "instanceId": instance.id, "proof": proof});
    reply(socket, "200 OK", &body.to_string()).await;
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
            let mut socket = BufReader::new(listener.accept().await.unwrap().0);
            prove(&mut socket, &fixture.instance).await;
            let (line, bearer) = request(&mut socket).await.unwrap();
            assert!(line.starts_with("GET /api/desktop-tools"));
            assert!(
                bearer,
                "the authentic listener should receive authorization"
            );
            let id = fixture.instance.id;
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

async fn replacement_received_authorization(listener: &TcpListener, id: Uuid) -> bool {
    let mut socket = BufReader::new(listener.accept().await.unwrap().0);
    let (_, bearer) = request(&mut socket).await.unwrap();
    let body = serde_json::json!({"service": SERVICE, "instanceId": id, "proof": "wrong"});
    reply(&mut socket, "200 OK", &body.to_string()).await;
    bearer || request(&mut socket).await.is_some_and(|(_, bearer)| bearer)
}

#[tokio::test]
async fn local_channel_never_sends_a_bearer_to_a_replacement_listener() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let address = listener.local_addr().unwrap();
        let fixture = Fixture::new(address);
        let id = fixture.instance.id;
        let (verified, ()) = tokio::join!(
            fixture
                .local
                .connect_saved_listener(id, &fixture.connection.base_url),
            async {
                let mut socket = BufReader::new(listener.accept().await.unwrap().0);
                prove(&mut socket, &fixture.instance).await;
            }
        );
        assert!(verified.is_ok());
        drop(listener);

        let replacement = listen(address);
        let client = client().unwrap();
        let approval = Arc::default();
        let (channel, received_bearer) = tokio::join!(
            Peer::connect(&client, &fixture.local, &fixture.connection, &approval),
            replacement_received_authorization(&replacement, id)
        );
        assert!(
            !received_bearer,
            "the replacement listener received authorization"
        );
        assert!(channel.is_err());
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

#[tokio::test]
async fn local_submissions_never_send_a_bearer_to_a_replacement_listener() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let address = listener.local_addr().unwrap();
        let fixture = Fixture::new(address);
        let (peer, _events, _socket) =
            open_channel(&fixture, &listener, &client().unwrap(), &Arc::default()).await;
        drop(listener);

        let replacement = listen(address);
        let id = Uuid::new_v4();
        let ((approved, submitted), (approval_bearer, result_bearer, disconnect_bearer)) = tokio::join!(
            async {
                let approved = peer.authorize(&fixture.local, id).await;
                let submitted = peer.submit(&fixture.local, id, &Execution::Denied).await;
                peer.disconnect(&fixture.local).await;
                (approved, submitted)
            },
            async {
                let id = fixture.instance.id;
                let approval = replacement_received_authorization(&replacement, id).await;
                let result = replacement_received_authorization(&replacement, id).await;
                let disconnect = replacement_received_authorization(&replacement, id).await;
                (approval, result, disconnect)
            }
        );
        assert!(!approval_bearer, "the replacement listener received approval authorization");
        assert!(!result_bearer, "the replacement listener received result authorization");
        assert!(!disconnect_bearer, "the replacement listener received disconnect authorization");
        assert!(!approved && !submitted);
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

async fn accept_update(listener: &TcpListener, instance: &Instance, expected: &str, body: &[u8]) {
    let mut socket = BufReader::new(listener.accept().await.unwrap().0);
    prove(&mut socket, instance).await;
    let (line, bearer) = request(&mut socket).await.unwrap();
    assert_eq!(line.trim_end(), expected);
    assert!(
        bearer,
        "the authentic listener should receive authorization"
    );
    let mut payload = vec![0; body.len()];
    socket.read_exact(&mut payload).await.unwrap();
    assert_eq!(payload, body);
    reply(&mut socket, "204 No Content", "").await;
}

#[tokio::test]
async fn authentic_local_channel_and_submissions_work_after_reconnect() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let fixture = Fixture::new(listener.local_addr().unwrap());
        let client = client().unwrap();
        let approval = Arc::default();
        let (_, mut events, socket) = open_channel(&fixture, &listener, &client, &approval).await;
        drop(socket);
        assert!(events.next().await.is_none());

        let (peer, mut events, mut socket) =
            open_channel(&fixture, &listener, &client, &approval).await;
        send_sse(&mut socket, ": still connected\n\n").await;
        assert_eq!(events.next().await.unwrap().0, "keepalive");

        let id = Uuid::new_v4();
        let session = fixture.instance.id;
        tokio::join!(
            async {
                assert!(peer.authorize(&fixture.local, id).await);
                assert!(peer.submit(&fixture.local, id, &Execution::Denied).await);
                peer.disconnect(&fixture.local).await;
            },
            async {
                let call_path = format!("{CHANNEL_PATH}/{session}/{id}");
                accept_update(
                    &listener,
                    &fixture.instance,
                    &format!("POST {call_path}/authorize HTTP/1.1"),
                    b"",
                )
                .await;
                accept_update(
                    &listener,
                    &fixture.instance,
                    &format!("POST {call_path} HTTP/1.1"),
                    br#"{"status":"denied"}"#,
                )
                .await;
                accept_update(
                    &listener,
                    &fixture.instance,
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
                let mut socket = BufReader::new(listener.accept().await.unwrap().0);
                prove(&mut socket, &fixture.instance).await;
                let (line, bearer) = request(&mut socket).await.unwrap();
                assert_eq!(line.trim_end(), "POST /api/pairing/exchange HTTP/1.1");
                assert!(
                    !bearer,
                    "pairing exchange should only send the single-use code"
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
            Some(fixture.instance.id)
        );
        assert_eq!(fixture.connection.base_url, format!("http://{address}"));
        let (peer, _, _) =
            open_channel(&fixture, &listener, &client().unwrap(), &Arc::default()).await;
        assert_eq!(peer.ready.device, fixture.instance.id);
    })
    .await
    .expect("the loopback fixture should finish without a timeout");
}

#[tokio::test]
async fn manual_pairing_does_not_send_the_code_to_a_listener_without_proof() {
    tokio::time::timeout(CONNECT_TIMEOUT, async {
        let listener = listen((Ipv4Addr::LOCALHOST, 0).into());
        let fixture = Fixture::new(listener.local_addr().unwrap());
        let (paired, ()) = tokio::join!(
            fixture
                .local
                .exchange_pairing_code(&fixture.connection.base_url, "fixture-code", None),
            async {
                let mut socket = BufReader::new(listener.accept().await.unwrap().0);
                let (line, bearer) = request(&mut socket).await.unwrap();
                assert!(line.starts_with("GET /health?challenge=") && !bearer);
                let body =
                    serde_json::json!({"service": SERVICE, "instanceId": fixture.instance.id});
                reply(&mut socket, "200 OK", &body.to_string()).await;
                assert!(
                    request(&mut socket).await.is_none(),
                    "pairing data left the client"
                );
            }
        );
        assert!(paired.is_err());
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
    let origin = format!("http://{}", unrelated.local_addr().unwrap());
    let pairing = fixture
        .local
        .exchange_pairing_code(&origin, "fixture-code", None)
        .await;
    let Err(error) = pairing else {
        panic!("unrelated HTTP origin accepted")
    };
    assert!(error.contains("--instance-root") && error.contains("HTTPS"));
    assert!(
        matches!(unrelated.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[tokio::test]
async fn an_unbound_loopback_origin_cannot_use_plaintext() {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut fixture = Fixture::new(listener.local_addr().unwrap());
    fixture.connection.local_instance_id = None;
    let client = client().unwrap();
    let approval = Arc::default();
    let channel = Peer::connect(&client, &fixture.local, &fixture.connection, &approval).await;
    assert!(channel.is_err());
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}
