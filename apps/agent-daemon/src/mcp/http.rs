//! Streamable HTTP transport for configured MCP connections.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Client, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const SESSION_ID: &str = "mcp-session-id";
const PROTOCOL_VERSION: &str = "mcp-protocol-version";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const BODY_LIMIT: usize = 1024 * 1024;
const MAX_TOOL_PAGES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Error {
    Authorization,
    ResponseLost,
    RemoteCallFailed,
    Unavailable,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Authorization => "MCP authorization required",
            Self::ResponseLost => "MCP call outcome unknown",
            Self::RemoteCallFailed => "MCP tool reported a failure",
            Self::Unavailable => "MCP connection unavailable",
        })
    }
}

impl std::error::Error for Error {}

impl Error {
    fn during_discovery(self) -> Self {
        match self {
            Self::Authorization => Self::Authorization,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Definition {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) input_schema: Value,
}

type Key = (Uuid, i64);
type Entry = OnceCell<Result<Arc<Session>, Error>>;
type Entries = Mutex<HashMap<Key, Arc<Entry>>>;

pub(super) struct Sessions {
    entries: Arc<Entries>,
    idle_timeout: Duration,
    request_timeout: Duration,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            entries: Arc::default(),
            idle_timeout: IDLE_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
        }
    }
}

impl Sessions {
    pub(super) async fn session(
        &self,
        id: Uuid,
        revision: i64,
        endpoint: &str,
        credential: Option<&str>,
    ) -> Result<Arc<Session>, Error> {
        let key = (id, revision);
        let entry = {
            let mut entries = self.entries.lock().expect("MCP session cache poisoned");
            if let Some(entry) = entries.get(&key)
                && !matches!(entry.get(), Some(Err(_)))
                && !matches!(entry.get(), Some(Ok(session)) if session.expired.load(Ordering::Relaxed))
                && !idle_remaining(entry, self.idle_timeout).is_zero()
            {
                Arc::clone(entry)
            } else {
                let entry = Arc::new(OnceCell::new());
                entries.insert(key, Arc::clone(&entry));
                tokio::spawn(expire_idle(
                    Arc::downgrade(&self.entries),
                    key,
                    Arc::downgrade(&entry),
                    self.idle_timeout,
                ));
                entry
            }
        };
        let session = entry
            .get_or_init(|| async {
                timeout(
                    self.request_timeout,
                    Session::connect(endpoint, credential, self.request_timeout),
                )
                .await
                .unwrap_or(Err(Error::Unavailable))
                .map(Arc::new)
                .map_err(Error::during_discovery)
            })
            .await
            .as_ref()
            .map_err(|error| *error)?;
        session.touch();
        Ok(Arc::clone(session))
    }

    pub(super) fn discard(&self, id: Uuid, revision: i64) {
        let removed = self
            .entries
            .lock()
            .expect("MCP session cache poisoned")
            .remove(&(id, revision));
        drop(removed);
    }

    pub(super) fn discard_current(&self, id: Uuid, revision: i64, session: &Arc<Session>) -> bool {
        let mut entries = self.entries.lock().expect("MCP session cache poisoned");
        let key = (id, revision);
        if matches!(entries.get(&key).and_then(|entry| entry.get()), Some(Ok(current)) if Arc::ptr_eq(current, session))
        {
            let removed = entries.remove(&key);
            drop(entries);
            drop(removed);
            return true;
        }
        false
    }
}

fn idle_remaining(entry: &Arc<Entry>, idle_timeout: Duration) -> Duration {
    if Arc::strong_count(entry) > 1 {
        return idle_timeout;
    }
    match entry.get() {
        Some(Ok(session)) if Arc::strong_count(session) > 1 => idle_timeout,
        Some(Ok(session)) => idle_timeout.saturating_sub(
            session
                .last_activity
                .lock()
                .expect("MCP session activity lock poisoned")
                .elapsed(),
        ),
        _ => Duration::ZERO,
    }
}

async fn expire_idle(entries: Weak<Entries>, key: Key, expected: Weak<Entry>, idle: Duration) {
    let mut remaining = idle;
    loop {
        sleep(remaining).await;
        let Some(entries) = entries.upgrade() else {
            return;
        };
        let mut entries = entries.lock().expect("MCP session cache poisoned");
        let Some(entry) = entries.get(&key) else {
            return;
        };
        if Arc::as_ptr(entry) != expected.as_ptr() {
            return;
        }
        remaining = idle_remaining(entry, idle);
        if remaining.is_zero() {
            let removed = entries.remove(&key);
            drop(entries);
            drop(removed);
            return;
        }
    }
}

pub(super) struct Session {
    client: Client,
    endpoint: Url,
    session_id: Option<HeaderValue>,
    version: Option<&'static str>,
    has_tools: bool,
    next_id: AtomicU64,
    expired: AtomicBool,
    request_timeout: Duration,
    last_activity: Mutex<Instant>,
}

struct Activity<'a>(&'a Session);

impl Drop for Activity<'_> {
    fn drop(&mut self) {
        self.0.touch();
    }
}

#[derive(Serialize)]
struct Message<Params> {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Params>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolPage {
    tools: Vec<Definition>,
    next_cursor: Option<String>,
}

impl Session {
    pub(super) async fn inspect(endpoint: &str, credential: &str) -> Result<Self, Error> {
        timeout(
            REQUEST_TIMEOUT,
            Self::connect(endpoint, Some(credential), REQUEST_TIMEOUT),
        )
        .await
        .unwrap_or(Err(Error::Unavailable))
    }

    async fn connect(
        endpoint: &str,
        credential: Option<&str>,
        request_timeout: Duration,
    ) -> Result<Self, Error> {
        let endpoint = Url::parse(endpoint).map_err(|_| Error::Unavailable)?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.host().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(Error::Unavailable);
        }

        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(credential) = credential {
            let mut bearer = HeaderValue::from_str(&format!("Bearer {credential}"))
                .map_err(|_| Error::Authorization)?;
            bearer.set_sensitive(true);
            headers.insert(AUTHORIZATION, bearer);
        }
        let client = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            // Hyper can retry unstarted requests on pooled connections independently of reqwest.
            .pool_max_idle_per_host(0)
            .no_proxy()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(request_timeout)
            .build()
            .map_err(|_| Error::Unavailable)?;
        let mut session = Self {
            client,
            endpoint,
            session_id: None,
            version: None,
            has_tools: false,
            next_id: AtomicU64::new(1),
            expired: AtomicBool::new(false),
            request_timeout,
            last_activity: Mutex::new(Instant::now()),
        };
        let (id, response) = session
            .request(
                "initialize",
                Some(json!({
                    "protocolVersion": PROTOCOL_VERSIONS[0],
                    "capabilities": {},
                    "clientInfo": {"name": "Metheus", "version": env!("CARGO_PKG_VERSION")}
                })),
            )
            .await?;
        let session_id = parse_session_id(response.headers())?;
        let result = read_result(response, id).await?;
        session.version = PROTOCOL_VERSIONS
            .into_iter()
            .find(|version| result["protocolVersion"].as_str() == Some(*version));
        let capabilities = result["capabilities"]
            .as_object()
            .ok_or(Error::Unavailable)?;
        if session.version.is_none() {
            return Err(Error::Unavailable);
        }
        session.has_tools = capabilities.get("tools").is_some_and(Value::is_object);
        session.session_id = session_id;
        let response = session
            .post(Message::<()> {
                jsonrpc: "2.0",
                id: None,
                method: "notifications/initialized",
                params: None,
            })
            .await?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(Error::Unavailable);
        }
        Ok(session)
    }

    pub(super) async fn tools(&self) -> Result<Vec<Definition>, Error> {
        let _activity = Activity(self);
        timeout(self.request_timeout, self.list_tools())
            .await
            .unwrap_or(Err(Error::Unavailable))
            .map_err(Error::during_discovery)
    }

    async fn list_tools(&self) -> Result<Vec<Definition>, Error> {
        if self.expired.load(Ordering::Relaxed) {
            return Err(Error::Unavailable);
        }
        if !self.has_tools {
            return Ok(Vec::new());
        }
        let mut tools = Vec::new();
        #[derive(Serialize)]
        struct Params<'a> {
            cursor: &'a str,
        }
        let mut cursors: Vec<String> = Vec::new();
        for _ in 0..MAX_TOOL_PAGES {
            let params = cursors.last().map(|cursor| Params { cursor });
            let (id, response) = self.request("tools/list", params).await?;
            let page: ToolPage = serde_json::from_value(read_result(response, id).await?)
                .map_err(|_| Error::Unavailable)?;
            tools.extend(page.tools);
            let Some(next) = page.next_cursor else {
                let mut names = HashSet::new();
                if tools.iter().any(|tool| {
                    tool.name.is_empty()
                        || !tool.input_schema.is_object()
                        || !names.insert(&tool.name)
                }) {
                    return Err(Error::Unavailable);
                }
                return Ok(tools);
            };
            if cursors.contains(&next) {
                return Err(Error::Unavailable);
            }
            cursors.push(next);
        }
        Err(Error::Unavailable)
    }

    pub(super) async fn call(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
    ) -> Result<Value, Error> {
        let _activity = Activity(self);
        if !self.has_tools {
            return Err(Error::Unavailable);
        }
        #[derive(Serialize)]
        struct Params<'a> {
            name: &'a str,
            arguments: &'a Map<String, Value>,
        }
        let (id, response) = self
            .request("tools/call", Some(Params { name, arguments }))
            .await?;
        let result = read_result(response, id).await?;
        if !result["content"].is_array() {
            return Err(Error::ResponseLost);
        }
        match result.get("isError") {
            Some(Value::Bool(true)) => Err(Error::RemoteCallFailed),
            Some(Value::Bool(false)) | None => Ok(result),
            _ => Err(Error::ResponseLost),
        }
    }

    fn touch(&self) {
        *self
            .last_activity
            .lock()
            .expect("MCP session activity lock poisoned") = Instant::now();
    }

    async fn request(
        &self,
        method: &'static str,
        params: Option<impl Serialize>,
    ) -> Result<(u64, Response), Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let response = self
            .post(Message {
                jsonrpc: "2.0",
                id: Some(id),
                method,
                params,
            })
            .await?;
        Ok((id, response))
    }

    async fn post(&self, message: Message<impl Serialize>) -> Result<Response, Error> {
        if self.expired.load(Ordering::Relaxed) {
            return Err(Error::Unavailable);
        }
        let mut body = RequestBody(Vec::new());
        serde_json::to_writer(&mut body, &message).map_err(|_| Error::Unavailable)?;
        let mut request = self.client.post(self.endpoint.clone()).body(body.0);
        if let Some(version) = self.version {
            request = request.header(PROTOCOL_VERSION, version);
        }
        if let Some(session_id) = &self.session_id {
            request = request.header(SESSION_ID, session_id);
        }
        let response = request.send().await.map_err(|error| {
            if error.is_connect() || error.is_builder() {
                Error::Unavailable
            } else {
                Error::ResponseLost
            }
        })?;
        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Error::Authorization),
            StatusCode::NOT_FOUND if self.session_id.is_some() => {
                self.expired.store(true, Ordering::Relaxed);
                Err(Error::Unavailable)
            }
            status if status.is_success() => Ok(response),
            _ => Err(Error::ResponseLost),
        }
    }
}

struct RequestBody(Vec<u8>);

impl io::Write for RequestBody {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > BODY_LIMIT - self.0.len() {
            return Err(io::Error::other("MCP request exceeds body limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn parse_session_id(headers: &HeaderMap) -> Result<Option<HeaderValue>, Error> {
    let mut values = headers.get_all(SESSION_ID).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some()
        || value.is_empty()
        || !value
            .as_bytes()
            .iter()
            .all(|&byte| matches!(byte, 0x21..=0x7e))
    {
        return Err(Error::Unavailable);
    }
    let mut value = value.clone();
    value.set_sensitive(true);
    Ok(Some(value))
}

async fn read_result(mut response: Response, id: u64) -> Result<Value, Error> {
    let media_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|content_type| content_type.to_str().ok())
        .and_then(|content_type| content_type.split(';').next())
        .map(str::trim)
        .ok_or(Error::ResponseLost)?;
    let streaming = media_type.eq_ignore_ascii_case("text/event-stream");
    if !streaming && !media_type.eq_ignore_ascii_case("application/json") {
        return Err(Error::ResponseLost);
    }
    if response
        .content_length()
        .is_some_and(|len| len > BODY_LIMIT as u64)
    {
        return Err(Error::ResponseLost);
    }
    let mut remaining = BODY_LIMIT;
    let mut body = Vec::new();
    let mut sse = Sse::default();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::ResponseLost)? {
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or(Error::ResponseLost)?;
        if streaming {
            if let Some(result) = sse.push(&chunk, id) {
                return result;
            }
        } else {
            body.extend_from_slice(&chunk);
        }
    }
    if streaming {
        // shortcut: a dropped SSE returns an unknown outcome, add GET resumption if recovery is required.
        return Err(Error::ResponseLost);
    }
    let message = serde_json::from_slice(&body).map_err(|_| Error::ResponseLost)?;
    matching_reply(message, id).unwrap_or(Err(Error::ResponseLost))
}

fn matching_reply(mut message: Value, id: u64) -> Option<Result<Value, Error>> {
    let fields = message.as_object_mut()?;
    if fields.get("id").and_then(Value::as_u64) != Some(id) || fields.contains_key("method") {
        return None;
    }
    if fields.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(Err(Error::ResponseLost));
    }
    Some(match (fields.remove("result"), fields.get("error")) {
        (Some(result @ Value::Object(_)), None) => Ok(result),
        (None, Some(error)) if error["code"].is_i64() && error["message"].is_string() => {
            Err(Error::RemoteCallFailed)
        }
        _ => Err(Error::ResponseLost),
    })
}

#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    event: Vec<u8>,
    after_cr: bool,
    started: bool,
}

impl Sse {
    fn push(&mut self, chunk: &[u8], id: u64) -> Option<Result<Value, Error>> {
        for part in chunk.split_inclusive(|&byte| matches!(byte, b'\r' | b'\n')) {
            if self.after_cr && part == b"\n" {
                self.after_cr = false;
                continue;
            }
            self.after_cr = part.ends_with(b"\r");
            if let Some((&(b'\r' | b'\n'), bytes)) = part.split_last() {
                self.line.extend_from_slice(bytes);
            } else {
                self.line.extend_from_slice(part);
                continue;
            }
            let mut line = self.line.as_slice();
            if !self.started {
                self.started = true;
                line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
            }
            if line.is_empty() {
                if !self.event.iter().all(u8::is_ascii_whitespace) {
                    let Ok(message) = serde_json::from_slice(&self.event) else {
                        return Some(Err(Error::ResponseLost));
                    };
                    if let Some(result) = matching_reply(message, id) {
                        return Some(result);
                    }
                }
                self.event.clear();
            } else if let Some(data) = line.strip_prefix(b"data:") {
                self.event
                    .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                self.event.push(b'\n');
            } else if line == b"data" {
                self.event.push(b'\n');
            }
            self.line.clear();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::io;

    use axum::body::{Body, Bytes};
    use axum::extract::{OriginalUri, State};
    use axum::http::Method;
    use axum::http::header::LOCATION;
    use axum::response::{IntoResponse, Response};
    use axum::{Json, Router};
    use futures::{StreamExt, stream};
    use tokio::net::TcpListener;
    use tokio::sync::{mpsc, oneshot};
    use tokio::task::JoinHandle;

    use super::*;

    const PATH: &str = "/custom/connector/mcp?workspace=fixture%20team";
    const DEADLINE: Duration = Duration::from_secs(2);

    struct Fixture {
        endpoint: String,
        requests: mpsc::Receiver<Request>,
        server: JoinHandle<()>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    struct Request {
        uri: String,
        headers: HeaderMap,
        body: Value,
        reply: oneshot::Sender<Response>,
    }

    async fn receive(
        State(requests): State<mpsc::Sender<Request>>,
        OriginalUri(uri): OriginalUri,
        method: Method,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        assert_eq!(method, Method::POST);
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
        fn reply(self, response: impl IntoResponse) {
            self.reply.send(response.into_response()).unwrap();
        }

        fn result(self, result: Value) {
            let id = self.body["id"].clone();
            self.reply(Json(json!({"jsonrpc": "2.0", "id": id, "result": result})));
        }

        fn session_headers(
            &self,
            token: Option<&str>,
            version: Option<&str>,
            session: Option<&str>,
        ) {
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
        async fn start() -> Self {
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

        async fn next(&mut self, method: &str) -> Request {
            let request = timeout(DEADLINE, self.requests.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(request.uri, PATH);
            assert_eq!(request.body["jsonrpc"], "2.0");
            assert_eq!(request.body["method"], method);
            assert_eq!(
                request.headers[ACCEPT],
                "application/json, text/event-stream"
            );
            assert_eq!(request.headers[CONTENT_TYPE], "application/json");
            request
        }

        async fn handshake(
            &mut self,
            token: Option<&str>,
            version: &str,
            session_id: Option<&str>,
        ) {
            let init = self.next("initialize").await;
            init.session_headers(token, None, None);
            assert_eq!(init.body["params"]["protocolVersion"], "2025-11-25");
            assert_eq!(init.body["params"]["capabilities"], json!({}));
            assert_eq!(init.body["params"]["clientInfo"]["name"], "Metheus");
            let response = Json(json!({
                "jsonrpc": "2.0", "id": init.body["id"], "result": {
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fixture", "version": "1"}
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
        session.call("write", &Map::new()).await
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
            assert!(first.body.get("params").is_none());
            let first_id = first.body["id"].clone();
            first.result(json!({"tools": [{
                "name": "lookup", "description": "Look up an item", "inputSchema": {"type": "object"},
                "annotations": {"readOnlyHint": true}
            }], "nextCursor": "opaque /=="}));
            let second = fixture.next("tools/list").await;
            second.session_headers(token, Some(version), session_id);
            assert_eq!(second.body["params"]["cursor"], "opaque /==");
            assert_ne!(second.body["id"], first_id);
            let id = &second.body["id"];
            let result = json!({"tools": [{"name": "edit", "inputSchema": {"type": "object"}}]});
            let reply = format!(
                "data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\r\ndata: \"result\":{result}}}\r\n\r\n"
            );
            let chunks = [
                Bytes::from_static(b"\xef\xbb\xbf: keepalive\r"),
                Bytes::from_static(b"\nid: primer\r\ndata:\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\r\n\r\n"),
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
        let expected = json!({"content": [{"type": "text", "text": "done"}], "structuredContent": {"edited": true}});
        let (result, ()) = tokio::join!(session.call("edit", &args), async {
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
        sessions.discard(id, 1);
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
            (StatusCode::UNAUTHORIZED, Error::Authorization),
            (StatusCode::FORBIDDEN, Error::Authorization),
            (StatusCode::TEMPORARY_REDIRECT, Error::Unavailable),
        ] {
            let (result, ()) = tokio::join!(
                sessions.session(id, 1, &endpoint, Some("private-test-token")),
                async {
                    let init = fixture.next("initialize").await;
                    init.session_headers(Some("Bearer private-test-token"), None, None);
                    init.reply((status, [(LOCATION, "/elsewhere")], "remote private error"));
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
    async fn an_unfinished_sse_body_times_out_and_is_not_replayed() {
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
}
