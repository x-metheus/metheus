use super::*;

const BOT: &str = "ab193370-7814-45b9-9f33-6af3cf97818b";
const KEY: &str = "bfe44e1e-7e0a-4347-a967-78b29b584360";
const ASSET: &str = "e30e61e5-aaea-4840-a622-ebe5167d4df5";
const CHAT: &str = "POST /bots/ab193370-7814-45b9-9f33-6af3cf97818b/uploads?target=chat HTTP/1.1";
const LIBRARY: &str =
    "POST /bots/ab193370-7814-45b9-9f33-6af3cf97818b/uploads?target=library HTTP/1.1";

fn upload_args(
    window: &WebviewWindow<MockRuntime>,
    origin: &str,
    target: &str,
    size: u32,
) -> Value {
    let handle = json!({"expectedOrigin": origin, "connectionGeneration": "0", "cancellationId": uuid::Uuid::new_v4()});
    invoke_window(window, "register_daemon_request", json!({"handle":handle})).unwrap();
    json!({"handle": handle, "request": {"botId": BOT, "target": target, "idempotencyKey": KEY, "filename":"报告.pdf", "byteSize": size}, "chunks":"__CHANNEL__:42"})
}

#[test]
fn upload_rejects_oversized_files_before_requesting_bytes_or_contacting_the_daemon() {
    let fixture = LocalFixture::new();
    let (_app, window, chunks) = fixture.streaming_app();
    for (name, limit) in [("report.pdf", 25600), ("Photo.JpEg", 10240)] {
        let mut args = upload_args(&window, &fixture.origin, "library", limit * 1024 + 1);
        args["request"]["filename"] = json!(name);
        let error = invoke_window(&window, "upload_daemon_attachment", args).unwrap_err();
        assert_eq!(error["code"], "shell_attachment_too_large");
        assert_eq!(error["params"]["max_kib"], limit);
    }
    assert!(chunks.try_recv().is_err());
    fixture.listener.set_nonblocking(true).unwrap();
    assert_eq!(
        fixture.listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn cancellation_and_retirement_drop_pending_uploads_and_reject_late_chunks() {
    for (retire, expected) in [
        (false, "shell_daemon_request_cancelled"),
        (true, "shell_connection_changed"),
    ] {
        let fixture = LocalFixture::new();
        let (_app, window, chunks) = fixture.streaming_app();
        let args = upload_args(&window, &fixture.origin, "chat", 65537);
        let handle = args["handle"].clone();
        let (sent, received) = mpsc::channel();
        let server = fixture.serve_request(CHAT, move |request| {
            let mut bytes = Vec::new();
            request
                .buffered
                .as_slice()
                .chain(&mut request.wire)
                .take(65536)
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(bytes.len(), 65536);
            sent.send(()).unwrap();
            assert_peer_closed(&mut request.wire);
        });
        let running = window.clone();
        let upload =
            thread::spawn(move || invoke_window(&running, "upload_daemon_attachment", args));
        chunks.recv_timeout(Duration::from_secs(5)).unwrap();
        invoke_window(
            &window,
            "write_daemon_upload_chunk",
            json!({"handle":handle, "offset":0, "bytes":vec![0u8;65536]}),
        )
        .unwrap();
        assert_eq!(
            chunks.recv_timeout(Duration::from_secs(5)).unwrap()["offset"],
            65536
        );
        received.recv_timeout(Duration::from_secs(5)).unwrap();
        if retire {
            window.state::<CurrentProxy>().get().retire();
        } else {
            invoke_window(&window, "cancel_daemon_request", json!({"handle":handle})).unwrap();
        }
        assert_eq!(upload.join().unwrap().unwrap_err()["code"], expected);
        assert_eq!(
            invoke_window(
                &window,
                "write_daemon_upload_chunk",
                json!({"handle":handle, "offset":65536, "bytes":[42]})
            )
            .unwrap_err()["code"],
            expected
        );
        server.join().unwrap();
    }
}

#[test]
fn binary_upload_requires_v19_and_preserves_daemon_problem_codes() {
    let fixture = LocalFixture::new();
    let (_app, window, _) = fixture.streaming_app();
    let server = fixture.serve_request(CHAT, |request| {
        write_response(
            &mut request.wire,
            "404 Not Found",
            r#"{"code":"bot_not_found","message":"Missing Bot"}"#,
        );
    });
    let response = invoke_window(
        &window,
        "upload_daemon_attachment",
        upload_args(&window, &fixture.origin, "chat", 0),
    )
    .unwrap();
    server.join().unwrap();
    assert_eq!(response["outcome"]["problem"]["code"], "bot_not_found");

    let listener = fixture.listener.try_clone().unwrap();
    let id = fixture.id;
    let server = thread::spawn(move || {
        let mut health = accept_request(&listener);
        assert_eq!(health.request, "GET /health HTTP/1.1");
        write_response(
            &mut health.wire,
            "200 OK",
            &json!({"service": SERVICE,"instanceId":id,"protocolVersion":18}).to_string(),
        );
    });
    let error = invoke_window(
        &window,
        "upload_daemon_attachment",
        upload_args(&window, &fixture.origin, "library", 20),
    )
    .unwrap_err();
    assert_eq!(error["code"], "protocol_version_mismatch");
    server.join().unwrap();
}

#[test]
fn cancel_staged_upload_uses_the_paired_asset_id() {
    let fixture = LocalFixture::new();
    let (_app, window) = fixture.app();
    let server = fixture.serve_request("DELETE /bots/ab193370-7814-45b9-9f33-6af3cf97818b/uploads/e30e61e5-aaea-4840-a622-ebe5167d4df5 HTTP/1.1", |request| {
        write_response(&mut request.wire, "204 No Content", "");
    });
    let result = invoke_window(&window, "cancel_daemon_upload", json!({"scope":{"expectedOrigin":fixture.origin, "connectionGeneration":"0"}, "botId": BOT, "assetId": ASSET})).unwrap();
    assert_eq!(
        result,
        json!({"connectionGeneration":"0", "status":204, "outcome":{"kind":"success", "value":null}})
    );
    server.join().unwrap();
}

#[test]
fn a_library_upload_cannot_publish_a_staged_chat_receipt() {
    let fixture = LocalFixture::new();
    let (_app, window, chunks) = fixture.streaming_app();
    let server = fixture.serve_request(LIBRARY, |request| {
        let mut bytes = [0; 1];
        request.buffered.as_slice().chain(&mut request.wire).read_exact(&mut bytes).unwrap();
        write_response(&mut request.wire, "200 OK", &json!({"asset_id":ASSET, "document_id":null, "filename":"报告.pdf", "media_type":"application/pdf", "byte_size":1}).to_string());
    });
    let args = upload_args(&window, &fixture.origin, "library", 1);
    let handle = args["handle"].clone();
    let running = window.clone();
    let upload = thread::spawn(move || invoke_window(&running, "upload_daemon_attachment", args));
    chunks.recv_timeout(Duration::from_secs(5)).unwrap();
    invoke_window(
        &window,
        "write_daemon_upload_chunk",
        json!({"handle":handle, "offset":0, "bytes":[1]}),
    )
    .unwrap();
    assert_eq!(
        upload.join().unwrap().unwrap_err()["code"],
        "shell_daemon_response_invalid"
    );
    server.join().unwrap();
}

#[test]
fn paired_upload_streams_raw_bytes_to_each_destination_and_returns_the_receipt() {
    for (target, route, document_id) in [
        ("chat", CHAT, None),
        (
            "library",
            LIBRARY,
            Some("d762600a-7dac-4081-be56-e6747e9506a2"),
        ),
    ] {
        let fixture = LocalFixture::new();
        let (_app, window, chunks) = fixture.streaming_app();
        let receipt = json!({"asset_id":ASSET, "document_id":document_id, "filename":"报告.pdf", "media_type":"application/pdf", "byte_size":65538});
        let reply = receipt.to_string();
        let server = fixture.serve_request(route, move |request| {
            assert_eq!(request.headers["content-type"], "application/octet-stream");
            assert_eq!(request.headers["idempotency-key"], KEY);
            assert_eq!(request.headers["x-metheus-filename"], "5oql5ZGKLnBkZg");
            assert_eq!(request.headers["content-length"], "65538");
            let mut body = vec![0; 65538];
            request
                .buffered
                .as_slice()
                .chain(&mut request.wire)
                .read_exact(&mut body)
                .unwrap();
            assert_eq!(&body[..65536], vec![0xff; 65536]);
            assert_eq!(&body[65536..], &[0, 1]);
            write_response(&mut request.wire, "200 OK", &reply);
        });
        let args = upload_args(&window, &fixture.origin, target, 65538);
        let handle = args["handle"].clone();
        let running = window.clone();
        let upload =
            thread::spawn(move || invoke_window(&running, "upload_daemon_attachment", args));
        for (offset, bytes) in [(0, vec![255u8; 65536]), (65536, vec![0, 1])] {
            let chunk = chunks
                .recv_timeout(Duration::from_secs(5))
                .expect("request the next chunk");
            assert_eq!(
                chunk,
                json!({"offset":offset, "length":bytes.len(), "connectionGeneration":"0"})
            );
            invoke_window(
                &window,
                "write_daemon_upload_chunk",
                json!({"handle":handle, "offset":offset, "bytes":bytes}),
            )
            .unwrap();
        }
        assert_eq!(
            upload.join().unwrap().unwrap(),
            json!({"connectionGeneration":"0", "status":200, "outcome":{"kind":"success", "value":receipt}})
        );
        server.join().unwrap();
    }
}
