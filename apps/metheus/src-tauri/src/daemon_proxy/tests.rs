use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use metheus_daemon_instance::DaemonHome;
use metheus_protocol::{MIN_DAEMON_PROTOCOL_VERSION, PROTOCOL_VERSION, SERVICE};
use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::MockRuntime;
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::WebviewWindowBuilder;
use tauri::{App, WebviewWindow};

use super::*;
use crate::{decode_connection, LocalDaemon};

mod opened_files;
mod uploads;

const ATTACHMENT_PATH: &str =
    "/bots/ab193370-7814-45b9-9f33-6af3cf97818b/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5";
const ATTACHMENT_GET: &str = "GET /bots/ab193370-7814-45b9-9f33-6af3cf97818b/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5 HTTP/1.1";

#[test]
fn attachment_preview_preserves_the_daemon_media_type_and_bytes() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.serve_request(ATTACHMENT_GET, |request| {
        request.wire.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: 3\r\n\r\n\xc3\xa9\n",
        ).expect("serve attachment preview");
    });
    let response = invoke_window(
        &window,
        "preview_daemon_attachment",
        json!({
            "scope": {"expectedOrigin": fixture.origin, "connectionGeneration": "0"},
            "path": ATTACHMENT_PATH,
        }),
    )
    .expect("load attachment preview through IPC");
    assert_eq!(
        response,
        json!({
            "connectionGeneration": "0", "status": 200,
            "outcome": {"kind": "success", "value": {"contentType": "text/plain; charset=utf-8", "bytes": [195, 169, 10]}},
        })
    );
    server.join().expect("serve preview response");
}

#[test]
fn library_pdf_preview_binds_the_document_revision_and_physical_page() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let preview = |suffix: &str| {
        invoke_window(
            &window,
            "preview_daemon_attachment",
            json!({
                "scope": {"expectedOrigin": fixture.origin, "connectionGeneration": "0"},
                "path": format!("{}/revisions/{suffix}", ATTACHMENT_PATH.replace("attachments", "library")),
            }),
        )
    };
    for suffix in [
        "0/pages/2",
        "+1/pages/2",
        "9223372036854775808/pages/2",
        "1/pages/0",
        "1/pages/+2",
        "1/pages/2?foo",
        "1/pages/2/",
        "1/pages/../2",
        "1/image/extra",
        "0/image",
    ] {
        assert_eq!(
            preview(suffix).unwrap_err()["code"],
            "shell_daemon_request_denied"
        );
    }
    let server = fixture.serve_request(
        "GET /bots/ab193370-7814-45b9-9f33-6af3cf97818b/library/e30e61e5-aaea-4840-a622-ebe5167d4df5/revisions/1/pages/2 HTTP/1.1",
        |request| request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 4\r\n\r\n\x89PNG").unwrap(),
    );
    assert_eq!(
        preview("1/pages/2").unwrap()["outcome"]["value"]["bytes"],
        json!([137, 80, 78, 71])
    );
    server.join().unwrap();
    let server = fixture.serve_request(
        "GET /bots/ab193370-7814-45b9-9f33-6af3cf97818b/library/e30e61e5-aaea-4840-a622-ebe5167d4df5/revisions/1/image HTTP/1.1",
        |request| request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 4\r\n\r\n\x89PNG").unwrap(),
    );
    assert_eq!(
        preview("1/image").unwrap()["outcome"]["value"]["bytes"],
        json!([137, 80, 78, 71])
    );
    server.join().unwrap();
}

#[test]
fn attachment_preview_accepts_only_the_exact_thumbnail_route() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let preview = |suffix: &str| {
        invoke_window(
            &window,
            "preview_daemon_attachment",
            json!({
                "scope": {"expectedOrigin": fixture.origin, "connectionGeneration": "0"},
                "path": format!("{ATTACHMENT_PATH}{suffix}"),
            }),
        )
    };
    for suffix in [
        "/thumbnail/",
        "/thumbnail?path=/etc/passwd",
        "/../uploads",
        "/thumbnail%2f..",
    ] {
        assert_eq!(
            preview(suffix).unwrap_err()["code"],
            "shell_daemon_request_denied"
        );
    }
    let server = fixture.serve_request(
        "GET /bots/ab193370-7814-45b9-9f33-6af3cf97818b/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5/thumbnail HTTP/1.1",
        |request| request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 4\r\n\r\n\x89PNG").unwrap(),
    );
    assert_eq!(
        preview("/thumbnail").unwrap()["outcome"]["value"],
        json!({"contentType":"image/png", "bytes":[137,80,78,71]})
    );
    server.join().unwrap();
}

#[test]
fn attachment_preview_keeps_the_terminal_missing_and_expired_statuses() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    for (status_line, status, code) in [
        ("404 Not Found", 404, "attachment_not_found"),
        ("410 Gone", 410, "attachment_unavailable"),
    ] {
        let server = fixture.serve_request(ATTACHMENT_GET, move |request| {
            write_response(&mut request.wire, status_line, "");
        });
        let response = invoke_window(
            &window,
            "preview_daemon_attachment",
            json!({
                "scope": {"expectedOrigin": fixture.origin, "connectionGeneration": "0"},
                "path": ATTACHMENT_PATH,
            }),
        )
        .expect("return the terminal attachment outcome");
        server.join().expect("serve terminal response");
        assert_eq!(response["status"], status);
        assert_eq!(response["outcome"]["problem"]["code"], code);
    }
}

#[test]
fn attachment_download_saves_complete_chunks_without_overwriting_an_existing_file() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let directory = tempfile::tempdir().expect("create fixture Downloads");
    std::fs::write(directory.path().join("report.txt"), b"old").expect("create collision");
    let server = fixture.serve_request(ATTACHMENT_GET, |request| {
        request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nnew\r\n5\r\n data\r\n0\r\n\r\n")
            .expect("serve chunked attachment");
    });
    let response = download_into(
        &window,
        &fixture.origin,
        "report.txt",
        None,
        directory.path().into(),
    )
    .expect("save complete attachment");
    server.join().expect("serve download");
    let path = directory.path().join("1-report.txt");
    assert_eq!(
        response["outcome"],
        json!({"kind": "success", "value": path.display().to_string()})
    );
    assert_eq!(
        std::fs::read(&path).expect("read saved attachment"),
        b"new data"
    );
    assert_eq!(
        std::fs::read(directory.path().join("report.txt")).expect("read original"),
        b"old"
    );
}

#[test]
fn a_retired_or_cancelled_attachment_download_discards_an_in_flight_body() {
    for (retire, expected) in [
        (true, "shell_connection_changed"),
        (false, "shell_daemon_request_cancelled"),
    ] {
        let fixture = LocalFixture::new();
        let (_app, window) = fixture.app();
        let directory = tempfile::tempdir().expect("create fixture Downloads");
        let handle = json!({"expectedOrigin": fixture.origin, "connectionGeneration": "0", "cancellationId": uuid::Uuid::new_v4()});
        invoke_window(
            &window,
            "register_daemon_request",
            json!({"handle": handle}),
        )
        .expect("register attachment cancellation");
        let cancellation_id = serde_json::from_value(handle["cancellationId"].clone())
            .expect("valid cancellation ID");
        let (started, receiving) = mpsc::channel();
        let server = fixture.serve_request(ATTACHMENT_GET, move |request| {
            request
                .wire
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\npart\r\n")
                .expect("start an incomplete attachment response");
            started.send(()).expect("signal transfer in progress");
            assert_peer_closed(&mut request.wire);
        });
        let running = window.clone();
        let origin = fixture.origin.clone();
        let destination = directory.path().join("Downloads");
        let path = destination.clone();
        let download = thread::spawn(move || {
            download_into(&running, &origin, "report.txt", Some(cancellation_id), path)
        });
        receiving
            .recv_timeout(Duration::from_secs(2))
            .expect("transfer in progress");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !std::fs::read_dir(&destination)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| std::fs::read(entry.path()).is_ok_and(|bytes| bytes == b"part"))
        {
            assert!(
                std::time::Instant::now() < deadline,
                "first chunk must reach disk before EOF"
            );
            thread::sleep(Duration::from_millis(5));
        }
        if retire {
            window.state::<CurrentProxy>().get().retire();
        } else {
            invoke_window(&window, "cancel_daemon_request", json!({"handle": handle}))
                .expect("cancel download");
        }
        let error = download
            .join()
            .expect("download task finished")
            .expect_err("incomplete download rejected");
        assert_eq!(
            serde_json::to_value(error).expect("coded error")["code"],
            expected
        );
        assert!(destination.read_dir().unwrap().next().is_none());
        server
            .join()
            .expect("daemon observed the cancelled transfer");
    }
}

#[test]
fn attachment_download_accepts_text_above_the_old_inline_budget() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let directory = tempfile::tempdir().unwrap();
    let server = fixture.serve_request(ATTACHMENT_GET, |request| {
        request
            .wire
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 65537\r\n\r\n",
            )
            .unwrap();
        request.wire.write_all(&vec![b'a'; 65537]).unwrap();
    });
    download_into(
        &window,
        &fixture.origin,
        "log.txt",
        None,
        directory.path().to_owned(),
    )
    .unwrap();
    server.join().unwrap();
    assert_eq!(
        std::fs::read(directory.path().join("log.txt"))
            .unwrap()
            .len(),
        65537
    );
}

#[test]
fn both_attachment_commands_reject_over_limit_bodies() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let directory = tempfile::tempdir().expect("create fixture Downloads");
    let destination = directory.path().join("Downloads");
    for command in ["preview_daemon_attachment", "download_daemon_attachment"] {
        let server = fixture.serve_request(ATTACHMENT_GET, move |request| {
            if command == "preview_daemon_attachment" {
                request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 26214401\r\n\r\n")
                    .expect("send oversized Content-Length");
            } else {
                request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: Image/PNG; charset=binary\r\nTransfer-Encoding: chunked\r\n\r\n")
                    .expect("start chunked transfer");
                let chunk = vec![0; 1024 * 1024];
                for _ in 0..10 {
                    request.wire.write_all(b"100000\r\n").expect("send chunk size");
                    request.wire.write_all(&chunk).expect("send chunk body");
                    request.wire.write_all(b"\r\n").expect("end chunk");
                }
                request.wire.write_all(b"1\r\nc\r\n0\r\n\r\n").expect("send first byte past limit");
            }
        });
        let error = if command == "preview_daemon_attachment" {
            invoke_window(&window, command, json!({
                "scope": {"expectedOrigin": fixture.origin, "connectionGeneration": "0"}, "path": ATTACHMENT_PATH,
            })).expect_err("oversized preview rejected")
        } else {
            let error = download_into(
                &window,
                &fixture.origin,
                "report.txt",
                None,
                destination.clone(),
            )
            .expect_err("oversized chunked download rejected");
            serde_json::to_value(error).expect("coded error")
        };
        server.join().expect("serve over-limit response");
        assert_eq!(error["code"], "shell_attachment_too_large");
        let max_kib = if command == "preview_daemon_attachment" {
            25600
        } else {
            10240
        };
        assert_eq!(error["params"], json!({"max_kib": max_kib}));
        if command == "download_daemon_attachment" {
            assert!(destination.read_dir().unwrap().next().is_none());
        }
    }
}

#[test]
fn an_attachment_download_rejects_a_drive_qualified_filename() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let directory = tempfile::tempdir().expect("create fixture Downloads");
    let server = fixture.serve_request(ATTACHMENT_GET, |request| {
        write_response(&mut request.wire, "200 OK", "content");
    });
    let destination = directory.path().join("Downloads");
    let error = download_into(
        &window,
        &fixture.origin,
        "C:escape.txt",
        None,
        destination.clone(),
    )
    .expect_err("unsafe attachment filename rejected");
    server.join().expect("serve download");
    assert_eq!(
        serde_json::to_value(error).expect("coded error")["code"],
        "shell_filename_invalid"
    );
    assert!(!destination.exists());
}

#[test]
fn attachment_commands_require_the_main_webview_and_an_allowed_attachment_scope() {
    let origin = "https://daemon.example";
    let connection = decode_connection(&json!({"baseUrl": origin, "token": "fixture"}).to_string())
        .expect("valid fixture connection");
    for command in [
        "preview_daemon_attachment",
        "download_daemon_attachment",
        "open_daemon_attachment",
    ] {
        for (label, expected_origin, generation, path, code) in [
            (
                "secondary",
                origin,
                "0",
                ATTACHMENT_PATH,
                "shell_command_failed",
            ),
            (
                "main",
                "https://other.example",
                "0",
                ATTACHMENT_PATH,
                "shell_connection_changed",
            ),
            (
                "main",
                origin,
                "1",
                ATTACHMENT_PATH,
                "shell_connection_changed",
            ),
            (
                "main",
                origin,
                "0",
                "/internal/shutdown",
                "shell_daemon_request_denied",
            ),
            (
                "main",
                origin,
                "0",
                "/bots/%2e%2e/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5",
                "shell_daemon_request_denied",
            ),
        ] {
            let error = invoke(label, Proxy::new(Some(connection.clone()), ConnectionGeneration::INITIAL), command, json!({
                "scope": {"expectedOrigin": expected_origin, "connectionGeneration": generation},
                "path": path, "request": {"path": path, "filename": "report.txt"},
            })).expect_err("reject attachment request before contacting the daemon");
            assert_eq!(error["code"], code, "{command}: {error}");
        }
    }
}

#[test]
fn remote_attachment_open_uses_a_private_copy_of_the_paired_bytes_until_retirement() {
    let fixture = LocalFixture::new();
    let (_app, window) = opened_files::desktop(&fixture, fixture.home.path());
    // Exercise the remote client against a loopback test server without a local identity.
    let connection = Connection {
        base_url: fixture.origin.clone(),
        token: "remote".into(),
        local_instance_id: None,
        native_credential: None,
    };
    window
        .state::<CurrentProxy>()
        .replace(Proxy::new(Some(connection), ConnectionGeneration::INITIAL));
    let listener = fixture.listener.try_clone().unwrap();
    let server = thread::spawn(move || {
        let mut request = accept_request(&listener);
        assert_eq!(request.request, ATTACHMENT_GET);
        assert_eq!(request.headers["authorization"], "Bearer remote");
        assert_eq!(
            request.headers["x-metheus-protocol-version"],
            PROTOCOL_VERSION.to_string()
        );
        request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=/etc/passwd\r\nContent-Length: 8\r\n\r\n%PDF-1.7").unwrap();
    });
    let scope = serde_json::from_value(
        json!({"expectedOrigin":fixture.origin, "connectionGeneration":"0"}),
    )
    .unwrap();
    let (send, opened) = mpsc::channel();
    tauri::async_runtime::block_on(attachments::open_with(
        window.as_ref(),
        scope,
        ATTACHMENT_PATH.into(),
        None,
        move |path| {
            assert_eq!(path.extension().unwrap(), "pdf");
            assert_eq!(std::fs::read(path).unwrap(), b"%PDF-1.7");
            send.send(path.to_owned()).unwrap();
            Ok(())
        },
    ))
    .unwrap();
    server.join().unwrap();
    let copy = opened.try_recv().expect("opened the downloaded copy");
    assert!(copy.exists());
    window.state::<CurrentProxy>().get().retire();
    assert!(!copy.exists());
}

#[test]
fn attachment_download_rechecks_the_connection_after_the_complete_body() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let downloads = tempfile::tempdir().expect("create parent directory");
    let destination = downloads.path().join("Downloads");
    let server = fixture.serve_request(ATTACHMENT_GET, |request| {
        write_response(&mut request.wire, "200 OK", "complete body");
    });
    let scope = serde_json::from_value(
        json!({"expectedOrigin": fixture.origin, "connectionGeneration": "0"}),
    )
    .expect("valid scope");
    let request =
        serde_json::from_value(json!({"path": ATTACHMENT_PATH, "filename": "report.txt"}))
            .expect("valid request");
    let running = window.clone();
    let path = destination.clone();
    let error = tauri::async_runtime::block_on(attachments::download_to(
        window.as_ref(),
        scope,
        request,
        None,
        move || {
            running.state::<CurrentProxy>().get().retire();
            Ok(path)
        },
    ))
    .expect_err("a complete attachment can still become stale before saving");
    assert_eq!(
        serde_json::to_value(error).expect("coded error")["code"],
        "shell_connection_changed"
    );
    assert!(!destination.exists());
    server.join().expect("serve complete attachment");
}

#[test]
fn downloads_stage_outside_the_requests_lock_and_cancel_before_publication() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let directory = tempfile::tempdir().expect("create Downloads");
    let path = directory.path().to_owned();
    let server = fixture.serve_request(ATTACHMENT_GET, |request| {
        write_response(&mut request.wire, "200 OK", "complete body");
    });
    let handle: CancellationHandle = serde_json::from_value(json!({
        "expectedOrigin": fixture.origin, "connectionGeneration": "0", "cancellationId": uuid::Uuid::new_v4(),
    })).expect("valid cancellation handle");
    let scope = handle.scope.clone();
    let cancellation_id = handle.cancellation_id;
    let proxy = window.state::<CurrentProxy>().get();
    proxy
        .register(handle.clone())
        .expect("register the download");
    let (locating, location_requested) = mpsc::channel();
    let (proceed, ready) = mpsc::channel();
    let download = thread::spawn(move || {
        let request =
            serde_json::from_value(json!({"path": ATTACHMENT_PATH, "filename": "report.txt"}))
                .expect("valid download request");
        tauri::async_runtime::block_on(attachments::download_to(
            window.as_ref(),
            scope,
            request,
            Some(cancellation_id),
            move || {
                locating
                    .send(())
                    .expect("signal the download body was received");
                ready
                    .recv_timeout(Duration::from_secs(2))
                    .expect("allow staging once the lock is held");
                Ok(path)
            },
        ))
    });
    location_requested
        .recv_timeout(Duration::from_secs(2))
        .expect("the download reaches filesystem staging");
    {
        let requests = proxy.requests();
        proceed.send(()).expect("allow filesystem staging");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let staged = std::fs::read_dir(directory.path())
                .unwrap()
                .flatten()
                .any(|entry| {
                    std::fs::read(entry.path()).is_ok_and(|bytes| bytes == b"complete body")
                });
            if staged {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "staging must finish while the requests lock is held"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !directory.path().join("report.txt").exists(),
            "the final filename remains unpublished"
        );
        requests
            .get(&handle)
            .expect("download is still active")
            .token
            .cancel();
    }
    let error = download
        .join()
        .expect("download task finished")
        .expect_err("a staged download can still be cancelled");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_daemon_request_cancelled"
    );
    assert!(
        std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .is_none(),
        "cancellation removes the temporary file"
    );
    server.join().expect("serve complete attachment");
}

#[test]
fn cancelling_a_queued_download_removes_the_stage_before_the_worker_runs() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_owned();
    let server = fixture.serve_request(ATTACHMENT_GET, |request| {
        write_response(&mut request.wire, "200 OK", "");
    });
    let handle: CancellationHandle = serde_json::from_value(json!({
        "expectedOrigin": fixture.origin, "connectionGeneration": "0", "cancellationId": uuid::Uuid::new_v4(),
    })).unwrap();
    let proxy = window.state::<CurrentProxy>().get();
    proxy.register(handle.clone()).unwrap();
    let request =
        serde_json::from_value(json!({"path": ATTACHMENT_PATH, "filename": "report.txt"})).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (release, wait) = mpsc::channel();
    let error = runtime
        .block_on(attachments::download_to(
            window.as_ref(),
            handle.scope.clone(),
            request,
            Some(handle.cancellation_id),
            move || {
                // An empty body needs no blocking writes. Queue publication behind the
                // only worker and cancel on the runtime's next turn.
                tokio::task::spawn_blocking(move || wait.recv_timeout(Duration::from_secs(5)));
                tokio::spawn(async move { proxy.cancel(&handle) });
                Ok(path)
            },
        ))
        .expect_err("cancel the queued download");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_daemon_request_cancelled"
    );
    assert!(directory.path().read_dir().unwrap().next().is_none());
    release.send(()).expect("publication is still queued");
    drop(runtime);
    server.join().unwrap();
    assert!(!directory.path().join("report.txt").exists());
}

#[test]
fn json_request_debug_omits_request_body() {
    let request: JsonRequest = serde_json::from_value(json!({
        "method": "POST", "path": "/settings", "body": "private-key",
    }))
    .expect("decode request before validation");
    let debug = format!("{request:?}");
    assert!(debug.contains("<redacted 11 bytes>"));
    assert!(!debug.contains("private-key"));
    assert!(serde_json::from_value::<JsonRequest>(json!({
        "method": "GET", "path": "/bots", "headers": {"Authorization": "Bearer other"},
    }))
    .is_err());
}

fn download_into(
    window: &WebviewWindow<MockRuntime>,
    origin: &str,
    filename: &str,
    cancellation_id: Option<CancellationId>,
    directory: std::path::PathBuf,
) -> Result<Value, ShellError> {
    let scope =
        serde_json::from_value(json!({"expectedOrigin": origin, "connectionGeneration": "0"}))
            .expect("valid download scope");
    let request = serde_json::from_value(json!({"path": ATTACHMENT_PATH, "filename": filename}))
        .expect("valid download request");
    let response = tauri::async_runtime::block_on(attachments::download_to(
        window.as_ref(),
        scope,
        request,
        cancellation_id,
        move || Ok(directory),
    ))?;
    Ok(serde_json::to_value(response).expect("serialize download response"))
}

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
            Proxy::new(Some(connection.clone()), ConnectionGeneration::INITIAL),
            "daemon_json_request",
            json!({"scope": {"expectedOrigin": expected_origin, "connectionGeneration": generation}, "request": {"method": "GET", "path": "/bots"}}),
        )
        .expect_err("reject out-of-scope request");
        assert_eq!(error["code"], expected_code);
    }
    let error = invoke(
        "main",
        Proxy::new(None, ConnectionGeneration::INITIAL),
        "daemon_json_request",
        json!({"scope": {"expectedOrigin": origin, "connectionGeneration": "0"}, "request": {"method": "GET", "path": "/update"}}),
    )
    .expect_err("update status requires a pairing");
    assert_eq!(error["code"], "shell_connection_changed");
}

#[test]
fn same_origin_replacement_uses_the_new_token_and_rejects_the_old_generation() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let active = window.state::<CurrentProxy>();
    let previous = active.get();
    let mut replacement = previous.connection.clone().expect("paired fixture");
    replacement.token = "replacement-token".into();
    active.replace(Proxy::new(Some(replacement), previous.generation.next()));

    let error = json_request(
        &window,
        &fixture.origin,
        json!({"method": "POST", "path": "/update/install", "body": "{\"version\":\"2.0.0\"}"}),
    )
    .expect_err("an install from the old generation must be rejected even at the same origin");
    assert_eq!(error["code"], "shell_connection_changed");
    let server =
        fixture.serve_request_with_token("GET /bots HTTP/1.1", "replacement-token", |request| {
            write_response(&mut request.wire, "200 OK", "[]");
        });
    let response = invoke_window(
        &window,
        "daemon_json_request",
        json!({
            "scope": {"expectedOrigin": fixture.origin, "connectionGeneration": "1"},
            "request": {"method": "GET", "path": "/bots"},
        }),
    )
    .expect("new generation can use the replacement credential");
    assert_eq!(response["connectionGeneration"], "1");
    server.join().expect("serve the replacement request");
}

#[test]
fn remote_health_probes_reject_plain_http_to_public_ips() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "listen_port = 19123\n").unwrap();
    let origin = "http://8.8.8.8:8766";
    let remote = crate::Connection {
        base_url: origin.into(),
        token: "fixture".into(),
        local_instance_id: None,
        native_credential: None,
    };
    for connection in [None, Some(remote)] {
        let daemon = LocalDaemon::new(home.path().into(), None, DaemonHome::at(home.path()), None);
        let (_app, window) = mock_window(
            "main",
            Proxy::new(connection, ConnectionGeneration::INITIAL),
            Some(daemon),
        );
        let error = invoke_window(
            &window,
            "probe_daemon_protocol",
            json!({"scope": {"expectedOrigin": origin, "connectionGeneration": "0"}}),
        )
        .expect_err("public IP addresses require HTTPS");
        assert_eq!(error["code"], "shell_daemon_address_invalid");
    }
}

#[test]
fn restored_remote_http_pairing_probes_and_fetches_bots_without_a_local_identity() {
    let fixture = LocalFixture::new();
    let saved = json!({"baseUrl": fixture.origin, "token": "fixture"});
    let connection = decode_connection(&saved.to_string()).unwrap();
    let home = tempfile::tempdir().unwrap();
    let daemon = LocalDaemon::new(home.path().into(), None, DaemonHome::at(home.path()), None);
    let (_app, window) = mock_window(
        "main",
        Proxy::new(Some(connection), ConnectionGeneration::INITIAL),
        Some(daemon),
    );
    let server = fixture.reply("GET /bots HTTP/1.1", "200 OK", "[]");
    let health = invoke_window(
        &window,
        "probe_daemon_protocol",
        json!({"scope": {"expectedOrigin": fixture.origin, "connectionGeneration": "0"}}),
    )
    .unwrap();
    assert_eq!(health["instanceId"], fixture.id.to_string());
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method": "GET", "path": "/bots"}),
    )
    .unwrap();
    assert_eq!(response["status"], 200);
    server.join().unwrap();
}

#[test]
fn scoped_health_probes_return_the_observed_daemon_protocol_and_identity() {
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
            Proxy::new(Some(connection.clone()), ConnectionGeneration::INITIAL),
            "probe_daemon_protocol",
            json!({"scope": {"expectedOrigin": expected_origin, "connectionGeneration": generation}}),
        )
        .expect_err("reject out-of-scope probe before opening a connection");
        assert_eq!(error["code"], expected_code);
    }

    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let listener = fixture
        .listener
        .try_clone()
        .expect("share fixture listener");
    let instance_id = fixture.id;
    let old_protocol = MIN_DAEMON_PROTOCOL_VERSION - 1;
    let server = thread::spawn(move || {
        let mut request = accept_request(&listener);
        assert_eq!(request.request, "GET /health HTTP/1.1");
        assert!(!request.headers.contains_key("authorization"));
        let health =
            json!({"service": SERVICE, "instanceId": instance_id, "protocolVersion": old_protocol});
        write_response(&mut request.wire, "200 OK", &health.to_string());
    });
    let observation = invoke_window(
        &window,
        "probe_daemon_protocol",
        json!({"scope": {"expectedOrigin": fixture.origin, "connectionGeneration": "0"}}),
    )
    .expect("probe verified local daemon");
    assert_eq!(
        observation,
        json!({
            "connectionGeneration": "0", "instanceId": instance_id, "protocolVersion": old_protocol,
        })
    );
    server.join().expect("serve the health response");
}

#[test]
fn json_requests_reject_routes_and_methods_outside_the_allowlist() {
    let origin = "https://daemon.example";
    let connection = decode_connection(&json!({"baseUrl": origin, "token": "fixture"}).to_string())
        .expect("valid fixture connection");
    for request in [
        json!({"method": "POST", "path": "/internal/shutdown"}),
        json!({"method": "GET", "path": "/internal/diagnostics"}),
        json!({"method": "POST", "path": "/diagnostics"}),
        json!({"method": "HEAD", "path": "/diagnostics"}),
        json!({"method": "GET", "path": "/diagnostics?"}),
        json!({"method": "GET", "path": "/diagnostics?detail=true"}),
        json!({"method": "POST", "path": "/update"}),
        json!({"method": "GET", "path": "/update/install"}),
        json!({"method": "GET", "path": "/update?"}),
        json!({"method": "POST", "path": "/update/install?force=true"}),
        json!({"method": "POST", "path": "/api/pairing/exchange"}),
        json!({"method": "DELETE", "path": "/bot-deletions/abc"}),
        json!({"method": "GET", "path": "/bot-deletions/abc/retry"}),
        json!({"method": "POST", "path": "/bot-deletions/abc/retry?force=true"}),
        json!({"method": "GET", "path": "/bots/abc/events"}),
        json!({"method": "POST", "path": "/bots/abc/capabilities"}),
        json!({"method": "GET", "path": "/bots/abc/capabilities?open=true"}),
        json!({"method": "GET", "path": "/bots/abc/computer/open"}),
        json!({"method": "POST", "path": "/bots/abc/computer/open", "body":"{}"}),
        json!({"method": "POST", "path": "/bots/abc/computer/thumbnail"}),
        json!({"method": "GET", "path": "/bots/abc/computer/thumbnail?display=1"}),
        json!({"method": "POST", "path": "/bots/abc/computer/control"}),
        json!({"method": "GET", "path": "/bots/abc/attachments/def"}),
        json!({"method": "GET", "path": format!("{ATTACHMENT_PATH}/thumbnail")}),
        json!({"method": "POST", "path": "/bots/abc/uploads?target=chat", "body":"{}"}),
        json!({"method": "DELETE", "path": "/bots/abc/uploads/def"}),
        json!({"method": "GET", "path": "/bots/%2e%2e"}),
        json!({"method": "GET", "path": "/bots/%2Finternal"}),
        json!({"method": "GET", "path": "//other.example/bots"}),
        json!({"method": "GET", "path": "/bots?unexpected=1"}),
        json!({"method": "PUT", "path": "/bots"}),
        json!({"method": "GET", "path": "/bots/abc/library?query=private"}),
        json!({"method": "POST", "path": "/bots/abc/library/search?query=private"}),
        json!({"method": "GET", "path": "/bots/abc/library/search"}),
        json!({"method": "GET", "path": "/bots/abc/library/def/content"}),
        json!({"method": "GET", "path": "/conversations/search"}),
        json!({"method": "POST", "path": "/conversations/search?query=private"}),
        json!({"method": "DELETE", "path": "/spaces"}),
        json!({"method": "GET", "path": "/spaces?unexpected=1"}),
        json!({"method": "GET", "path": "/spaces/abc"}),
        json!({"method": "PATCH", "path": "/spaces"}),
        json!({"method": "PATCH", "path": "/spaces/abc?unexpected=1"}),
        json!({"method": "DELETE", "path": "/spaces/abc/bots"}),
        json!({"method": "POST", "path": "/spaces/abc"}),
        json!({"method": "PATCH", "path": "/bots/abc/scheduled-tasks/failures/def"}),
        json!({"method": "POST", "path": "/bots/abc/tools/def/retry"}),
        json!({"method": "GET", "path": "/credential-recoveries"}),
    ] {
        let error = invoke(
            "main",
            Proxy::new(Some(connection.clone()), ConnectionGeneration::INITIAL),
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
        json!({"method": "GET", "path": "/bots"}),
    )
    .expect("get Bot list through IPC");
    assert_eq!(
        response,
        json!({"connectionGeneration": "0", "status": 200, "outcome": {"kind": "json", "body": []}})
    );
    server.join().expect("daemon served request");
}

#[test]
fn spaces_can_be_listed_created_renamed_and_deleted_through_the_authenticated_json_proxy() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    for (request, line) in [
        (
            json!({"method":"GET", "path":"/spaces"}),
            "GET /spaces HTTP/1.1",
        ),
        (
            json!({"method":"POST", "path":"/spaces", "body":r#"{"name":"Work"}"#}),
            "POST /spaces HTTP/1.1",
        ),
        (
            json!({"method":"PATCH", "path":"/spaces/abc", "body":r#"{"name":"Projects"}"#}),
            "PATCH /spaces/abc HTTP/1.1",
        ),
        (
            json!({"method":"DELETE", "path":"/spaces/abc"}),
            "DELETE /spaces/abc HTTP/1.1",
        ),
    ] {
        let server = fixture.reply(line, "200 OK", "[]");
        let response = json_request(&window, &fixture.origin, request).unwrap();
        assert_eq!(response["status"], 200);
        server.join().unwrap();
    }
}

#[test]
fn bot_deletions_use_the_authenticated_json_proxy() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    for (request, line) in [
        (
            json!({"method":"GET", "path":"/bot-deletions"}),
            "GET /bot-deletions HTTP/1.1",
        ),
        (
            json!({"method":"POST", "path":"/bot-deletions/abc/retry"}),
            "POST /bot-deletions/abc/retry HTTP/1.1",
        ),
    ] {
        let server = fixture.reply(line, "200 OK", "[]");
        let response = json_request(&window, &fixture.origin, request).unwrap();
        assert_eq!(response["status"], 200);
        server.join().unwrap();
    }
}

#[test]
fn library_queries_use_the_authenticated_json_proxy() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    for (request, line) in [
        (
            json!({"method":"GET", "path":"/bots/abc/library"}),
            "GET /bots/abc/library HTTP/1.1",
        ),
        (
            json!({"method":"GET", "path":"/bots/abc/library?filter=media&limit=2&cursor=opaque"}),
            "GET /bots/abc/library?filter=media&limit=2&cursor=opaque HTTP/1.1",
        ),
        (
            json!({"method":"POST", "path":"/bots/abc/library/search", "body":r#"{"query":"report"}"#}),
            "POST /bots/abc/library/search HTTP/1.1",
        ),
        (
            json!({"method":"POST", "path":"/bots/ab193370-7814-45b9-9f33-6af3cf97818b/library/e30e61e5-aaea-4840-a622-ebe5167d4df5/preview", "body":r#"{"documentRevision":1,"locator":{"chunkIndex":2}}"#}),
            "POST /bots/ab193370-7814-45b9-9f33-6af3cf97818b/library/e30e61e5-aaea-4840-a622-ebe5167d4df5/preview HTTP/1.1",
        ),
        (
            json!({"method":"GET", "path":"/bots/abc/library/e30e61e5-aaea-4840-a622-ebe5167d4df5"}),
            "GET /bots/abc/library/e30e61e5-aaea-4840-a622-ebe5167d4df5 HTTP/1.1",
        ),
    ] {
        let server = fixture.reply(line, "200 OK", "{}");
        let response = json_request(&window, &fixture.origin, request).unwrap();
        assert_eq!(response["status"], 200);
        server.join().unwrap();
    }
}

#[test]
fn collaboration_only_proxies_versioned_actions_and_scoped_navigation() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let bot = uuid::Uuid::new_v4();
    let request = uuid::Uuid::new_v4();
    let path = format!("/bots/{bot}/collaborations/{request}");
    let body = r#"{"version":1,"action":"approve"}"#;
    for action in ["approve", "decline", "cancel", "cancel_group"] {
        let malformed = json!({"version":1,"action":{(action):null}}).to_string();
        let request = json!({"method":"POST", "path":path, "body":malformed});
        assert_eq!(
            json_request(&window, &fixture.origin, request).unwrap_err()["code"],
            "shell_daemon_request_denied"
        );
    }
    for denied in [
        json!({"method":"GET", "path":path}),
        json!({"method":"POST", "path":path}),
        json!({"method":"POST", "path":path, "body":r#"[1,"approve"]"#}),
        json!({"method":"POST", "path":path, "body":r#"{"version":1,"version":1,"action":"approve"}"#}),
        json!({"method":"POST", "path":path, "body":r#"{"version":1,"action":"approve","desktop":"spoof"}"#}),
        json!({"method":"POST", "path":path, "body":r#"{"version":0,"action":"cancel"}"#}),
        json!({"method":"POST", "path":path, "body":r#"{"version":1,"action":"read"}"#}),
        json!({"method":"POST", "path":path.replace(&bot.to_string(), "other"), "body":body}),
        json!({"method":"POST", "path":path.replace(&request.to_string(), "other"), "body":body}),
        json!({"method":"POST", "path":format!("{path}?force=true"), "body":body}),
        json!({"method":"POST", "path":format!("{path}/destination"), "body":body}),
        json!({"method":"GET", "path":format!("{path}/destination?text=true")}),
    ] {
        assert_eq!(
            json_request(&window, &fixture.origin, denied).unwrap_err()["code"],
            "shell_daemon_request_denied"
        );
    }
    let server = fixture.reply(format!("POST {path} HTTP/1.1"), "202 Accepted", "");
    assert_eq!(
        json_request(
            &window,
            &fixture.origin,
            json!({"method":"POST", "path":path, "body":body})
        )
        .unwrap()["status"],
        202
    );
    server.join().unwrap();
    let server = fixture.reply(format!("GET {path}/destination HTTP/1.1"), "200 OK", "{}");
    assert_eq!(
        json_request(
            &window,
            &fixture.origin,
            json!({"method":"GET", "path":format!("{path}/destination")})
        )
        .unwrap()["status"],
        200
    );
    server.join().unwrap();
}

#[test]
fn source_navigation_requires_an_exact_saved_reply_and_issued_id() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let bot = uuid::Uuid::new_v4();
    let link = uuid::Uuid::new_v4();
    let path = format!("/bots/{bot}/messages/12/sources/{link}");
    for request in [
        json!({"method":"GET", "path":path.replace("/12/", "/0/")}),
        json!({"method":"GET", "path":path.replace(&link.to_string(), "invalid")}),
        json!({"method":"GET", "path":format!("{path}?body=true")}),
        json!({"method":"POST", "path":path}),
    ] {
        assert_eq!(
            json_request(&window, &fixture.origin, request).unwrap_err()["code"],
            "shell_daemon_request_denied"
        );
    }
    let server = fixture.reply(format!("GET {path} HTTP/1.1"), "200 OK", "{}");
    assert_eq!(
        json_request(
            &window,
            &fixture.origin,
            json!({"method":"GET","path":path})
        )
        .unwrap()["status"],
        200
    );
    server.join().unwrap();
}

#[test]
fn library_transcription_only_allows_scoped_status_plan_request_and_cancel() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let bot = "ab193370-7814-45b9-9f33-6af3cf97818b";
    let doc = "e30e61e5-aaea-4840-a622-ebe5167d4df5";
    let path = format!("/bots/{bot}/library/{doc}/transcription");
    let id = uuid::Uuid::new_v4();
    for request in [
        json!({"method":"GET", "path":path.replace(bot, "bad")}),
        json!({"method":"POST", "path":path.replace(doc, "search")}),
        json!({"method":"GET", "path":format!("{path}/plan")}),
        json!({"method":"GET", "path":format!("{path}?approve=true")}),
        json!({"method":"POST", "path":format!("{path}/{id}")}),
        json!({"method":"DELETE", "path":format!("{path}/plan")}),
        json!({"method":"DELETE", "path":format!("{path}/{id}?all=true")}),
        json!({"method":"DELETE", "path":path}),
    ] {
        let error = json_request(&window, &fixture.origin, request).unwrap_err();
        assert_eq!(error["code"], "shell_daemon_request_denied");
    }
    for (method, suffix) in [
        ("GET", ""),
        ("POST", "/plan"),
        ("POST", ""),
        ("DELETE", "/78475ac5-aed3-4dc7-9e9b-1c1ba27863d8"),
    ] {
        let route = format!("{path}{suffix}");
        let server = fixture.reply(format!("{method} {route} HTTP/1.1"), "200 OK", "{}");
        let body = (method == "POST")
            .then_some(r#"{"document_revision":1,"selection":{"kind":"first"},"max_tokens":null}"#);
        let response = json_request(
            &window,
            &fixture.origin,
            json!({"method":method,"path":route,"body":body}),
        )
        .unwrap();
        assert_eq!(response["status"], 200);
        server.join().unwrap();
    }
}

#[test]
fn library_removal_allows_only_a_single_document_through_the_authenticated_json_proxy() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let bot = "ab193370-7814-45b9-9f33-6af3cf97818b";
    let id = "e30e61e5-aaea-4840-a622-ebe5167d4df5";
    let path = format!("/bots/{bot}/library/{id}");
    for request in [
        json!({"method":"DELETE", "path":format!("/bots/abc/library/{id}")}),
        json!({"method":"DELETE", "path":format!("/bots/{bot}/library/search")}),
        json!({"method":"DELETE", "path":format!("/bots/{bot}/library/search/authorization")}),
        json!({"method":"DELETE", "path":format!("/bots/{bot}/library/{id}/authorization?other=true")}),
        json!({"method":"DELETE", "path":format!("/bots/{bot}/library")}),
        json!({"method":"DELETE", "path":format!("{path}/content")}),
        json!({"method":"DELETE", "path":format!("{path}?force=true")}),
        json!({"method":"DELETE", "path":path, "body":"{}"}),
    ] {
        let error = json_request(&window, &fixture.origin, request).unwrap_err();
        assert_eq!(error["code"], "shell_daemon_request_denied");
    }
    let revoke = fixture.reply("DELETE /bots/ab193370-7814-45b9-9f33-6af3cf97818b/library/e30e61e5-aaea-4840-a622-ebe5167d4df5/authorization HTTP/1.1", "204 No Content", "");
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method":"DELETE", "path":format!("{path}/authorization")}),
    )
    .unwrap();
    assert_eq!(response["status"], 204);
    revoke.join().unwrap();
    let server = fixture.reply("DELETE /bots/ab193370-7814-45b9-9f33-6af3cf97818b/library/e30e61e5-aaea-4840-a622-ebe5167d4df5 HTTP/1.1", "204 No Content", "");
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method":"DELETE", "path":path}),
    )
    .unwrap();
    assert_eq!(response["status"], 204);
    server.join().unwrap();
}

#[test]
fn message_search_uses_the_authenticated_json_proxy() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.reply("POST /conversations/search HTTP/1.1", "200 OK", "[]");
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method":"POST", "path":"/conversations/search", "body":r#"{"query":"hello"}"#}),
    )
    .unwrap();
    assert_eq!(response["outcome"]["body"], json!([]));
    server.join().unwrap();
}

#[test]
fn bot_capabilities_use_the_authenticated_json_proxy() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.reply(
        "GET /bots/abc/capabilities HTTP/1.1",
        "200 OK",
        r#"{"botComputer":"paused"}"#,
    );
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method":"GET", "path":"/bots/abc/capabilities"}),
    )
    .unwrap();
    assert_eq!(response["outcome"]["body"]["botComputer"], "paused");
    server.join().unwrap();
}

#[test]
fn bot_screen_operations_use_the_paired_json_proxy_only_from_main() {
    for (method, operation, expected) in [
        ("POST", "open", "POST /bots/abc/computer/open HTTP/1.1"),
        ("POST", "cancel", "POST /bots/abc/computer/cancel HTTP/1.1"),
        (
            "POST",
            "control",
            "POST /bots/abc/computer/control HTTP/1.1",
        ),
        (
            "GET",
            "thumbnail",
            "GET /bots/abc/computer/thumbnail HTTP/1.1",
        ),
    ] {
        let path = format!("/bots/abc/computer/{operation}");
        let mut request = json!({"method":method, "path":path});
        if operation == "control" {
            request["body"] = json!(r#"{"action":"takeover"}"#);
        } else if operation == "cancel" {
            request["body"] = json!(r#"{"request":"8c9570ec-eacd-4677-8513-7a308f7a3729"}"#);
        }
        let fixture = LocalFixture::new();
        let (_app, window) = fixture.app();
        let server = fixture.reply(expected, "200 OK", r#"{"screen":"active"}"#);
        let response = json_request(&window, &fixture.origin, request.clone()).unwrap();
        assert_eq!(response["outcome"]["body"]["screen"], "active");
        server.join().unwrap();
        let error = invoke(
            "other",
            Proxy::new(None, ConnectionGeneration::INITIAL),
            "daemon_json_request",
            json!({"scope":{"expectedOrigin": fixture.origin,"connectionGeneration":"0"},"request":request}),
        ).unwrap_err();
        assert_eq!(error["code"], "shell_command_failed");
    }
}

#[test]
fn oversized_screen_data_cannot_reach_the_webview() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.serve("GET /bots/abc/computer/thumbnail HTTP/1.1", |wire| {
        write_response(
            wire,
            "200 OK",
            &json!({"jpeg":"A".repeat(65536)}).to_string(),
        );
    });
    let error = json_request(
        &window,
        &fixture.origin,
        json!({"method":"GET", "path":"/bots/abc/computer/thumbnail"}),
    )
    .expect_err("oversized thumbnail");
    server.join().unwrap();
    assert_eq!(error["code"], "shell_daemon_response_invalid");
}

#[test]
fn diagnostics_sanitizes_the_remote_response_before_it_reaches_ipc() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let body = r#"{
        "buildVersion":"invalid build", "protocolVersion":7, "os":"linux",
        "osVersion":"6.12.1", "arch":"x86_64", "uptimeSeconds":42,
        "recentErrors":[
            {"errorCode":"fixture_error","target":"metheus_agent_daemon::api","timestamp":"2026-01-01T01:00:00+01:00"},
            {"errorCode":"private token","target":"metheus_lookalike::api","timestamp":"2026-01-01T00:00:00Z","message":"private message"},
            {"errorCode":"bad_time","target":"metheus_agent_daemon::api","timestamp":"private timestamp"}
        ],
        "lastPanic":{"timestamp":"2026-01-01T00:00:00Z","version":"private version","location":"C:\\Users\\private\\src\\main.rs:12","message":"private panic"}
    }"#;
    let server = fixture.reply("GET /diagnostics HTTP/1.1", "200 OK", body);
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method": "GET", "path": "/diagnostics"}),
    )
    .expect("get diagnostics through IPC");
    server.join().expect("daemon served diagnostics");
    assert_eq!(response["connectionGeneration"], "0");
    assert_eq!(response["status"], 200);
    assert_eq!(
        response["outcome"]["body"],
        json!({
            "buildVersion": "invalid", "protocolVersion": 7, "os": "linux",
            "osVersion": "6.12.1", "arch": "x86_64", "uptimeSeconds": 42,
            "recentErrors": [
                {"errorCode": "fixture_error", "target": "metheus_agent_daemon::api", "timestamp": "2026-01-01T00:00:00Z"},
                {"errorCode": "invalid", "target": "invalid", "timestamp": "2026-01-01T00:00:00Z"}
            ],
            "lastPanic": {"timestamp": "2026-01-01T00:00:00Z", "version": "invalid", "location": "redacted"}
        })
    );
}

#[test]
fn diagnostics_rejects_an_oversized_remote_body() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.serve("GET /diagnostics HTTP/1.1", |wire| {
        wire.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 131072\r\n\r\n")
            .expect("announce an oversized diagnostics response");
    });
    let error = json_request(
        &window,
        &fixture.origin,
        json!({"method": "GET", "path": "/diagnostics"}),
    )
    .expect_err("oversized diagnostics must not reach the WebView");
    server.join().expect("daemon served diagnostics");
    assert_eq!(error["code"], "shell_daemon_response_invalid");
}

#[test]
fn desktop_diagnostics_works_without_pairing_and_requires_the_main_webview() {
    use tracing_subscriber::layer::SubscriberExt;

    let profile = tempfile::tempdir().expect("create a desktop profile");
    std::fs::write(
        profile.path().join("last-panic.json"),
        r#"{"timestamp":"2026-01-01T00:00:00Z","version":"1.2.3","location":"apps/metheus/src-tauri/src/main.rs:42","message":"private panic"}"#,
    )
    .expect("seed the desktop panic file");
    let (app, window) = mock_window_with(
        mock_builder().manage(metheus_logging::Diagnostics::new(Some(profile.path()))),
        "main",
        Proxy::new(None, ConnectionGeneration::INITIAL),
        None,
    );
    let diagnostics = app.state::<metheus_logging::Diagnostics>();
    let subscriber = tracing_subscriber::registry().with(diagnostics.error_layer());
    tracing::subscriber::with_default(subscriber, || {
        tracing::error!(
            error_code = "fixture_desktop",
            file = "/private/path",
            "private message"
        );
    });
    let mut response = invoke_window(&window, "desktop_diagnostics", json!({})).unwrap();
    let fields = response.as_object_mut().unwrap();
    let errors = fields.remove("recentErrors").unwrap();
    let mut errors = errors.as_array().unwrap().clone();
    assert_eq!(errors.len(), 1);
    let timestamp = errors[0]
        .as_object_mut()
        .unwrap()
        .remove("timestamp")
        .unwrap();
    assert!(timestamp.as_str().is_some_and(|value| value.ends_with('Z')));
    assert_eq!(
        errors,
        [json!({"errorCode": "fixture_desktop", "target": module_path!()})]
    );
    let os_version = fields.remove("osVersion").unwrap();
    assert!(os_version
        .as_str()
        .is_some_and(|version| !version.is_empty()));
    assert_eq!(
        response,
        json!({
            "appVersion": window.package_info().version.to_string(),
            "protocolVersion": PROTOCOL_VERSION,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "lastPanic": {"timestamp": "2026-01-01T00:00:00Z", "version": "1.2.3", "location": "apps/metheus/src-tauri/src/main.rs:42"},
        })
    );
    let error = invoke(
        "secondary",
        Proxy::new(None, ConnectionGeneration::INITIAL),
        "desktop_diagnostics",
        json!({}),
    )
    .expect_err("desktop diagnostics requires the main WebView");
    assert_eq!(error["code"], "shell_command_failed");
}

#[test]
fn scheduled_run_failure_dismissal_reaches_the_paired_daemon() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let path = "/bots/ab193370-7814-45b9-9f33-6af3cf97818b/scheduled-tasks/failures/63864e01-c061-4b58-bc36-1383b333cef5";
    let server = fixture.reply(
        "DELETE /bots/ab193370-7814-45b9-9f33-6af3cf97818b/scheduled-tasks/failures/63864e01-c061-4b58-bc36-1383b333cef5 HTTP/1.1",
        "204 No Content", "",
    );
    let response = json_request(
        &window,
        &fixture.origin,
        json!({"method": "DELETE", "path": path}),
    )
    .expect("dismiss the exact scheduled Run through IPC");
    assert_eq!(response["status"], 204);
    server.join().expect("daemon received dismissal");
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
fn an_unverified_or_outdated_loopback_instance_never_receives_the_device_bearer() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    for (id, version, path, expected) in [
        (
            uuid::Uuid::new_v4(),
            PROTOCOL_VERSION,
            "/bots",
            "shell_local_daemon_unverified",
        ),
        (
            uuid::Uuid::new_v4(),
            MIN_DAEMON_PROTOCOL_VERSION - 1,
            "/update",
            "shell_local_daemon_unverified",
        ),
        (
            fixture.id,
            MIN_DAEMON_PROTOCOL_VERSION - 1,
            "/bots",
            "protocol_version_mismatch",
        ),
    ] {
        let listener = fixture
            .listener
            .try_clone()
            .expect("share fixture listener");
        let server = thread::spawn(move || {
            let mut health = accept_request(&listener);
            assert_eq!(health.request, "GET /health HTTP/1.1");
            assert!(!health.headers.contains_key("authorization"));
            let body = json!({"service": SERVICE, "instanceId": id, "protocolVersion": version});
            write_response(&mut health.wire, "200 OK", &body.to_string());
        });
        let error = json_request(
            &window,
            &fixture.origin,
            json!({"method": "GET", "path": path}),
        )
        .expect_err("reject the loopback instance before sending a paired request");
        server.join().expect("finish unauthenticated health probe");
        assert_eq!(error["code"], expected);
    }
    fixture
        .listener
        .set_nonblocking(true)
        .expect("check fixture without blocking");
    assert!(
        matches!(fixture.listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn a_verified_outdated_loopback_instance_receives_paired_update_requests() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    for (method, path, status, code) in [
        ("GET", "/update", "200 OK", 200),
        ("POST", "/update/install", "202 Accepted", 202),
    ] {
        let listener = fixture
            .listener
            .try_clone()
            .expect("share fixture listener");
        let id = fixture.id;
        let server = thread::spawn(move || {
            let mut health = accept_request(&listener);
            assert_eq!(health.request, "GET /health HTTP/1.1");
            assert!(!health.headers.contains_key("authorization"));
            write_response(&mut health.wire, "200 OK", &json!({
                "service": SERVICE, "instanceId": id, "protocolVersion": MIN_DAEMON_PROTOCOL_VERSION - 1,
            }).to_string());
            let mut request = accept_request(&listener);
            assert_eq!(request.request, format!("{method} {path} HTTP/1.1"));
            assert_eq!(request.headers["authorization"], "Bearer fixture");
            write_response(&mut request.wire, status, r#"{"version":"2.0.0"}"#);
        });
        let response = json_request(
            &window,
            &fixture.origin,
            json!({"method": method, "path": path}),
        )
        .expect("proxy the exact paired update operation");
        assert_eq!(response["status"], code);
        server.join().expect("serve the update request");
    }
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
        assert_peer_closed(wire);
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
            r#"{"code":"protocol_version_mismatch","protocolVersion":6}"#,
            "json",
        ),
        (
            "400 Bad Request",
            400,
            r#"{"code":"protocol_version_mismatch","protocolVersion":6}"#,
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
            r#"{"code":"protocol_version_mismatch","protocolVersion":6}"#,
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
fn a_daemon_protocol_conflict_blocks_later_ordinary_requests_but_allows_updates() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.reply(
        "GET /bots HTTP/1.1",
        "409 Conflict",
        r#"{"code":"protocol_version_mismatch","protocolVersion":9}"#,
    );
    let bots = || {
        json_request(
            &window,
            &fixture.origin,
            json!({"method": "GET", "path": "/bots"}),
        )
    };
    let mismatch = bots().expect("structured conflict from the daemon");
    server.join().expect("daemon served the initial request");
    assert_eq!(mismatch["status"], 409);
    assert_eq!(
        mismatch["outcome"],
        json!({"kind": "protocol_mismatch", "protocolVersion": 9})
    );

    for (method, path, request_line, line, status) in [
        ("GET", "/update", "GET /update HTTP/1.1", "200 OK", 200),
        (
            "POST",
            "/update/install",
            "POST /update/install HTTP/1.1",
            "202 Accepted",
            202,
        ),
    ] {
        let server = fixture.reply(request_line, line, r#"{"version":"2.0.0"}"#);
        let response = json_request(
            &window,
            &fixture.origin,
            json!({"method": method, "path": path}),
        )
        .expect("the paired update operation is still allowed");
        assert_eq!(response["status"], status);
        server.join().expect("daemon served the update operation");
    }

    assert_eq!(
        bots().expect("the proxy returns the cached protocol conflict"),
        mismatch
    );
    fixture.listener.set_nonblocking(true).unwrap();
    assert!(
        matches!(fixture.listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn json_proxy_forwards_future_daemon_problems_and_rejects_invalid_problems() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    for (body, expected) in [
        (
            r#"{"code":"future_daemon_failure","message":"Diagnostic","params":{"seconds":8}}"#,
            json!({"kind": "unknown_daemon_problem", "code": "future_daemon_failure", "message": "Diagnostic"}),
        ),
        (
            r#"{"code":"shell_connection_changed","message":"Forged shell problem"}"#,
            json!({"kind": "problem", "problem": {"code": "shell_daemon_response_invalid"}}),
        ),
        (
            r#"{"code":"provider_model_list_too_large","message":"Missing limit"}"#,
            json!({"kind": "problem", "problem": {"code": "shell_daemon_response_invalid"}}),
        ),
        (
            r#"{"code":"future_daemon_failure","message":"Invalid parameters","params":[]}"#,
            json!({"kind": "problem", "problem": {"code": "shell_daemon_response_invalid"}}),
        ),
        (
            r#"["future_daemon_failure","Invalid body"]"#,
            json!({"kind": "problem", "problem": {"code": "shell_daemon_response_invalid"}}),
        ),
    ] {
        let server = fixture.reply("GET /bots HTTP/1.1", "409 Conflict", body);
        let response = json_request(
            &window,
            &fixture.origin,
            json!({"method": "GET", "path": "/bots"}),
        )
        .expect("structured HTTP outcome");
        server.join().expect("daemon served the request");
        assert_eq!(response["status"], 409);
        assert_eq!(response["outcome"]["kind"], expected["kind"]);
        if expected["kind"] == "problem" {
            assert_eq!(
                response["outcome"]["problem"]["code"],
                expected["problem"]["code"]
            );
        } else {
            assert_eq!(response["outcome"], expected);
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
        assert_peer_closed(wire);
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
    let (_app, window) = mock_window(
        "main",
        Proxy::new(None, ConnectionGeneration::INITIAL),
        None,
    );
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
        assert_eq!(request.headers["x-metheus-catch-up"], "1");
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

fn watch_screen(
    window: &WebviewWindow<MockRuntime>,
    origin: &str,
    grant: Option<Value>,
) -> (Value, thread::JoinHandle<Result<Value, Value>>) {
    let handle = json!({"expectedOrigin":origin, "connectionGeneration":"0", "cancellationId":uuid::Uuid::new_v4()});
    invoke_window(window, "register_daemon_request", json!({"handle":handle})).unwrap();
    let args = json!({"handle":handle, "bot":uuid::Uuid::from_u128(1), "grant":grant, "frames":"__CHANNEL__:42"});
    let target = window.clone();
    let stream = thread::spawn(move || invoke_window(&target, "watch_bot_screen", args));
    (handle, stream)
}

#[test]
fn live_view_rejects_a_jpeg_only_daemon_before_sending_credentials() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let (_, stream) = watch_screen(&window, &fixture.origin, None);
    let mut health = accept_request(&fixture.listener);
    assert_eq!(health.request, "GET /health HTTP/1.1");
    assert!(!health.headers.contains_key("authorization"));
    let body = json!({"service": SERVICE, "instanceId": fixture.id, "protocolVersion":12});
    write_response(&mut health.wire, "200 OK", &body.to_string());
    assert_eq!(
        stream.join().unwrap().unwrap_err()["code"],
        "protocol_version_mismatch"
    );
    fixture.listener.set_nonblocking(true).unwrap();
    assert!(
        matches!(fixture.listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn live_view_uses_bounded_binary_delivery_and_cancels_idle_or_blocked_reads() {
    for idle in [false, true] {
        let fixture = LocalFixture::new();
        let (tx, frames) = mpsc::channel();
        let builder = mock_builder().channel_interceptor(move |_, _, _, body| {
            let tauri::ipc::InvokeResponseBody::Raw(bytes) = body else {
                panic!("expected binary IPC")
            };
            tx.send(bytes.clone()).unwrap();
            true
        });
        let (_app, window) = fixture.app_with(builder);
        let (sent, ready) = mpsc::channel();
        let expected = if idle {
            "GET /bots/00000000-0000-0000-0000-000000000001/computer/watch?connection=00000000-0000-0000-0000-000000000002&revision=00000000-0000-0000-0000-000000000003 HTTP/1.1"
        } else {
            "GET /bots/00000000-0000-0000-0000-000000000001/computer/watch HTTP/1.1"
        };
        let server = fixture.serve_request(expected, move |request| {
            assert_eq!(request.headers["upgrade"], "rfb");
            assert!(request.headers["connection"].eq_ignore_ascii_case("upgrade"));
            write!(request.wire, "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: rfb\r\n\r\nRFB 003.008\n").unwrap();
            let mut version = [0; 12];
            request.wire.read_exact(&mut version).unwrap();
            assert_eq!(&version, b"RFB 003.008\n");
            if !idle { request.wire.write_all(&[255, 0, 128]).unwrap(); }
            sent.send(()).unwrap();
            assert_peer_closed(&mut request.wire);
        });
        let grant = idle.then(
            || json!({"connection":uuid::Uuid::from_u128(2),"revision":uuid::Uuid::from_u128(3)}),
        );
        let (handle, stream) = watch_screen(&window, &fixture.origin, grant);
        let wait = Duration::from_secs(3);
        assert_eq!(frames.recv_timeout(wait).unwrap(), b"RFB 003.008\n");
        let oversized = invoke_window(
            &window,
            "write_bot_screen",
            json!({"handle":handle, "bytes":vec![0u8; 65537]}),
        )
        .unwrap_err();
        assert_eq!(oversized["code"], "shell_daemon_request_denied");
        invoke_window(
            &window,
            "write_bot_screen",
            json!({"handle":handle,"bytes":b"RFB 003.008\n"}),
        )
        .unwrap();
        ready.recv_timeout(wait).unwrap();
        if !idle {
            invoke_window(
                &window,
                "acknowledge_daemon_stream",
                json!({"handle":handle,"sequence":1}),
            )
            .unwrap();
            assert!(frames.recv_timeout(Duration::from_millis(100)).is_err());
        }
        invoke_window(
            &window,
            "acknowledge_daemon_stream",
            json!({"handle":handle,"sequence":0}),
        )
        .unwrap();
        if !idle {
            assert_eq!(frames.recv_timeout(wait).unwrap(), [255, 0, 128]);
        }
        invoke_window(&window, "cancel_daemon_request", json!({"handle":handle})).unwrap();
        assert_eq!(
            stream.join().unwrap().unwrap_err()["code"],
            "shell_daemon_request_cancelled"
        );
        assert!(invoke_window(
            &window,
            "write_bot_screen",
            json!({"handle":handle, "bytes":[1]})
        )
        .is_err());
        server.join().unwrap();
    }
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
        ("/bots/abc/computer/watch", None, "path"),
        ("/bots/abc/computer/control", Some("1"), "lastEventId"),
        ("/bots/abc/computer/control?input=1", None, "path"),
        ("/bots/abc/computer/watch?input=1", None, "path"),
        ("/bots/abc/computer/controller", None, "path"),
        ("/bots/abc/def/computer/watch", None, "path"),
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
            assert_eq!(request.headers[metheus_protocol::conversation::PREVIEWS_HEADER], "1");
            request.wire.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 1000\r\n\r\nevent: caught_up\ndata: null\n\n").expect("open SSE stream");
            assert_peer_closed(&mut request.wire);
        });
        let (handle, stream) = subscribe(&window, &fixture.origin, "/conversations/events", None);
        let frame = frames
            .recv_timeout(Duration::from_secs(2))
            .expect("receive connection frame");
        assert_eq!(frame["payload"]["kind"], "connected");
        let expected = if retire {
            window.state::<CurrentProxy>().get().retire();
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
            r#"{"code":"protocol_version_mismatch","protocolVersion":6}"#,
        ),
    ] {
        let fixture = LocalFixture::new();
        let (_app, window, _) = fixture.streaming_app();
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

        // A fresh pairing can dispatch before it receives any protocol conflict.
        let fixture = LocalFixture::new();
        let (_app, window, frames) = fixture.streaming_app();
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
        window.state::<CurrentProxy>().get().retire();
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
            Proxy::new(Some(connection), ConnectionGeneration::INITIAL),
            Some(daemon),
        )
    }

    fn reply(
        &self,
        expected_request: impl Into<String>,
        status: &'static str,
        body: &'static str,
    ) -> thread::JoinHandle<()> {
        self.serve(expected_request, move |wire| {
            write_response(wire, status, body)
        })
    }

    fn serve(
        &self,
        expected_request: impl Into<String>,
        respond: impl FnOnce(&mut TcpStream) + Send + 'static,
    ) -> thread::JoinHandle<()> {
        self.serve_request(expected_request, move |request| {
            assert_eq!(request.headers["accept"], "application/json");
            respond(&mut request.wire);
        })
    }

    fn serve_request(
        &self,
        expected_request: impl Into<String>,
        respond: impl FnOnce(&mut WireRequest) + Send + 'static,
    ) -> thread::JoinHandle<()> {
        self.serve_request_with_token(expected_request, "fixture", respond)
    }

    fn serve_request_with_token(
        &self,
        expected_request: impl Into<String>,
        token: &'static str,
        respond: impl FnOnce(&mut WireRequest) + Send + 'static,
    ) -> thread::JoinHandle<()> {
        let expected_request = expected_request.into();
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
                Some(format!("Bearer {token}").as_str())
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
    buffered: Vec<u8>,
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
        buffered: reader.buffer().to_vec(),
        wire: reader.into_inner(),
    }
}

#[track_caller]
fn assert_peer_closed(wire: &mut TcpStream) {
    // Closing with unread response bytes can send a TCP reset instead of a FIN.
    match wire.read(&mut [0]) {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        result => panic!("expected the client to close the connection, got {result:?}"),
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
    let builder =
        builder
            .manage(CurrentProxy::new(proxy))
            .invoke_handler(tauri::generate_handler![
                crate::diagnostics::desktop_diagnostics,
                daemon_json_request,
                attachments::preview_daemon_attachment,
                attachments::open_daemon_attachment,
                attachments::cancel_daemon_upload,
                attachments::upload::upload_daemon_attachment,
                attachments::upload::write_daemon_upload_chunk,
                attachments::download_daemon_attachment,
                sse::stream_daemon_events,
                screen::watch_bot_screen,
                screen::write_bot_screen,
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
    app.manage(metheus_logging::Diagnostics::default());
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
