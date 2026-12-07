use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use metheus_daemon_instance::{DaemonHome, PROTOCOL_VERSION, SERVICE};
use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::MockRuntime;
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::WebviewWindowBuilder;
use tauri::{App, WebviewWindow};

use super::*;
use crate::{decode_connection, LocalDaemon};

#[test]
fn json_requests_require_the_active_origin_and_generation() {
    let origin = "https://daemon.example";
    let connection = decode_connection(&json!({"baseUrl": origin, "token": "fixture"}).to_string())
        .expect("valid fixture connection");
    for (label, expected_origin, generation, expected_code) in [
        ("secondary", origin, "0", "shell_command_failed"),
        (
            "main",
            "https://other.example",
            "0",
            "shell_connection_changed",
        ),
        ("main", origin, "1", "shell_connection_changed"),
    ] {
        let error = invoke(
            label,
            Proxy::new(Some(connection.clone()), None),
            "daemon_json_request",
            json!({"scope": {"expectedOrigin": expected_origin, "connectionGeneration": generation}, "request": {"method": "GET", "path": "/bots"}}),
        )
        .expect_err("reject out-of-scope request");
        assert_eq!(error["code"], expected_code);
    }
}

#[test]
fn health_probes_require_the_main_webview_and_an_allowed_origin_generation() {
    let origin = "https://daemon.example";
    let connection = decode_connection(&json!({"baseUrl": origin, "token": "fixture"}).to_string())
        .expect("valid fixture connection");
    for (label, expected_origin, generation, expected_code) in [
        ("secondary", origin, "0", "shell_command_failed"),
        (
            "main",
            "https://other.example",
            "0",
            "shell_connection_changed",
        ),
        ("main", origin, "1", "shell_connection_changed"),
    ] {
        let error = invoke(
            label,
            Proxy::new(Some(connection.clone()), None),
            "probe_daemon_protocol",
            json!({"scope": {"expectedOrigin": expected_origin, "connectionGeneration": generation}}),
        )
        .expect_err("reject out-of-scope probe before opening a connection");
        assert_eq!(error["code"], expected_code);
    }
}

#[test]
fn json_requests_reject_routes_methods_and_headers_outside_the_allowlist() {
    let origin = "https://daemon.example";
    let connection = decode_connection(&json!({"baseUrl": origin, "token": "fixture"}).to_string())
        .expect("valid fixture connection");
    for request in [
        json!({"method": "POST", "path": "/internal/shutdown"}),
        json!({"method": "POST", "path": "/api/pairing/exchange"}),
        json!({"method": "GET", "path": "/bots/abc/events"}),
        json!({"method": "GET", "path": "/bots/abc/attachments/def"}),
        json!({"method": "GET", "path": "/bots/%2e%2e"}),
        json!({"method": "GET", "path": "/bots/%2Finternal"}),
        json!({"method": "GET", "path": "//other.example/bots"}),
        json!({"method": "GET", "path": "/bots?unexpected=1"}),
        json!({"method": "PUT", "path": "/bots"}),
        json!({"method": "GET", "path": "/bots", "headers": {"Authorization": "Bearer other"}}),
        json!({"method": "GET", "path": "/bots", "headers": {"X-Metheus-Protocol-Version": "1"}}),
    ] {
        let error = invoke(
            "main",
            Proxy::new(Some(connection.clone()), None),
            "daemon_json_request",
            json!({"scope": {"expectedOrigin": origin, "connectionGeneration": "0"}, "request": request}),
        )
        .expect_err("reject request before sending it");
        assert_eq!(error["code"], "shell_daemon_request_denied", "{request}");
    }
}

#[test]
fn json_proxy_attaches_native_credentials_after_verifying_loopback_identity() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.reply("GET /bots HTTP/1.1", "200 OK", "[]");
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method": "GET", "path": "/bots", "headers": {"accept": "application/json"}}),
    )
    .expect("get Bot list through IPC");
    assert_eq!(
        response,
        json!({"connectionGeneration": "0", "status": 200, "outcome": {"kind": "json", "body": []}})
    );
    server.join().expect("daemon served request");
}

#[test]
fn the_vault_route_accepts_the_encoded_handle_returned_by_the_daemon() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let path = "/settings/credential-vault/vault%3A36a5fcd7-34b8-41f5-9487-82aff9ad6469";
    let server = fixture.reply(
        "DELETE /settings/credential-vault/vault%3A36a5fcd7-34b8-41f5-9487-82aff9ad6469 HTTP/1.1",
        "204 No Content",
        "",
    );
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method": "DELETE", "path": path}),
    )
    .expect("valid Vault Credential handle");
    server.join().expect("daemon received encoded handle");
    assert_eq!(response["status"], 204);
}

#[test]
fn a_different_loopback_instance_never_receives_the_device_bearer() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let listener = fixture
        .listener
        .try_clone()
        .expect("share fixture listener");
    let server = thread::spawn(move || {
        let mut health = accept_request(&listener);
        assert_eq!(health.request, "GET /health HTTP/1.1");
        assert!(!health.headers.contains_key("authorization"));
        let different = json!({"service": SERVICE, "instanceId": uuid::Uuid::new_v4(), "protocolVersion": PROTOCOL_VERSION});
        write_response(&mut health.wire, "200 OK", &different.to_string());
    });
    let error = json_request(
        &window,
        &fixture.origin,
        json!({"method": "GET", "path": "/bots"}),
    )
    .expect_err("reject a different daemon instance");
    server.join().expect("finish unauthenticated health probe");
    assert_eq!(error["code"], "shell_local_daemon_unverified");
    fixture
        .listener
        .set_nonblocking(true)
        .expect("check fixture without blocking");
    assert!(
        matches!(fixture.listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn message_submission_drops_the_unfinished_sse_body_after_success_headers() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.serve("POST /bots/abc/messages HTTP/1.1", |wire| {
        wire.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 1000\r\n\r\n",
        )
        .expect("write SSE response headers");
        assert_eq!(
            wire.read(&mut [0])
                .expect("client must close without reading the response body"),
            0
        );
    });
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method": "POST", "path": "/bots/abc/messages"}),
    )
    .expect("message submission returns on headers");
    server.join().expect("daemon observed the dropped SSE body");
    assert_eq!(response["outcome"], json!({"kind": "empty"}));
}

#[test]
fn json_proxy_distinguishes_revocation_from_a_protocol_conflict() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    for (status_line, status, body, kind) in [
        ("401 Unauthorized", 401, "not JSON", "problem"),
        (
            "200 OK",
            200,
            r#"{"code":"protocol_version_mismatch","protocolVersion":5}"#,
            "json",
        ),
        (
            "400 Bad Request",
            400,
            r#"{"code":"protocol_version_mismatch","protocolVersion":5}"#,
            "problem",
        ),
        (
            "409 Conflict",
            409,
            r#"{"code":"provider_switch_confirmation_required","message":"Confirm switch"}"#,
            "problem",
        ),
        (
            "409 Conflict",
            409,
            r#"{"code":"protocol_version_mismatch","protocolVersion":5}"#,
            "protocol_mismatch",
        ),
    ] {
        let server = fixture.reply("GET /bots HTTP/1.1", status_line, body);
        let response = json_request(
            &window,
            &fixture.origin,
            json!({"method": "GET", "path": "/bots"}),
        )
        .expect("structured HTTP outcome");
        server.join().expect("daemon served the request");
        assert_eq!(response["status"], status);
        assert_eq!(response["outcome"]["kind"], kind);
        if status == 401 {
            assert_eq!(
                response["outcome"]["problem"]["code"],
                "device_pairing_required"
            );
        }
    }
}

#[test]
fn json_proxy_rejects_redirects_without_following_them() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let destination =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind redirect destination");
    destination
        .set_nonblocking(true)
        .expect("check for redirected traffic without blocking");
    let address = destination
        .local_addr()
        .expect("redirect destination address");
    let server = fixture.serve("GET /bots HTTP/1.1", move |wire| {
        write!(
            wire,
            "HTTP/1.1 302 Found\r\nLocation: http://{address}/bots\r\nContent-Length: 0\r\n\r\n"
        )
        .expect("write redirect");
    });
    let error = json_request(
        &window,
        &fixture.origin,
        json!({"method": "GET", "path": "/bots"}),
    )
    .expect_err("redirect is forbidden");
    server.join().expect("daemon served the redirect");
    assert_eq!(error["code"], "shell_daemon_response_invalid");
    assert!(
        matches!(destination.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn cancelling_a_registered_request_drops_the_in_flight_body() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let handle = json!({"expectedOrigin": fixture.origin, "connectionGeneration": "0", "cancellationId": uuid::Uuid::new_v4()});
    invoke_window(
        &window,
        "register_daemon_request",
        json!({"handle": handle}),
    )
    .expect("register cancellation");
    let (headers_sent, receiving_headers) = std::sync::mpsc::channel();
    let server = fixture.serve("GET /bots HTTP/1.1", move |wire| {
        wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n[")
            .expect("start response body");
        headers_sent
            .send(())
            .expect("signal response is in progress");
        assert_eq!(
            wire.read(&mut [0])
                .expect("cancelled request must close its connection"),
            0
        );
    });
    let running = window.clone();
    let request_scope = json!({"expectedOrigin": fixture.origin, "connectionGeneration": "0"});
    let cancellation_id = handle["cancellationId"].clone();
    let task = thread::spawn(move || {
        invoke_window(
            &running,
            "daemon_json_request",
            json!({
                "scope": request_scope, "cancellationId": cancellation_id, "request": {"method": "GET", "path": "/bots"}
            }),
        )
    });
    receiving_headers
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("request is in flight");
    invoke_window(&window, "cancel_daemon_request", json!({"handle": handle}))
        .expect("cancel request");
    let error = task
        .join()
        .expect("IPC worker stopped")
        .expect_err("request should be cancelled");
    server.join().expect("daemon observed cancellation");
    assert_eq!(error["code"], "shell_daemon_request_cancelled");
}

#[test]
fn health_probe_reports_untrusted_tls_separately_from_an_unreachable_host() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    use std::sync::Arc;

    // Self-signed localhost identity generated for this fixture only.
    let cert = concat!(
        "MIIBbTCCAROgAwIBAgIUVS61r4ZE6nPaWG3yLtJyleMm9HcwCgYIKoZIzj0EAwIwFDESMBAGA1UE",
        "AwwJbG9jYWxob3N0MB4XDTI2MTIwNzA5MDUxNloXDTM2MTIwNDA5MDUxNlowFDESMBAGA1UEAwwJ",
        "bG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEUHgNOAzCv40oAZPdOj3EILyWpstq",
        "/mudb40OQhHxLZ1O/CjldDHB8RVk5HnS0mGVGQjg/bcyLim6TzIlWt3GuKNDMEEwHQYDVR0OBBYE",
        "FCKFGecf5mwETEhA5WlNfgHoMNy9MA8GA1UdEwEB/wQFMAMBAf8wDwYDVR0RBAgwBocEfwAAATAK",
        "BggqhkjOPQQDAgNIADBFAiBYwf9RHlKT+eF1i2AAVb7PwuSvmWJ6cOsDyV7cc69rAwIhAKbyzXqx",
        "/Rs+2E5NGaQvunYD1F+YKt0PnEcHgUGdcbIM",
    );
    let key = concat!(
        "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgFR2HEQHi2dHKlZNYUa31WGeLWKMI",
        "nH1IkhlTbuPd7XahRANCAARQeA04DMK/jSgBk906PcQgvJamy2r+a51vjQ5CEfEtnU78KOV0McHx",
        "FWTkedLSYZUZCOD9tzIuKbpPMiVa3ca4",
    );
    let cert = CertificateDer::from(STANDARD.decode(cert).expect("test certificate"));
    let key = PrivatePkcs8KeyDer::from(STANDARD.decode(key).expect("test private key"));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("TLS versions")
    .with_no_client_auth()
    .with_single_cert(vec![cert], key.into())
    .expect("install fixture certificate");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind TLS fixture");
    let address = listener.local_addr().expect("TLS fixture address");
    let server = thread::spawn(move || {
        let (mut wire, _) = listener.accept().expect("accept TLS connection");
        wire.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("set TLS socket timeout");
        let mut tls = rustls::ServerConnection::new(Arc::new(config)).expect("create TLS fixture");
        assert!(
            tls.complete_io(&mut wire).is_err(),
            "client accepted a self-signed certificate"
        );
    });
    let (_app, window) = mock_window("main", Proxy::new(None, None), None);
    let request = json!({"scope": {"expectedOrigin": format!("https://{address}"), "connectionGeneration": "0"}});
    let error = invoke_window(&window, "probe_daemon_protocol", request.clone())
        .expect_err("self-signed TLS must fail");
    assert_eq!(
        error["code"], "shell_daemon_certificate_untrusted",
        "{error}"
    );
    server
        .join()
        .expect("server observed the refused TLS session");
    let error = invoke_window(&window, "probe_daemon_protocol", request)
        .expect_err("the fixture listener has closed");
    assert_eq!(error["code"], "shell_daemon_unreachable");
}

#[test]
fn conversation_stream_resumes_and_waits_for_the_webview_before_delivering_each_frame() {
    let fixture = LocalFixture::new();
    let (_app, window, frames) = fixture.streaming_app();
    let server = fixture.serve_request("GET /bots/abc/events HTTP/1.1", move |request| {
        assert_eq!(request.headers["accept"], "text/event-stream");
        assert_eq!(request.headers["last-event-id"], "41");
        let before = ": keepalive\r\n\r\nid: 42\r\nevent: item\r\ndata: {\r\ndata: \"text\": \"caf";
        let after = "\"}\r\n\r\nevent: fragment\r\ndata: {}\r\n\r\n";
        write!(request.wire, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{before}", before.len() + 1).expect("write SSE headers and first chunk");
        request.wire.write_all(b"\xc3\r\n").expect("split UTF-8 character");
        write!(request.wire, "{:x}\r\n", after.len() + 1).expect("start second chunk");
        request.wire.write_all(b"\xa9").expect("finish UTF-8 character");
        write!(request.wire, "{after}\r\n0\r\n\r\n").expect("write remaining frames");
    });
    let (handle, stream) = subscribe(&window, &fixture.origin, "/bots/abc/events", Some("41"));
    for (sequence, frame) in [
        json!({"kind": "connected"}),
        json!({"kind": "event", "id": "42", "event": "item", "data": "{\n\"text\": \"café\"}"}),
        json!({"kind": "event", "id": null, "event": "fragment", "data": "{}"}),
    ]
    .into_iter()
    .enumerate()
    {
        let received = frames
            .recv_timeout(Duration::from_secs(2))
            .expect("receive scoped frame");
        assert_eq!(
            received,
            json!({"connectionGeneration": "0", "sequence": sequence, "payload": frame})
        );
        invoke_window(
            &window,
            "acknowledge_daemon_stream",
            json!({"handle": handle, "sequence": sequence + 1}),
        )
        .expect("ignore an acknowledgment for a different frame");
        assert_eq!(
            frames.recv_timeout(Duration::from_millis(30)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        invoke_window(
            &window,
            "acknowledge_daemon_stream",
            json!({"handle": handle, "sequence": sequence}),
        )
        .expect("acknowledge delivery");
    }
    let response = stream
        .join()
        .expect("finish IPC stream")
        .expect("clean end of stream");
    assert_eq!(
        response,
        json!({"connectionGeneration": "0", "status": 200, "outcome": {"kind": "empty"}})
    );
    server.join().expect("finish HTTP fixture");
}

#[test]
fn the_stream_allowlist_excludes_other_endpoints_and_url_delimiters() {
    let fixture = LocalFixture::new();
    let (_app, window, frames) = fixture.streaming_app();
    for (path, cursor, field) in [
        ("/internal/shutdown", None, "path"),
        ("/bots", None, "path"),
        ("/bots/%2e%2e/events", None, "path"),
        ("/bots/abc/events?next=1", None, "path"),
        ("/conversations/events#suffix", None, "path"),
        ("/conversations/events", Some("1\n"), "lastEventId"),
    ] {
        let (_, stream) = subscribe(&window, &fixture.origin, path, cursor);
        let error = stream
            .join()
            .expect("finish IPC stream")
            .expect_err("reject invalid stream request");
        assert_eq!(error["code"], "shell_daemon_request_denied");
        assert_eq!(error["field"], field);
    }
    fixture
        .listener
        .set_nonblocking(true)
        .expect("check for network requests without blocking");
    assert!(
        matches!(fixture.listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
    assert!(frames.try_recv().is_err());
}

#[test]
fn cancelling_or_retiring_a_stream_closes_http_while_the_webview_is_behind() {
    for retire in [false, true] {
        let fixture = LocalFixture::new();
        let (_app, window, frames) = fixture.streaming_app();
        let server = fixture.serve_request("GET /conversations/events HTTP/1.1", |request| {
            assert!(!request.headers.contains_key("last-event-id"));
            request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 1000\r\n\r\nevent: caught_up\ndata: null\n\n").expect("open SSE stream");
            assert_eq!(request.wire.read(&mut [0]).expect("close HTTP with a frame pending"), 0);
        });
        let (handle, stream) = subscribe(&window, &fixture.origin, "/conversations/events", None);
        let frame = frames
            .recv_timeout(Duration::from_secs(2))
            .expect("receive connection frame");
        assert_eq!(frame["payload"]["kind"], "connected");
        let expected = if retire {
            window.state::<Proxy>().retire();
            "shell_connection_changed"
        } else {
            invoke_window(&window, "cancel_daemon_request", json!({"handle": handle}))
                .expect("cancel stream");
            "shell_daemon_request_cancelled"
        };
        let error = stream
            .join()
            .expect("finish IPC stream")
            .expect_err("stream stopped");
        assert_eq!(error["code"], expected);
        assert!(frames.try_recv().is_err());
        server.join().expect("daemon observed cancellation");
    }
}

#[test]
fn a_retired_stream_does_not_return_a_revocation_or_protocol_mismatch() {
    for (status, kind, body) in [
        ("401 Unauthorized", "problem", ""),
        (
            "409 Conflict",
            "protocol_mismatch",
            r#"{"code":"protocol_version_mismatch","protocolVersion":5}"#,
        ),
    ] {
        let fixture = LocalFixture::new();
        let (_app, window, frames) = fixture.streaming_app();
        let server = fixture.serve_request("GET /conversations/events HTTP/1.1", move |request| {
            write_response(&mut request.wire, status, body);
        });
        let (_, current) = subscribe(&window, &fixture.origin, "/conversations/events", None);
        let current = current
            .join()
            .expect("finish IPC stream")
            .expect("structured HTTP outcome");
        assert_eq!(current["connectionGeneration"], "0");
        assert_eq!(current["outcome"]["kind"], kind);
        server.join().expect("serve current response");

        let (started, in_flight) = mpsc::channel();
        let (retired, release) = mpsc::channel();
        let server = fixture.serve_request("GET /conversations/events HTTP/1.1", move |request| {
            started.send(()).expect("request in flight");
            release
                .recv_timeout(Duration::from_secs(2))
                .expect("retire before serving response");
            // The native request may already have closed the socket.
            let _ = write!(
                request.wire,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        });
        let (_, stale) = subscribe(&window, &fixture.origin, "/conversations/events", None);
        in_flight
            .recv_timeout(Duration::from_secs(2))
            .expect("request reached daemon");
        window.state::<Proxy>().retire();
        retired.send(()).expect("release terminal response");
        let error = stale
            .join()
            .expect("finish IPC stream")
            .expect_err("reject retired response");
        assert_eq!(error["code"], "shell_connection_changed");
        assert!(frames.try_recv().is_err());
        server.join().expect("serve stale response");
    }
}

fn subscribe(
    window: &WebviewWindow<MockRuntime>,
    origin: &str,
    path: &str,
    cursor: Option<&str>,
) -> (Value, thread::JoinHandle<Result<Value, Value>>) {
    let handle = json!({"expectedOrigin": origin, "connectionGeneration": "0", "cancellationId": uuid::Uuid::new_v4()});
    invoke_window(window, "register_daemon_request", json!({"handle": handle}))
        .expect("register stream");
    let args = json!({"handle": handle, "request": {"path": path, "lastEventId": cursor}, "frames": "__CHANNEL__:42"});
    let window = window.clone();
    let stream = thread::spawn(move || invoke_window(&window, "stream_daemon_events", args));
    (handle, stream)
}

struct LocalFixture {
    home: tempfile::TempDir,
    listener: TcpListener,
    origin: String,
    id: uuid::Uuid,
}

impl LocalFixture {
    fn new() -> Self {
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listen for Agent Daemon requests");
        let address = listener.local_addr().expect("loopback address");
        let home = tempfile::tempdir().expect("create Daemon Home");
        let id = uuid::Uuid::new_v4();
        std::fs::write(
            home.path().join("config.toml"),
            format!("listen_port = {}\n", address.port()),
        )
        .expect("set listen port");
        std::fs::write(home.path().join("instance-id"), id.to_string())
            .expect("write daemon identity");
        Self {
            home,
            listener,
            origin: format!("http://{address}"),
            id,
        }
    }

    fn app(&self) -> (App<MockRuntime>, WebviewWindow<MockRuntime>) {
        self.app_with(mock_builder())
    }

    fn streaming_app(
        &self,
    ) -> (
        App<MockRuntime>,
        WebviewWindow<MockRuntime>,
        Receiver<Value>,
    ) {
        let (send, receive) = mpsc::channel();
        let builder = mock_builder().channel_interceptor(move |_, _, _, body| {
            send.send(body.clone().deserialize().expect("decode channel frame"))
                .expect("record channel frame");
            true
        });
        let (app, window) = self.app_with(builder);
        (app, window, receive)
    }

    fn app_with(
        &self,
        builder: tauri::Builder<MockRuntime>,
    ) -> (App<MockRuntime>, WebviewWindow<MockRuntime>) {
        let connection = decode_connection(
            &json!({"baseUrl": self.origin, "token": "fixture", "localInstanceId": self.id})
                .to_string(),
        )
        .expect("valid local connection");
        let daemon = LocalDaemon::new(
            self.home.path().into(),
            None,
            DaemonHome::at(self.home.path()),
            None,
        );
        mock_window_with(
            builder,
            "main",
            Proxy::new(Some(connection), None),
            Some(daemon),
        )
    }

    fn reply(
        &self,
        expected_request: &'static str,
        status: &'static str,
        body: &'static str,
    ) -> thread::JoinHandle<()> {
        self.serve(expected_request, move |wire| {
            write_response(wire, status, body)
        })
    }

    fn serve(
        &self,
        expected_request: &'static str,
        respond: impl FnOnce(&mut TcpStream) + Send + 'static,
    ) -> thread::JoinHandle<()> {
        self.serve_request(expected_request, move |request| {
            assert_eq!(request.headers["accept"], "application/json");
            respond(&mut request.wire);
        })
    }

    fn serve_request(
        &self,
        expected_request: &'static str,
        respond: impl FnOnce(&mut WireRequest) + Send + 'static,
    ) -> thread::JoinHandle<()> {
        let listener = self.listener.try_clone().expect("share fixture listener");
        let id = self.id;
        thread::spawn(move || {
            let mut health = accept_request(&listener);
            assert_eq!(health.request, "GET /health HTTP/1.1");
            assert!(!health.headers.contains_key("authorization"));
            write_response(
                &mut health.wire,
                "200 OK",
                &json!({"service": SERVICE, "instanceId": id, "protocolVersion": PROTOCOL_VERSION})
                    .to_string(),
            );
            let mut request = accept_request(&listener);
            assert_eq!(request.request, expected_request);
            assert_eq!(
                request.headers.get("authorization").map(String::as_str),
                Some("Bearer fixture")
            );
            assert_eq!(
                request.headers.get("x-metheus-protocol-version"),
                Some(&PROTOCOL_VERSION.to_string())
            );
            respond(&mut request);
        })
    }
}

struct WireRequest {
    request: String,
    headers: std::collections::BTreeMap<String, String>,
    wire: TcpStream,
}

fn accept_request(listener: &TcpListener) -> WireRequest {
    let (wire, _) = listener.accept().expect("accept fixture request");
    wire.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .expect("set socket timeout");
    let mut reader = BufReader::new(wire);
    let mut request = String::new();
    reader.read_line(&mut request).expect("read request line");
    let mut headers = std::collections::BTreeMap::new();
    for line in reader.by_ref().lines() {
        let line = line.expect("read request header");
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').expect("HTTP header");
        headers.insert(name.to_ascii_lowercase(), value.trim().into());
    }
    WireRequest {
        request: request.trim_end().into(),
        headers,
        wire: reader.into_inner(),
    }
}

fn write_response(wire: &mut TcpStream, status: &str, body: &str) {
    write!(wire, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).expect("write daemon response");
}

fn json_request(
    window: &WebviewWindow<MockRuntime>,
    origin: &str,
    request: Value,
) -> Result<Value, Value> {
    invoke_window(
        window,
        "daemon_json_request",
        json!({"scope": {"expectedOrigin": origin, "connectionGeneration": "0"}, "request": request}),
    )
}

fn invoke(label: &str, proxy: Proxy, command: &str, body: Value) -> Result<Value, Value> {
    let (_app, window) = mock_window(label, proxy, None);
    invoke_window(&window, command, body)
}

fn mock_window(
    label: &str,
    proxy: Proxy,
    daemon: Option<LocalDaemon>,
) -> (App<MockRuntime>, WebviewWindow<MockRuntime>) {
    mock_window_with(mock_builder(), label, proxy, daemon)
}

fn mock_window_with(
    builder: tauri::Builder<MockRuntime>,
    label: &str,
    proxy: Proxy,
    daemon: Option<LocalDaemon>,
) -> (App<MockRuntime>, WebviewWindow<MockRuntime>) {
    let builder = builder
        .manage(proxy)
        .invoke_handler(tauri::generate_handler![
            daemon_json_request,
            sse::stream_daemon_events,
            sse::acknowledge_daemon_stream,
            probe_daemon_protocol,
            register_daemon_request,
            cancel_daemon_request,
        ]);
    let builder = if let Some(daemon) = daemon {
        builder.manage(daemon)
    } else {
        builder
    };
    let app = builder
        .build(mock_context(noop_assets()))
        .expect("build mock App");
    let window = WebviewWindowBuilder::new(&app, label, Default::default())
        .build()
        .expect("create mock WebView");
    (app, window)
}

fn invoke_window(
    window: &WebviewWindow<MockRuntime>,
    command: &str,
    body: Value,
) -> Result<Value, Value> {
    get_ipc_response(
        window,
        InvokeRequest {
            cmd: command.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .expect("valid app origin"),
            body: InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .map(|response| response.deserialize().expect("JSON response"))
}
