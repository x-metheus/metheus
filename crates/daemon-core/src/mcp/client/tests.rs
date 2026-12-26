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

use super::http::BODY_LIMIT;
use super::*;

const VERSION: &str = "2026-07-28";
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
    assert_eq!(method, Method::POST);
    let body = serde_json::from_slice(&body).unwrap();
    let (reply, response) = oneshot::channel();
    requests
        .send(Request {
            uri: uri.to_string(),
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

    fn assert_token(&self, token: Option<&str>) {
        assert_eq!(
            self.headers
                .get("authorization")
                .map(|value| value.to_str().unwrap()),
            token
        );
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
        assert_eq!(request.headers["mcp-protocol-version"], VERSION);
        assert!(!request.headers.contains_key("mcp-session-id"));
        request
    }

    pub(in crate::mcp) async fn next(&mut self, method: &str) -> Request {
        let request = self.request().await;
        assert_eq!(request.headers["mcp-method"], method);
        assert_eq!(request.body["jsonrpc"], "2.0");
        assert_eq!(request.body["method"], method);
        assert_eq!(
            request.headers[ACCEPT],
            "application/json, text/event-stream"
        );
        assert_eq!(request.headers[CONTENT_TYPE], "application/json");
        request
    }

    pub(in crate::mcp) async fn discover(&mut self, token: Option<&str>) {
        let probe = self.next("server/discover").await;
        probe.assert_token(token);
        probe.result(json!({
            "resultType": "complete", "supportedVersions": [VERSION],
            "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private"
        }));
    }

    async fn open(&mut self, sessions: &Sessions, id: Uuid, revision: i64) -> Arc<Session> {
        let endpoint = self.endpoint.clone();
        let (session, ()) = tokio::join!(
            sessions.session(id, revision, &endpoint, None),
            self.discover(None),
        );
        session.unwrap()
    }
}

async fn invoke_write(session: &Session) -> Result<Value, Error> {
    session.call("write", Map::new()).await
}

#[tokio::test]
async fn reads_authenticated_paginated_json_and_sse() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let endpoint = fixture.endpoint.clone();
    let token = Some("Bearer fixture-credential");
    let (session, ()) = tokio::join!(
        sessions.session(Uuid::new_v4(), 1, &endpoint, Some("fixture-credential")),
        fixture.discover(token),
    );
    let session = session.unwrap();
    let (tools, ()) = tokio::join!(session.tools(), async {
        let first = fixture.next("tools/list").await;
        first.assert_token(token);
        assert!(first.body["params"].get("cursor").is_none());
        let first_id = first.body["id"].clone();
        first.result(json!({"resultType":"complete", "tools": [{
            "name": "lookup", "description": "Look up an item", "inputSchema": {"type": "object"},
            "annotations": {"readOnlyHint": "nonstandard optional field"}
        }], "nextCursor": "opaque /=="}));
        let second = fixture.next("tools/list").await;
        second.assert_token(token);
        assert_eq!(second.body["params"]["cursor"], "opaque /==");
        assert_ne!(second.body["id"], first_id);
        let id = &second.body["id"];
        let result = json!({"resultType":"complete", "tools": [{"name": "edit", "inputSchema": {"type": "object"}}]});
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
        "resultType": "complete",
        "content": [{"type": "text", "text": "done"}, {"type": "extension", "changed": 1}],
        "structuredContent": {"edited": true},
        "extensionField": true
    });
    let (result, ()) = tokio::join!(session.call("edit", args), async {
        let call = fixture.next("tools/call").await;
        call.assert_token(token);
        assert_eq!(call.body["params"]["name"], "edit");
        assert_eq!(
            call.body["params"]["arguments"],
            json!({"target": "fixture item"})
        );
        call.result(expected.clone());
    });
    assert_eq!(result.unwrap(), expected);
}

#[tokio::test]
async fn refused_sse_discovery_uses_only_the_matching_json_rpc_error() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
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
                "code": -32022, "message": "Unsupported version", "data": {"supported": [VERSION]}
            }});
            let body = format!("data: {unrelated}\n\ndata: {matching}\n\n");
            probe.reply((
                StatusCode::BAD_REQUEST,
                [(CONTENT_TYPE, "text/event-stream")],
                body,
            ));
            fixture.discover(None).await;
        },
    );
    assert!(session.is_ok());
}

#[tokio::test]
async fn uses_discovery_and_per_request_metadata_for_current_protocol() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
    let (tools, ()) = tokio::join!(session.tools(), async {
        let list = fixture.next("tools/list").await;
        list.assert_token(None);
        assert_eq!(
            list.body["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["name"], "Metheus",
            "{}",
            list.body
        );
        assert_eq!(
            list.body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
            VERSION
        );
        list.result(json!({
            "resultType": "complete", "ttlMs": 0, "cacheScope": "private",
            "tools": [{"name": "write", "inputSchema": {"type": "object"}}]
        }));
    });
    assert_eq!(tools.unwrap()[0].name, "write");
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        let call = fixture.next("tools/call").await;
        call.assert_token(None);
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
    let session = fixture.open(&sessions, id, 1).await;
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
    pending.result(json!({"resultType":"complete", "content": []}));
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
    let refreshed = fixture.open(&sessions, id, 1).await;
    let (result, ()) = tokio::join!(invoke_write(&refreshed), async {
        let call = fixture.next("tools/call").await;
        call.result(json!({"resultType":"complete", "content": []}));
    });
    result.unwrap();
}

#[tokio::test]
async fn discard_removes_only_the_chosen_revision_and_preserves_existing_leases() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let id = Uuid::new_v4();
    let old = fixture.open(&sessions, id, 1).await;
    let other_revision = fixture.open(&sessions, id, 2).await;
    sessions.discard(Binding {
        connection: id,
        connection_revision: 1,
    });
    let cached = timeout(DEADLINE, sessions.session(id, 2, &fixture.endpoint, None))
        .await
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&other_revision, &cached));
    let fresh = fixture.open(&sessions, id, 1).await;
    assert!(!Arc::ptr_eq(&old, &fresh));
    let (result, ()) = tokio::join!(invoke_write(&old), async {
        let call = fixture.next("tools/call").await;
        call.result(json!({"resultType":"complete", "content": []}));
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
    let old = fixture.open(&sessions, binding.connection, 1).await;
    let key = SessionKey {
        binding,
        authorization: Uuid::new_v4(),
    };
    let endpoint = fixture.endpoint.clone();
    let (current, ()) = tokio::join!(
        sessions.authorized(key, None, &endpoint, None),
        fixture.discover(None),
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
async fn http_not_found_does_not_replay_the_call() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        fixture
            .next("tools/call")
            .await
            .reply(StatusCode::NOT_FOUND);
    });
    assert_eq!(result, Err(Error::ResponseLost));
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
                probe.assert_token(Some("Bearer private-test-token"));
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
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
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
    let wrong_id = Body::from(
        r#"{"jsonrpc":"2.0","id":"wrong","result":{"resultType":"complete","content":[]}}"#,
    );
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
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
    for (fields, expected) in [
        (
            b"\"result\":{\"resultType\":\"complete\",\"content\":[{\"type\":\"text\",\"text\":\"a\xffb\"}]}}".as_slice(),
            Ok(json!({"resultType":"complete", "content": [{"type": "text", "text": "a\u{fffd}b"}]})),
        ),
        (
            b"\xff\"result\":{\"resultType\":\"complete\",\"content\":[]}}".as_slice(),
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
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
    let (result, ()) = tokio::join!(invoke_write(&session), async {
        let call = fixture.next("tools/call").await;
        let id = &call.body["id"];
        let keepalive = ": ignored event\n\n";
        let keepalives = Bytes::from(keepalive.repeat(BODY_LIMIT / (2 * keepalive.len()) + 1));
        let reply = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"resultType":"complete","content":[]}}}}"#
        );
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
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
    let long_id = format!("id: {}\n\n", "x".repeat(BODY_LIMIT / 2 + 1)).into_bytes();
    // Lossy UTF-8 decoding turns each invalid byte into a three-byte replacement.
    let mut long_comment = vec![b':'];
    long_comment.extend(std::iter::repeat_n(0xff, BODY_LIMIT / 3 + 1));
    long_comment.extend_from_slice(b"\n\n");
    for mut body in [long_id, long_comment] {
        let (result, ()) = tokio::join!(invoke_write(&session), async {
            let call = fixture.next("tools/call").await;
            let reply = json!({"jsonrpc": "2.0", "id": call.body["id"], "result": {"resultType":"complete", "content": []}});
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
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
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
        let body = format!(
            "data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"resultType\":\"complete\",\"content\":[]}}}}\n"
        );
        call.reply(([(CONTENT_TYPE, "text/event-stream")], body));
    });
    assert_eq!(result, Err(Error::ResponseLost));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn matching_remote_errors_report_definite_failure_without_remote_text() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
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
        call.result(json!({"resultType":"complete", "content": [{"type": "text", "text": "private fixture error text"}], "isError": true}));
    });
    assert_eq!(result, Err(Error::RemoteCallFailed));
}

#[tokio::test]
async fn repeated_pagination_cursors_fail_discovery() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
    let (tools, ()) = tokio::join!(session.tools(), async {
        fixture
            .next("tools/list")
            .await
            .result(json!({"resultType":"complete", "tools": [], "nextCursor": "same"}));
        let second = fixture.next("tools/list").await;
        assert_eq!(second.body["params"]["cursor"], "same");
        second.result(json!({"resultType":"complete", "tools": [], "nextCursor": "same"}));
    });
    assert_eq!(tools, Err(Error::Unavailable));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn resource_subscription_uses_acknowledged_sse_and_cancels() {
    let mut fixture = Fixture::start().await;
    let endpoint = fixture.endpoint.clone();
    let uri = "release://project/version";
    let token = Some("Bearer fixture-credential");
    let (session, ()) = tokio::join!(
        ResourceSession::connect(&endpoint, Some("fixture-credential")),
        async {
            let probe = fixture.next("server/discover").await;
            probe.assert_token(token);
            probe.result(json!({
                "resultType": "complete", "supportedVersions": [VERSION],
                "capabilities": {"resources": {}, "events": {"subscribe": true}}, "ttlMs": 0, "cacheScope": "private"
            }));
        }
    );
    let mut session = session.unwrap();
    let (resources, ()) = tokio::join!(session.list(), async {
        let list = fixture.next("resources/list").await;
        list.assert_token(token);
        list.result(
            json!({"resultType":"complete", "resources": [{"uri": uri, "name": "Version"}]}),
        );
    });
    assert_eq!(resources.unwrap()[0].uri, uri);
    let (stream_open, stream_closed) = oneshot::channel::<()>();
    let (subscription, ()) = tokio::join!(session.subscribe(uri), async {
        let listen = fixture.request().await;
        listen.assert_token(token);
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
async fn rejected_or_incompatible_discovery_never_downgrades() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let endpoint = fixture.endpoint.clone();
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::NOT_IMPLEMENTED,
        StatusCode::OK,
    ] {
        let (result, ()) = tokio::join!(
            timeout(
                DEADLINE,
                sessions.session(Uuid::new_v4(), 1, &endpoint, None)
            ),
            async {
                let probe = fixture.next("server/discover").await;
                if status == StatusCode::OK {
                    let error = json!({"jsonrpc":"2.0", "id":probe.body["id"],
                        "error":{"code":-32601, "message":"Method not found"}});
                    probe.reply(Json(error));
                } else {
                    probe.reply(status);
                }
            }
        );
        assert_eq!(result.unwrap().err(), Some(Error::Unavailable));
        assert!(fixture.requests.try_recv().is_err());
    }
    let (result, ()) = tokio::join!(
        timeout(DEADLINE, ResourceSession::connect(&endpoint, None)),
        async {
            fixture.next("server/discover").await.result(json!({
                "resultType": "complete", "supportedVersions": ["2025-11-25"],
                "capabilities": {"resources": {}}, "ttlMs": 0, "cacheScope": "private"
            }));
        }
    );
    assert_eq!(result.unwrap().err(), Some(Error::Unavailable));
    assert!(fixture.requests.try_recv().is_err());
}

#[tokio::test]
async fn incomplete_tool_results_are_never_replayed() {
    let mut fixture = Fixture::start().await;
    let sessions = Sessions::default();
    let session = fixture.open(&sessions, Uuid::new_v4(), 1).await;
    for reply in [
        json!({"content": []}),
        json!({"resultType": "input_required", "content": []}),
    ] {
        let (result, ()) = tokio::join!(invoke_write(&session), async {
            fixture.next("tools/call").await.result(reply);
        });
        assert_eq!(result, Err(Error::ResponseLost));
        assert!(fixture.requests.try_recv().is_err());
    }
}
