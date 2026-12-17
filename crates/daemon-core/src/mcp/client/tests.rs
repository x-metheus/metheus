use std::convert::Infallible;
use std::io;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header::{ACCEPT, CONTENT_TYPE, LOCATION};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use futures::{StreamExt, stream};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::http::{BODY_LIMIT, PROTOCOL_VERSION, SESSION_ID};
use super::*;

const PATH: &str = "/custom/connector/mcp?workspace=fixture%20team";
const DEADLINE: Duration = Duration::from_secs(2);

pub(in crate::mcp) struct Fixture {
    pub(in crate::mcp) endpoint: String,
    pub(in crate::mcp) requests: mpsc::Receiver<Request>,
    server: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub(in crate::mcp) struct Request {
    uri: String,
    method: Method,
    headers: HeaderMap,
    pub(in crate::mcp) body: Value,
    reply: oneshot::Sender<Response>,
}

async fn receive(
    State(requests): State<mpsc::Sender<Request>>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = if method == Method::GET {
        assert!(body.is_empty());
        Value::Null
    } else {
        assert_eq!(method, Method::POST);
        serde_json::from_slice(&body).unwrap()
    };
    let (reply, response) = oneshot::channel();
    requests
        .send(Request {
            uri: uri.to_string(),
            method,
            headers,
            body,
            reply,
        })
        .await
        .unwrap();
    response.await.unwrap()
}

impl Request {
    pub(in crate::mcp) fn reply(self, response: impl IntoResponse) {
        self.reply.send(response.into_response()).unwrap();
    }

    pub(in crate::mcp) fn result(self, result: Value) {
        let id = self.body["id"].clone();
        self.reply(Json(json!({"jsonrpc": "2.0", "id": id, "result": result})));
    }

    fn session_headers(&self, token: Option<&str>, version: Option<&str>, session: Option<&str>) {
        for (header, expected) in [
            ("authorization", token),
            (PROTOCOL_VERSION, version),
            (SESSION_ID, session),
        ] {
            assert_eq!(
                self.headers
                    .get(header)
                    .map(|value| value.to_str().unwrap()),
                expected,
                "{header}"
            );
        }
    }
}

impl Fixture {
    pub(in crate::mcp) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}{PATH}", listener.local_addr().unwrap());
        let (send, requests) = mpsc::channel(8);
        let router = Router::new().fallback(receive).with_state(send);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            endpoint,
            requests,
            server,
        }
    }

    async fn request(&mut self) -> Request {
        let request = timeout(DEADLINE, self.requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request.uri, PATH);
        request
    }

    pub(in crate::mcp) async fn next(&mut self, method: &str) -> Request {
        let request = self.request().await;
        assert_eq!(request.method, Method::POST);
        assert_eq!(request.body["jsonrpc"], "2.0");
        assert_eq!(request.body["method"], method);
        assert_eq!(
            request.headers[ACCEPT],
            "application/json, text/event-stream"
        );
        assert_eq!(request.headers[CONTENT_TYPE], "application/json");
        request
    }

    pub(in crate::mcp) async fn handshake(
        &mut self,
        token: Option<&str>,
        version: &str,
        session_id: Option<&str>,
    ) {
        let probe = self.next("server/discover").await;
        probe.session_headers(token, Some("2026-07-28"), None);
        probe.reply(StatusCode::BAD_REQUEST);
        let init = self.next("initialize").await;
        init.session_headers(token, None, None);
        assert_eq!(init.body["params"]["protocolVersion"], "2025-11-25");
        assert_eq!(init.body["params"]["capabilities"], json!({}));
        assert_eq!(init.body["params"]["clientInfo"]["name"], "Metheus");
        let response = Json(json!({
            "jsonrpc": "2.0", "id": init.body["id"], "result": {
                "protocolVersion": version,
                "capabilities": {"tools": {}}
            }
        }));
        match session_id {
            Some(session_id) => init.reply(([(SESSION_ID, session_id)], response)),
            None => init.reply(response),
        }
        let initialized = self.next("notifications/initialized").await;
        initialized.session_headers(token, Some(version), session_id);
        assert!(initialized.body.get("id").is_none());
        initialized.reply(StatusCode::ACCEPTED);
    }

    async fn open(
        &mut self,
        sessions: &Sessions,
        id: Uuid,
        revision: i64,
        session_id: Option<&str>,
    ) -> Arc<Session> {
        let endpoint = self.endpoint.clone();
        let (session, ()) = tokio::join!(
            sessions.session(id, revision, &endpoint, None),
            self.handshake(None, "2025-11-25", session_id),
        );
        session.unwrap()
    }
}

async fn invoke_write(session: &Session) -> Result<Value, Error> {
    session.call("write", Map::new()).await
}

#[tokio::test]
async fn negotiates_version_and_session_and_reads_paginated_json_and_sse() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let endpoint = fixture.endpoint.clone();
    let token = Some("Bearer fixture-credential");
    let version = "2025-06-18";
    let session_id = Some("fixture-session");
    let (session, ()) = tokio::join!(
        sessions.session(Uuid::new_v4(), 1, &endpoint, Some("fixture-credential")),
        fixture.handshake(token, version, session_id),
    );
    let session = session.unwrap();
    let (tools, ()) = tokio::join!(session.tools(), async {
        let first = fixture.next("tools/list").await;
        first.session_headers(token, Some(version), session_id);
        assert_eq!(first.body["params"], json!({}));
        let first_id = first.body["id"].clone();
        first.result(json!({"tools": [{
            "name": "lookup", "description": "Look up an item", "inputSchema": {"type": "object"},
            "annotations": {"readOnlyHint": "nonstandard optional field"}
        }], "nextCursor": "opaque /=="}));
        let second = fixture.next("tools/list").await;
        second.session_headers(token, Some(version), session_id);
        assert_eq!(second.body["params"]["cursor"], "opaque /==");
        assert_ne!(second.body["id"], first_id);
        let id = &second.body["id"];
        let result = json!({"tools": [{"name": "edit", "inputSchema": {"type": "object"}}]});
        let reply = format!(
            "data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\r\ndata: \"result\":{result}}}\r\n\r\ndata: invalid JSON\r\n\r\n"
        );
        let chunks = [
            Bytes::from_static(b": keepalive\r"),
            Bytes::from_static(b"\nid: primer\r\ndata:\t\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\r\n\r\n"),
            Bytes::from_static(b"event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{}}\r\n\r\n"),
            Bytes::from(reply),
        ];
        let body = Body::from_stream(
            stream::iter(chunks.map(Ok::<_, Infallible>)).chain(stream::pending()),
        );
        second.reply(([(CONTENT_TYPE, "text/event-stream; charset=utf-8")], body));
    });
    let tools = tools.unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["lookup", "edit"]
    );
    assert_eq!(tools[0].description.as_deref(), Some("Look up an item"));
    assert_eq!(
        serde_json::to_value(&tools[0]).unwrap(),
        json!({
            "name": "lookup", "description": "Look up an item", "inputSchema": {"type": "object"}
        })
    );

    let args = Map::from_iter([("target".into(), json!("fixture item"))]);
    let expected = json!({
        "content": [{"type": "text", "text": "done"}, {"type": "extension", "changed": 1}],
        "structuredContent": {"edited": true},
        "extensionField": true
    });
    let (result, ()) = tokio::join!(session.call("edit", args), async {
        let call = fixture.next("tools/call").await;
        call.session_headers(token, Some(version), session_id);
        assert_eq!(
            call.body["params"],
            json!({"name": "edit", "arguments": {"target": "fixture item"}})
        );
        call.result(expected.clone());
    });
    assert_eq!(result.unwrap(), expected);
}

#[tokio::test]
async fn refused_sse_discovery_uses_only_the_matching_json_rpc_error() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let version = "2026-07-28";
    let endpoint = fixture.endpoint.clone();
    let (session, ()) = tokio::join!(
        sessions.session(Uuid::new_v4(), 1, &endpoint, None),
        async {
            let probe = fixture.next("server/discover").await;
            let id = &probe.body["id"];
            let unrelated = json!({"jsonrpc": "2.0", "id": "unrelated", "error": {
                "code": -32601, "message": "Method not found"
            }});
            let matching = json!({"jsonrpc": "2.0", "id": id, "error": {
                "code": -32022, "message": "Unsupported version", "data": {"supported": [version]}
            }});
            let body = format!("data: {unrelated}\n\ndata: {matching}\n\n");
            probe.reply((
                StatusCode::BAD_REQUEST,
                [(CONTENT_TYPE, "text/event-stream")],
                body,
            ));
            let retry = fixture.next("server/discover").await;
            retry.result(json!({
                "resultType": "complete", "supportedVersions": [version],
                "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private"
            }));
        },
    );
    assert!(session.is_ok());
}

#[tokio::test]
async fn uses_discovery_and_per_request_metadata_for_current_protocol() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let endpoint = fixture.endpoint.clone();
    let version = "2026-07-28";
    let (session, ()) = tokio::join!(
        sessions.session(Uuid::new_v4(), 1, &endpoint, None),
        async {
            let probe = fixture.next("server/discover").await;
            probe.session_headers(None, Some(version), None);
            assert_eq!(probe.headers["mcp-method"], "server/discover");
            probe.result(json!({
                "resultType": "complete", "supportedVersions": [version],
                "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private"
            }));
        },
    );
    let session = session.unwrap();
    let (tools, ()) = tokio::join!(session.tools(), async {
        let list = fixture.next("tools/list").await;
        list.session_headers(None, Some(version), None);
        assert_eq!(list.headers["mcp-method"], "tools/list");
        assert_eq!(
            list.body["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["name"], "Metheus",
            "{}",
            list.body
        );
        assert_eq!(
            list.body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
            version
        );
        list.result(json!({
            "resultType": "complete", "ttlMs": 0, "cacheScope": "private",
            "tools": [{"name": "write", "inputSchema": {"type": "object"}}]
        }));
    });
    assert_eq!(tools.unwrap()[0].name, "write");
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        let call = fixture.next("tools/call").await;
        call.session_headers(None, Some(version), None);
        assert_eq!(call.headers["mcp-method"], "tools/call");
        assert_eq!(call.headers["mcp-name"], "write");
        call.result(json!({"resultType": "complete", "content": []}));
    });
    assert_eq!(
        result.unwrap(),
        json!({"resultType": "complete", "content": []})
    );
}

#[tokio::test]
async fn idle_timeout_keeps_in_flight_work_and_releases_the_session_afterward() {
    let mut fixture = Fixture::start().await;
    let idle_timeout = Duration::from_millis(25);
    let sessions = Sessions {
        idle_timeout,
        ..Sessions::default()
    };
    let id = Uuid::new_v4();
    let session = fixture.open(&sessions, id, 1, Some("first")).await;
    let weak = Arc::downgrade(&session);
    let lease = Arc::clone(&session);
    let work = tokio::spawn(async move { invoke_write(&lease).await });
    let pending = fixture.next("tools/call").await;
    sleep(idle_timeout * 3).await;
    let reused = timeout(DEADLINE, sessions.session(id, 1, &fixture.endpoint, None))
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&session, &reused));
    pending.result(json!({"content": []}));
    work.await.unwrap().unwrap();
    drop(session);
    drop(reused);

    timeout(DEADLINE, async {
        while weak.strong_count() != 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let refreshed = fixture.open(&sessions, id, 1, Some("second")).await;
    let (result, ()) = tokio::join!(invoke_write(&refreshed), async {
        let call = fixture.next("tools/call").await;
        call.session_headers(None, Some("2025-11-25"), Some("second"));
        call.result(json!({"content": []}));
    });
    result.unwrap();
}

#[tokio::test]
async fn discard_removes_only_the_chosen_revision_and_preserves_existing_leases() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let id = Uuid::new_v4();
    let old = fixture.open(&sessions, id, 1, Some("old")).await;
    let other_revision = fixture.open(&sessions, id, 2, Some("other")).await;
    sessions.discard(Binding {
        connection: id,
        connection_revision: 1,
    });
    let cached = timeout(DEADLINE, sessions.session(id, 2, &fixture.endpoint, None))
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&other_revision, &cached));
    let fresh = fixture.open(&sessions, id, 1, Some("fresh")).await;
    assert!(!Arc::ptr_eq(&old, &fresh));
    let (result, ()) = tokio::join!(invoke_write(&old), async {
        let call = fixture.next("tools/call").await;
        call.session_headers(None, Some("2025-11-25"), Some("old"));
        call.result(json!({"content": []}));
    });
    result.unwrap();
}

#[tokio::test]
async fn discarding_a_failed_session_preserves_rotated_authorization_at_the_same_revision() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let binding = Binding {
        connection: Uuid::new_v4(),
        connection_revision: 1,
    };
    let old = fixture
        .open(&sessions, binding.connection, 1, Some("old"))
        .await;
    let key = SessionKey {
        binding,
        authorization: Uuid::new_v4(),
    };
    let endpoint = fixture.endpoint.clone();
    let (current, ()) = tokio::join!(
        sessions.authorized(key, None, &endpoint, None),
        fixture.handshake(None, "2025-11-25", Some("current")),
    );
    let current = current.unwrap();
    assert_eq!(sessions.discard_current(binding, &old), Some(Uuid::nil()));
    assert_eq!(sessions.discard_current(binding, &old), None);
    let cached = timeout(DEADLINE, sessions.authorized(key, None, &endpoint, None))
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&current, &cached));
    assert_eq!(
        sessions.discard_current(binding, &current),
        Some(key.authorization)
    );
}

#[tokio::test]
async fn expired_session_reconnects_on_demand_without_replaying_the_call() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let id = Uuid::new_v4();
    let session = fixture.open(&sessions, id, 1, Some("expired")).await;
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        fixture
            .next("tools/call")
            .await
            .reply(StatusCode::NOT_FOUND);
    });
    assert_eq!(result, Err(Error::Unavailable));
    assert_eq!(invoke_write(&session).await, Err(Error::Unavailable));
    let fresh = fixture.open(&sessions, id, 1, Some("fresh")).await;
    assert!(!Arc::ptr_eq(&session, &fresh));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn authorization_and_redirect_failures_do_not_forward_bearer_credentials() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions {
        request_timeout: DEADLINE,
        ..Sessions::default()
    };
    let id = Uuid::new_v4();
    let endpoint = fixture.endpoint.clone();
    for (status, expected) in [
        (StatusCode::UNAUTHORIZED, Error::TokenRejected),
        (StatusCode::FORBIDDEN, Error::ScopeDenied),
        (StatusCode::TEMPORARY_REDIRECT, Error::Unavailable),
    ] {
        let (result, ()) = tokio::join!(
            sessions.session(id, 1, &endpoint, Some("private-test-token")),
            async {
                let probe = fixture.next("server/discover").await;
                probe.session_headers(Some("Bearer private-test-token"), Some("2026-07-28"), None);
                probe.reply((status, [(LOCATION, "/elsewhere")], "remote private error"));
            }
        );
        assert_eq!(result.err(), Some(expected));
        assert!(fixture.requests.try_recv().is_err());
    }
}

#[tokio::test]
async fn dropped_invalid_and_oversize_call_responses_leave_the_outcome_unknown() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1, None).await;
    let oversized_args = Map::from_iter([("text".into(), json!("x".repeat(BODY_LIMIT)))]);
    assert_eq!(
        session.call("write", oversized_args).await,
        Err(Error::Unavailable)
    );
    assert!(fixture.requests.try_recv().is_err());

    let dropped = Body::from_stream(stream::iter([
        Ok(Bytes::from_static(b"{")),
        Err(io::Error::other(
            "fixture closed the response after accepting the call",
        )),
    ]));
    let oversized = Body::from_stream(stream::iter([Ok::<_, Infallible>(Bytes::from(vec![
        b' ';
        BODY_LIMIT + 1
    ]))]));
    let wrong_id = Body::from("{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"content\":[]}}");
    for body in [dropped, wrong_id, oversized] {
        let (result, ()) = tokio::join!(invoke_write(&session), async {
            fixture
                .next("tools/call")
                .await
                .reply(([(CONTENT_TYPE, "application/json")], body));
        });
        assert_eq!(result, Err(Error::ResponseLost));
        assert!(fixture.requests.try_recv().is_err());
    }
}

#[tokio::test]
async fn sse_tool_replies_replace_invalid_utf8_and_reject_invalid_json() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1, None).await;
    for (fields, expected) in [
        (
            b"\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"a\xffb\"}]}}".as_slice(),
            Ok(json!({"content": [{"type": "text", "text": "a\u{fffd}b"}]})),
        ),
        (
            b"\xff\"result\":{\"content\":[]}}".as_slice(),
            Err(Error::ResponseLost),
        ),
    ] {
        let (result, ()) = tokio::join!(invoke_write(&session), async {
            let call = fixture.next("tools/call").await;
            let id = &call.body["id"];
            // The BOM precedes the reply's own field, so the reply depends on it being stripped.
            let mut data = b"\xef\xbb\xbf".to_vec();
            data.extend_from_slice(format!("data: {{\"jsonrpc\":\"2.0\",\"id\":{id},").as_bytes());
            data.extend_from_slice(fields);
            data.extend_from_slice(b"\n\n");
            call.reply(([(CONTENT_TYPE, "text/event-stream")], data));
        });
        assert_eq!(result, expected);
        assert!(fixture.requests.try_recv().is_err());
    }
}

#[tokio::test]
async fn sse_tool_replies_count_ignored_events_toward_the_body_limit() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1, None).await;
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        let call = fixture.next("tools/call").await;
        let id = &call.body["id"];
        let keepalive = ": ignored event\n\n";
        let keepalives = Bytes::from(keepalive.repeat(BODY_LIMIT / (2 * keepalive.len()) + 1));
        let reply = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"content":[]}}}}"#);
        let chunks = [
            keepalives.clone(),
            keepalives,
            Bytes::from(format!("data: {reply}\n\n")),
        ];
        let body = Body::from_stream(stream::iter(chunks.map(Ok::<_, Infallible>)));
        call.reply(([(CONTENT_TYPE, "text/event-stream")], body));
    });
    assert_eq!(result, Err(Error::ResponseLost));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn sse_tool_replies_bound_decoded_events_and_inherited_ids() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1, None).await;
    let long_id = format!("id: {}\n\n", "x".repeat(BODY_LIMIT / 2 + 1)).into_bytes();
    // Lossy UTF-8 decoding turns each invalid byte into a three-byte replacement.
    let mut long_comment = vec![b':'];
    long_comment.extend(std::iter::repeat_n(0xff, BODY_LIMIT / 3 + 1));
    long_comment.extend_from_slice(b"\n\n");
    for mut body in [long_id, long_comment] {
        let (result, ()) = tokio::join!(invoke_write(&session), async {
            let call = fixture.next("tools/call").await;
            let reply = json!({"jsonrpc": "2.0", "id": call.body["id"], "result": {"content": []}});
            body.extend_from_slice(format!("data: {reply}\n\n").as_bytes());
            assert!(body.len() < BODY_LIMIT);
            call.reply(([(CONTENT_TYPE, "text/event-stream")], body));
        });
        assert_eq!(result, Err(Error::ResponseLost));
        assert!(fixture.requests.try_recv().is_err());
    }
}

#[tokio::test]
async fn an_unfinished_sse_body_is_lost_and_not_replayed() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions {
        request_timeout: Duration::from_millis(250),
        ..Sessions::default()
    };
    let session = fixture.open(&sessions, Uuid::new_v4(), 1, None).await;
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        let body = Body::from_stream(stream::pending::<Result<Bytes, Infallible>>());
        fixture
            .next("tools/call")
            .await
            .reply(([(CONTENT_TYPE, "text/event-stream")], body));
    });
    assert!(result.is_err_and(|error| error.transient() && error.outcome_unknown()));
    assert!(fixture.requests.try_recv().is_err());

    // The matching reply ends at EOF before the blank line that would dispatch it.
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        let call = fixture.next("tools/call").await;
        let id = &call.body["id"];
        let body =
            format!("data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[]}}}}\n");
        call.reply(([(CONTENT_TYPE, "text/event-stream")], body));
    });
    assert_eq!(result, Err(Error::ResponseLost));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn matching_remote_errors_report_definite_failure_without_remote_text() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1, None).await;
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        let call = fixture.next("tools/call").await;
        let response = Json(json!({"jsonrpc": "2.0", "id": call.body["id"], "error": {
            "code": -32602, "message": "private fixture error text", "data": "private fixture data"
        }}));
        call.reply(response);
    });
    assert_eq!(result, Err(Error::RemoteCallFailed));
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        let call = fixture.next("tools/call").await;
        call.result(json!({"content": [{"type": "text", "text": "private fixture error text"}], "isError": true}));
    });
    assert_eq!(result, Err(Error::RemoteCallFailed));
}

#[tokio::test]
async fn repeated_pagination_cursors_fail_discovery() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1, None).await;
    let (tools, ()) = tokio::join!(session.tools(), async {
        fixture
            .next("tools/list")
            .await
            .result(json!({"tools": [], "nextCursor": "same"}));
        let second = fixture.next("tools/list").await;
        assert_eq!(second.body["params"]["cursor"], "same");
        second.result(json!({"tools": [], "nextCursor": "same"}));
    });
    assert_eq!(tools, Err(Error::Unavailable));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn modern_resource_subscription_uses_acknowledged_sse_and_cancels() {
    let mut fixture = Fixture::start().await;
    let endpoint = fixture.endpoint.clone();
    let uri = "release://project/version";
    let version = "2026-07-28";
    let token = Some("Bearer fixture-credential");
    let (session, ()) = tokio::join!(
        ResourceSession::connect(&endpoint, Some("fixture-credential")),
        async {
            let probe = fixture.next("server/discover").await;
            probe.session_headers(token, Some(version), None);
            probe.result(json!({
            "resultType": "complete", "supportedVersions": [version],
            "capabilities": {"resources": {}, "events": {"subscribe": true}}, "ttlMs": 0, "cacheScope": "private"
        }));
        }
    );
    let mut session = session.unwrap();
    let (resources, ()) = tokio::join!(session.list(), async {
        let list = fixture.next("resources/list").await;
        list.session_headers(token, Some(version), None);
        list.result(json!({"resources": [{"uri": uri, "name": "Version"}]}));
    });
    assert_eq!(resources.unwrap()[0].uri, uri);
    let (stream_open, stream_closed) = oneshot::channel::<()>();
    let (subscription, ()) = tokio::join!(session.subscribe(uri), async {
        let listen = fixture.request().await;
        listen.session_headers(token, Some(version), None);
        assert_eq!(listen.body["method"], "subscriptions/listen");
        let id = listen.body["id"].clone();
        let filter = json!({"resourceSubscriptions": [uri]});
        assert_eq!(listen.body["params"]["notifications"], filter);
        let metadata = json!({"io.modelcontextprotocol/subscriptionId": id});
        let ack = json!({"jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged", "params": {
            "_meta": metadata, "notifications": filter
        }});
        let update = json!({"jsonrpc": "2.0", "method": "notifications/resources/updated", "params": {
            "_meta": metadata, "uri": uri
        }});
        let bytes = Bytes::from(format!("data: {ack}\n\ndata: {update}\n\n"));
        let open = stream::pending().map(move |item| {
            let _keep_open = &stream_open;
            item
        });
        let body = Body::from_stream(stream::iter([Ok::<_, Infallible>(bytes)]).chain(open));
        listen.reply(([(CONTENT_TYPE, "text/event-stream")], body));
    });
    let mut subscription = subscription.unwrap();
    assert_eq!(
        timeout(DEADLINE, session.next_update(&mut subscription))
            .await
            .unwrap()
            .unwrap()
            .as_deref(),
        Some(uri)
    );
    session.unsubscribe(subscription).await;
    assert!(timeout(DEADLINE, stream_closed).await.unwrap().is_err());
}

#[tokio::test]
async fn legacy_resource_subscription_uses_the_authorized_session_stream() {
    let mut fixture = Fixture::start().await;
    let endpoint = fixture.endpoint.clone();
    let uri = "release://project/version";
    let version = Some("2025-11-25");
    let token = Some("Bearer fixture-credential");
    let session_id = Some("legacy-resource-session");
    let (session, mut fixture) = tokio::join!(
        ResourceSession::connect(&endpoint, Some("fixture-credential")),
        async move {
            fixture
                .next("server/discover")
                .await
                .reply(StatusCode::BAD_REQUEST);
            let init = fixture.next("initialize").await;
            let response = Json(json!({"jsonrpc": "2.0", "id": init.body["id"], "result": {
                "protocolVersion": version, "capabilities": {"resources": {"subscribe": true}}
            }}));
            init.reply(([(SESSION_ID, "legacy-resource-session")], response));
            let initialized = fixture.next("notifications/initialized").await;
            initialized.session_headers(token, version, session_id);
            initialized.reply(StatusCode::ACCEPTED);
            fixture
        }
    );
    let mut session = session.unwrap();
    let (send, updates) = mpsc::channel::<Result<Bytes, Infallible>>(1);
    let update = json!({"jsonrpc": "2.0", "method": "notifications/resources/updated", "params": {"uri": uri}});
    let frame = Bytes::from(format!("data: {update}\n\n"));
    let (subscription, ()) = tokio::join!(session.subscribe(uri), async {
        let stream_request = fixture.request().await;
        assert_eq!(stream_request.method, Method::GET);
        stream_request.session_headers(token, version, session_id);
        stream_request.reply((
            [(CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(updates)),
        ));
        let subscribe = fixture.next("resources/subscribe").await;
        subscribe.session_headers(token, version, session_id);
        assert_eq!(subscribe.body["params"], json!({"uri": uri}));
        // The server accepts the subscription and emits the first update on
        // the GET stream before the POST response reaches the client.
        send.send(Ok(frame.clone())).await.unwrap();
        drop(send.reserve().await.unwrap());
        subscribe.result(json!({}));
    });
    let mut subscription = subscription.unwrap();
    assert_eq!(
        timeout(DEADLINE, session.next_update(&mut subscription))
            .await
            .unwrap()
            .unwrap()
            .as_deref(),
        Some(uri)
    );
    send.send(Ok(frame)).await.unwrap();
    assert_eq!(
        timeout(DEADLINE, session.next_update(&mut subscription))
            .await
            .unwrap()
            .unwrap()
            .as_deref(),
        Some(uri)
    );
    tokio::join!(session.unsubscribe(subscription), async {
        let unsubscribe = fixture.next("resources/unsubscribe").await;
        unsubscribe.session_headers(token, version, session_id);
        assert_eq!(unsubscribe.body["params"], json!({"uri": uri}));
        unsubscribe.result(json!({}));
    });
}
