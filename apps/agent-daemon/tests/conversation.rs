#[path = "attachments/scenarios.rs"]
mod attachments;
#[path = "duties/scenarios.rs"]
mod duties;

use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response as FixtureResponse};
use axum::routing::post;
use axum::{Json, Router};
use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Client, Response};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio::time::timeout;

#[path = "conversation/activity_status.rs"]
mod activity_status;
#[path = "conversation/bot_card_lookup.rs"]
mod bot_card_lookup;
#[path = "conversation/bot_card_repair.rs"]
mod bot_card_repair;
#[path = "conversation/bot_cards.rs"]
mod bot_cards;
#[path = "conversation/bot_computer.rs"]
mod bot_computer;
#[path = "conversation/bot_placement.rs"]
mod bot_placement;
#[path = "conversation/bot_questions.rs"]
mod bot_questions;
#[path = "conversation/card_functions.rs"]
mod card_functions;
#[path = "conversation/card_recall.rs"]
mod card_recall;
#[path = "conversation/card_withdrawal.rs"]
mod card_withdrawal;
#[cfg(unix)]
#[path = "conversation/computer_control.rs"]
mod computer_control;
#[path = "conversation/credential_requests.rs"]
mod credential_requests;
#[path = "conversation/deletion.rs"]
mod deletion;
#[path = "conversation/desktop_tools.rs"]
mod desktop_tools;
#[path = "conversation/host_tools.rs"]
mod host_tools;
#[path = "support/https.rs"]
mod https;
#[path = "conversation/library.rs"]
mod library;
#[path = "conversation/library_tools.rs"]
mod library_tools;
#[path = "conversation/mcp.rs"]
mod mcp;
#[path = "conversation/mcp_oauth.rs"]
mod mcp_oauth;
#[path = "conversation/observational_memory.rs"]
mod observational_memory;
#[path = "conversation/pairing.rs"]
mod pairing;
#[path = "conversation/provider_capture.rs"]
mod provider_capture;
#[path = "conversation/provider_settings.rs"]
mod provider_settings;
#[path = "conversation/recovery.rs"]
mod recovery;
#[path = "conversation/request_problems.rs"]
mod request_problems;
#[path = "conversation/scheduled_tasks.rs"]
mod scheduled_tasks;
#[path = "conversation/screen_executor.rs"]
mod screen_executor;
#[path = "conversation/source_recall.rs"]
mod source_recall;
#[path = "../../../crates/agent/src/agent/conversation/tests/steer.rs"]
mod steer;
#[path = "conversation/subagent_reports.rs"]
mod subagent_reports;
#[path = "conversation/tool_discovery_search.rs"]
mod tool_discovery_search;
#[path = "conversation/user_memory.rs"]
mod user_memory;
#[path = "conversation/vault_http.rs"]
mod vault_http;
#[path = "conversation/vault_settings.rs"]
mod vault_settings;

#[path = "conversation/web_search.rs"]
mod web_search;

#[path = "conversation/work_control.rs"]
mod work_control;

const DEADLINE: Duration = Duration::from_secs(15);
// Ordinary protocol fixtures use a catalog model with room for the actual tool definitions.
const MODEL: &str = FULL_CONTEXT_MODEL;
const FULL_CONTEXT_MODEL: &str = "gpt-4.1-mini";

struct ManagedChild(Child);

impl ManagedChild {
    fn kill(&mut self) -> io::Result<()> {
        let _ = self.0.kill();
        self.0.wait().map(drop)
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Daemon {
    child: ManagedChild,
    url: String,
    stdout: JoinHandle<Vec<u8>>,
    stderr: JoinHandle<Vec<u8>>,
    diagnostics: broadcast::Sender<Vec<u8>>,
}

impl Daemon {
    fn command(db: &Path, provider: &Provider) -> Command {
        provision_settings(db);
        let profile = daemon_home(db)
            .parent()
            .expect("Daemon Home belongs to a temporary profile");
        let mut command = Command::new(env!("CARGO_BIN_EXE_metheus-agent-daemon"));
        command
            .env("HOME", profile)
            .env("USERPROFILE", profile)
            .env("CREDENTIALS_DIRECTORY", profile)
            .env_remove("METHEUS_BOT_SCREEN_EXECUTOR")
            .env_remove("METHEUS_HOST_TOOLS")
            .env_remove("METHEUS_AGENT_MODEL")
            .env_remove("METHEUS_AGENT_RECALL_MODEL_DIR")
            .env_remove("METHEUS_AGENT_RECALL_BUNDLE_DIR")
            .env_remove("METHEUS_AGENT_RECALL_DOWNLOAD")
            .env_remove("METHEUS_AGENT_RECALL_MODEL_SOURCE")
            .env_remove("OPENAI_API_KEY")
            .env("OPENAI_BASE_URL", format!("{}/v1", provider.url))
            .env("ANTHROPIC_BASE_URL", &provider.url)
            .env("NO_PROXY", "127.0.0.1")
            .env("TMPDIR", profile)
            .env("TMP", profile)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    async fn start(db: &Path, provider: &Provider) -> Self {
        Self::start_with_model(db, provider, MODEL).await
    }

    async fn start_with_model(db: &Path, provider: &Provider, model: &str) -> Self {
        let mut command = Self::command(db, provider);
        command
            .env("METHEUS_AGENT_MODEL", model)
            .env("OPENAI_API_KEY", BOOTSTRAP_KEY);
        Self::launch(command).await
    }

    async fn launch(command: Command) -> Self {
        Self::try_launch(command)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
    }

    async fn try_launch(mut command: Command) -> Result<Self, String> {
        let mut child = ManagedChild(command.spawn().expect("start Agent Daemon binary"));
        let stderr = child.0.stderr.take().expect("daemon stderr is piped");
        let (diagnostics, _) = broadcast::channel(64);
        let lines = diagnostics.clone();
        let stderr = tokio::task::spawn_blocking(move || {
            let mut reader = BufReader::new(stderr);
            let mut logs = Vec::new();
            loop {
                let start = logs.len();
                if reader
                    .read_until(b'\n', &mut logs)
                    .expect("read daemon stderr")
                    == 0
                {
                    return logs;
                }
                if lines.receiver_count() > 0 {
                    let _ = lines.send(logs[start..].to_vec());
                }
            }
        });
        let stdout = child.0.stdout.take().expect("daemon stdout is piped");
        // Even serial launches of the debug binary can take more than 15s on
        // hosted Windows runners. Bound only the wait for LISTENING separately.
        let startup_deadline = if cfg!(windows)
            && std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted")
        {
            Duration::from_secs(45)
        } else {
            DEADLINE
        };
        let started = std::time::Instant::now();
        let (received, line, mut stdout) = timeout(
            startup_deadline,
            tokio::task::spawn_blocking(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                let received = reader.read_line(&mut line)?;
                Ok::<_, io::Error>((received, line, reader))
            }),
        )
        .await
        .expect("daemon startup timed out")
        .expect("daemon startup reader task")
        .expect("read daemon startup line");
        if started.elapsed() >= DEADLINE {
            eprintln!("Slow test daemon startup took {:?}", started.elapsed());
        }
        if received == 0 {
            let logs = stderr.await.expect("collect daemon stderr");
            assert_secret_free(&logs);
            return Err(format!(
                "daemon exited before binding: {}",
                String::from_utf8_lossy(&logs)
            ));
        }
        assert_secret_free(line.as_bytes());
        let url = line
            .trim_end()
            .strip_prefix("LISTENING ")
            .expect("daemon reported a bound address")
            .to_owned();
        let stdout = tokio::task::spawn_blocking(move || {
            let mut logs = Vec::new();
            stdout.read_to_end(&mut logs).expect("read daemon stdout");
            logs
        });
        Ok(Self {
            child,
            url,
            stdout,
            stderr,
            diagnostics,
        })
    }

    async fn stop(mut self) {
        self.child.kill().expect("stop daemon process");
        assert_secret_free(&self.stdout.await.expect("collect daemon stdout"));
        assert_secret_free(&self.stderr.await.expect("collect daemon stderr"));
    }

    async fn create(&self, client: &Client) -> Value {
        self.create_with(client, json!({ "name": "Lumen" })).await
    }

    async fn create_with(&self, client: &Client, input: Value) -> Value {
        let response = client
            .post(format!("{}/bots", self.url))
            .bearer_auth(SETTINGS_TOKEN)
            .json(&input)
            .send()
            .await
            .expect("create Bot");
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json().await.expect("read created Bot")
    }

    async fn read(&self, client: &Client, bot: &str) -> Value {
        Self::conversation_from_snapshot(&self.snapshot(client, bot).await)
    }

    fn conversation_from_snapshot(snapshot: &Value) -> Value {
        let messages: Vec<_> = snapshot["items"]
            .as_array()
            .expect("Conversation Snapshot items")
            .iter()
            .filter(|item| item["kind"] == "message")
            .map(|item| &item["message"])
            .collect();
        json!({"bot": snapshot["bot"], "messages": messages})
    }

    async fn snapshot(&self, client: &Client, bot: &str) -> Value {
        client
            .get(format!("{}/bots/{bot}", self.url))
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .expect("open Bot Conversation")
            .error_for_status()
            .expect("Bot exists")
            .json()
            .await
            .expect("read Bot Conversation")
    }

    async fn send(&self, client: &Client, bot: &str, text: &str) -> Response {
        self.send_as(client, bot, text, SETTINGS_TOKEN).await
    }

    async fn send_as(&self, client: &Client, bot: &str, text: &str, token: &str) -> Response {
        client
            .post(format!("{}/bots/{bot}/messages", self.url))
            .bearer_auth(token)
            .json(&json!({ "text": text }))
            .send()
            .await
            .expect("send Conversation message")
    }

    async fn retry_work(&self, client: &Client, bot: &str, message: i64) -> StatusCode {
        client
            .post(format!("{}/bots/{bot}/work/{message}/retry", self.url))
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn notifications(&self, client: &Client, token: &str) -> ReplyStream {
        let mut stream = ReplyStream::new(
            client
                .get(format!("{}/conversations/events", self.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap(),
        );
        assert_eq!(stream.expect("caught_up").await, Value::Null);
        stream
    }

    async fn events(&self, client: &Client, bot: &str, after: i64) -> ReplyStream {
        let response = client
            .get(format!("{}/bots/{bot}/events", self.url))
            .bearer_auth(SETTINGS_TOKEN)
            .header("Last-Event-ID", after)
            .send()
            .await
            .expect("subscribe to Conversation events");
        ReplyStream::new(response)
    }
}

struct ProviderCall {
    body: Value,
    serialized_tools: String,
    uri: Uri,
    headers: HeaderMap,
    response: mpsc::Sender<FixtureResponse>,
}

impl ProviderCall {
    fn is_observation(&self) -> bool {
        self.system_starts_with("Summarize the committed Conversation")
    }

    fn is_reflection(&self) -> bool {
        self.system_starts_with("Condense historical Conversation observations")
    }

    fn system_starts_with(&self, prefix: &str) -> bool {
        let system = if self.uri.path() == MESSAGES_PATH {
            &self.body["system"][0]["text"]
        } else {
            let message = &self.body["messages"][0];
            if message["role"] != "system" {
                return false;
            }
            &message["content"][0]["text"]
        };
        system.as_str().is_some_and(|text| text.starts_with(prefix))
    }

    fn assert_request(&self, path: &str, model: &str, key: &str) {
        assert_eq!(self.uri.path(), path);
        assert_eq!(self.body["model"], model);
        assert_secret_free(self.body.to_string().as_bytes());
        if path == "/v1/messages" {
            assert!(
                self.headers["x-api-key"] == key,
                "Anthropic credential changed or missing"
            );
            assert_eq!(self.headers["anthropic-version"], "2023-06-01");
            assert!(!self.headers.contains_key("authorization"));
        } else {
            assert!(
                self.headers["authorization"] == format!("Bearer {key}"),
                "OpenAI credential changed or missing"
            );
            assert!(!self.headers.contains_key("x-api-key"));
        }
    }

    fn chat_messages(&self) -> &[Value] {
        let messages = self.body["messages"]
            .as_array()
            .expect("Chat Completions messages");
        assert_eq!(messages[0]["role"], "system");
        &messages[1..]
    }

    fn assert_messages(&self, expected: &[(&str, &str)]) {
        self.assert_model_messages(MODEL, expected);
    }

    fn assert_model_messages(&self, model: &str, expected: &[(&str, &str)]) {
        assert_eq!(self.body["model"], model);
        let messages: Vec<_> = self
            .chat_messages()
            .iter()
            .map(|message| {
                (
                    message["role"].as_str().unwrap(),
                    message["content"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(messages, expected);
    }

    async fn cancelled(&self) {
        timeout(DEADLINE, self.response.closed())
            .await
            .expect("client dropped the held provider request");
    }

    async fn respond(self, response: FixtureResponse) {
        self.response
            .send(response)
            .await
            .expect("Rig is waiting for the response");
    }

    /// Send raw SSE frames individually. Drop the sender for EOF, or await `closed()`
    /// to observe a cancellation after the response headers have been sent.
    async fn sse(self) -> mpsc::Sender<io::Result<String>> {
        let (tx, rx) = mpsc::channel(1);
        let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
        self.respond(
            FixtureResponse::builder()
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(stream))
                .unwrap(),
        )
        .await;
        tx
    }

    async fn frames(self, frames: Vec<Value>) {
        let mut body = String::new();
        for frame in frames {
            if let Some(event) = frame["type"].as_str() {
                body.push_str(&format!("event: {event}\n"));
            }
            body.push_str(&format!("data: {frame}\n\n"));
        }
        self.sse().await.send(Ok(body)).await.unwrap();
    }

    async fn chat(self, mut delta: Value, finish: &str) {
        if let Some(calls) = delta["tool_calls"].as_array_mut() {
            for (index, call) in calls.iter_mut().enumerate() {
                call["index"] = json!(index);
            }
        }
        let chunk = |choices| {
            json!({
                "id": "chatcmpl-fixture", "object": "chat.completion.chunk", "created": 1,
                "model": self.body["model"], "choices": choices,
            })
        };
        let content = chunk(json!([{"index": 0, "delta": delta, "finish_reason": null}]));
        let end = chunk(json!([{"index": 0, "delta": {}, "finish_reason": finish}]));
        let mut usage = chunk(json!([]));
        usage["usage"] = json!({"prompt_tokens": 9, "completion_tokens": 2, "total_tokens": 11});
        self.frames(vec![content, end, usage]).await;
    }

    async fn text(self, text: &str) {
        self.chat(json!({"role":"assistant", "content":text}), "stop")
            .await;
    }

    async fn server_error(self) {
        self.respond(provider_settings::retry_now_response()).await;
    }

    async fn exhaust_retries(self, provider: &mut Provider) {
        self.server_error().await;
        for _ in 0..2 {
            provider.next().await.server_error().await;
        }
    }

    async fn finish(self) {
        self.text("").await;
    }

    async fn tools(self, calls: &[(&str, &str, Value)]) {
        self.text_and_tools("", calls).await;
    }

    async fn text_and_tools(self, text: &str, calls: &[(&str, &str, Value)]) {
        if self.uri.path() == MESSAGES_PATH {
            let mut content = Vec::new();
            if !text.is_empty() {
                content.push(json!({"type":"text", "text":text}));
            }
            content.extend(calls.iter().map(|(id, name, args)| {
                json!({
                    "type":"tool_use", "id":id, "name":name, "input": args
                })
            }));
            self.messages(json!(content), "tool_use").await;
            return;
        }
        let calls: Vec<_> = calls.iter().map(|(id, name, args)| json!({
            "id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}
        })).collect();
        self.chat(
            json!({"role":"assistant", "content":text, "tool_calls":calls}),
            "tool_calls",
        )
        .await;
    }

    fn last_message(&self) -> &Value {
        self.body["messages"].as_array().unwrap().last().unwrap()
    }

    fn started_agent(&self) -> &str {
        self.last_message()["content"]
            .as_str()
            .and_then(|text| text.split('`').nth(1))
            .expect("Rig task returned an Agent ID")
    }

    async fn messages_reply(self, text: &str) {
        self.messages(json!([{"type":"text", "text":text}]), "end_turn")
            .await;
    }

    async fn messages(self, content: Value, stop: &str) {
        let mut frames = vec![json!({"type":"message_start", "message":{
            "id":"msg_fixture", "type":"message", "role":"assistant", "model":self.body["model"],
            "content":[], "usage":{"input_tokens":3, "output_tokens":0}
        }})];
        for (index, block) in content.as_array().unwrap().iter().enumerate() {
            let mut start = block.clone();
            let delta = match block["type"].as_str().unwrap() {
                "tool_use" => {
                    start["input"] = json!({});
                    json!({"type":"input_json_delta", "partial_json":block["input"].to_string()})
                }
                "text" => {
                    start["text"] = json!("");
                    json!({"type":"text_delta", "text":block["text"]})
                }
                other => panic!("unexpected fixture block {other}"),
            };
            frames.extend([
                json!({"type":"content_block_start", "index":index, "content_block":start}),
                json!({"type":"content_block_delta", "index":index, "delta":delta}),
                json!({"type":"content_block_stop", "index":index}),
            ]);
        }
        frames.extend([
            json!({"type":"message_delta", "delta":{"stop_reason":stop, "stop_sequence":null}, "usage":{"output_tokens":2}}),
            json!({"type":"message_stop"}),
        ]);
        self.frames(frames).await;
    }

    async fn responses(self, output: Value) {
        let body = json!({
            "id": "resp_fixture", "object": "response", "model": self.body["model"],
            "status": "completed", "output": output,
            "usage": {"input_tokens": 9, "output_tokens": 2, "total_tokens": 11}
        });
        self.frames(vec![json!({"type":"response.completed", "response":body})])
            .await;
    }
}

struct Provider {
    url: String,
    calls: mpsc::Receiver<ProviderCall>,
    server: JoinHandle<()>,
}

#[derive(Clone, Copy)]
enum ObserverReplies {
    Automatic,
    Scripted,
}

#[derive(Clone)]
struct ProviderState {
    calls: mpsc::Sender<ProviderCall>,
    observers: ObserverReplies,
    capture: Option<provider_capture::ProviderCapture>,
}

impl Provider {
    async fn start() -> Self {
        Self::start_with_observers(ObserverReplies::Automatic).await
    }

    async fn start_with_observers(observers: ObserverReplies) -> Self {
        let (tx, calls) = mpsc::channel(8);
        let app = Router::new()
            .route("/v1/chat/completions", post(captured_completion))
            .route("/v1/messages", post(captured_completion))
            .with_state(ProviderState {
                calls: tx,
                observers,
                capture: provider_capture::ProviderCapture::open(),
            });
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind scripted provider");
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve provider");
        });
        Self { url, calls, server }
    }

    async fn next(&mut self) -> ProviderCall {
        self.next_stream().await
    }

    async fn next_stream(&mut self) -> ProviderCall {
        let call = self.next_request().await;
        assert_eq!(
            call.body["stream"], true,
            "expected streaming request to {}",
            call.uri
        );
        call
    }

    async fn next_request(&mut self) -> ProviderCall {
        timeout(DEADLINE, self.calls.recv())
            .await
            .expect("daemon reached the scripted provider")
            .expect("provider is running")
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn completion(
    State((calls, observers)): State<(mpsc::Sender<ProviderCall>, ObserverReplies)>,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> FixtureResponse {
    captured_completion(
        State(ProviderState {
            calls,
            observers,
            capture: None,
        }),
        uri,
        headers,
        body,
    )
    .await
}

async fn captured_completion(
    state: State<ProviderState>,
    uri: Uri,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> FixtureResponse {
    match capture_request(state, uri, headers, bytes).await {
        // A shutdown can drop a held request before Hyper observes the disconnect.
        Ok(mut response) => response
            .recv()
            .await
            .unwrap_or_else(provider_settings::retry_now_response),
        Err(rejected) => rejected,
    }
}

// Failure fixtures record the request and return their own HTTP response immediately.
async fn capture_request(
    State(ProviderState {
        calls,
        observers,
        capture,
    }): State<ProviderState>,
    uri: Uri,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Result<mpsc::Receiver<FixtureResponse>, FixtureResponse> {
    // Parsing into Value alone can normalize key order and hide prompt-cache churn.
    #[derive(serde::Deserialize)]
    struct WireTools<'a> {
        #[serde(borrow)]
        tools: Option<&'a serde_json::value::RawValue>,
    }
    let wire: WireTools<'_> = serde_json::from_slice(&bytes).unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body["stream"], true,
        "expected streaming provider request to {uri}"
    );
    let bearer = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let rejected = bearer == Some(REJECTED_API_KEY)
        || headers
            .get("x-api-key")
            .is_some_and(|value| value == REJECTED_API_KEY);
    let (response, rx) = mpsc::channel(1);
    let call = ProviderCall {
        body,
        serialized_tools: wire
            .tools
            .map_or_else(String::new, |tools| tools.get().to_owned()),
        uri,
        headers,
        response,
    };
    if let Some(capture) = capture {
        capture.record(&call);
    }
    if matches!(observers, ObserverReplies::Automatic)
        && (call.is_observation() || call.is_reflection())
    {
        if !rejected {
            let summary = "Fixture summary of older Conversation messages.";
            if call.uri.path() == MESSAGES_PATH {
                call.messages_reply(summary).await;
            } else {
                call.text(summary).await;
            }
        }
    } else {
        calls.send(call).await.unwrap();
    }
    if rejected {
        let error = json!({
            "type": "error",
            "error": {"type": "authentication_error", "message": format!("invalid credential {REJECTED_API_KEY}")}
        });
        return Err((StatusCode::UNAUTHORIZED, Json(error)).into_response());
    }
    Ok(rx)
}

struct ReplyStream {
    response: Response,
    buffer: Vec<u8>,
    cursor: Option<i64>,
}

impl ReplyStream {
    fn new(response: Response) -> Self {
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        Self {
            response,
            buffer: Vec::new(),
            cursor: None,
        }
    }

    async fn next(&mut self) -> Option<(String, Value)> {
        loop {
            let (event, data) = self.next_frame().await?;
            if !matches!(event.as_str(), "activity_status" | "native_desktop_consent") {
                return Some((event, data));
            }
        }
    }

    async fn next_frame(&mut self) -> Option<(String, Value)> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|bytes| bytes == b"\n\n") {
                let frame: Vec<u8> = self.buffer.drain(..end + 2).collect();
                let frame = std::str::from_utf8(&frame).expect("SSE frame is UTF-8");
                if frame.starts_with(':') {
                    continue;
                }
                self.cursor = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("id: "))
                    .map(|id| id.parse().expect("SSE id is a numeric cursor"));
                let event = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("event: "))
                    .unwrap();
                let data = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .unwrap();
                let data = serde_json::from_str(data).expect("SSE data is JSON");
                assert!(
                    !matches!(
                        event,
                        "fragment" | "fragment_snapshot" | "fragment_discarded"
                    ),
                    "unexpected provisional event {event}"
                );
                if matches!(event, "activity_status" | "native_desktop_consent") {
                    assert_eq!(self.cursor, None, "live status has no SSE ID");
                }
                return Some((event.to_owned(), data));
            }
            let Some(chunk) = self.response.chunk().await.expect("read daemon SSE body") else {
                assert!(self.buffer.is_empty(), "incomplete SSE frame");
                return None;
            };
            self.buffer.extend_from_slice(&chunk);
            assert_secret_free(&self.buffer);
        }
    }

    async fn expect(&mut self, event: &str) -> Value {
        let (name, body) = self.next().await.expect("expected another reply event");
        assert_eq!(name, event);
        body
    }

    async fn until(&mut self, event: &str) -> Value {
        tokio::time::timeout(DEADLINE, async {
            loop {
                let (name, body) = self.next().await.expect("expected another reply event");
                if name == event {
                    return body;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {event}"))
    }
}

fn http_client() -> Client {
    let mut token =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {SETTINGS_TOKEN}")).unwrap();
    token.set_sensitive(true);
    http_client_builder()
        .default_headers(
            [
                (reqwest::header::AUTHORIZATION, token),
                (
                    reqwest::header::HeaderName::from_static(PROTOCOL_VERSION_HEADER),
                    protocol_version_header(),
                ),
            ]
            .into_iter()
            .collect(),
        )
        .build()
        .unwrap()
}

fn unauthenticated_client() -> Client {
    versioned_client(http_client_builder())
}

fn versioned_client(builder: reqwest::ClientBuilder) -> Client {
    builder
        .default_headers(
            [(
                reqwest::header::HeaderName::from_static(PROTOCOL_VERSION_HEADER),
                protocol_version_header(),
            )]
            .into_iter()
            .collect(),
        )
        .build()
        .unwrap()
}

fn protocol_version_header() -> reqwest::header::HeaderValue {
    reqwest::header::HeaderValue::from(PROTOCOL_VERSION)
}

fn http_client_builder() -> reqwest::ClientBuilder {
    Client::builder().no_proxy().timeout(DEADLINE)
}

fn bot_id(bot: &Value) -> &str {
    bot["id"].as_str().expect("Bot has a stable ID")
}

fn turn_id(frame: &Value) -> uuid::Uuid {
    serde_json::from_value(frame["turnId"].clone()).expect("reply frame has a Turn UUID")
}

fn committed_message(frame: &Value) -> Value {
    turn_id(frame);
    let mut message = frame.clone();
    message.as_object_mut().unwrap().remove("turnId");
    message
}

fn timeline_items(page: &Value) -> &[Value] {
    page["items"].as_array().expect("Timeline page items")
}

fn timeline_position(item: &Value) -> i64 {
    item["position"]
        .as_str()
        .expect("Timeline position is a string")
        .parse()
        .expect("Timeline position is numeric")
}

fn transcript(conversation: &Value) -> Vec<(&str, &str)> {
    conversation["messages"]
        .as_array()
        .expect("ordered Conversation messages")
        .iter()
        .map(|message| {
            (
                message["role"].as_str().unwrap(),
                message["text"].as_str().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn conversation_catch_up_separates_replayed_work_from_live_items() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Before subscription").await);
    let call = provider.next().await;
    call.text("Finished").await;
    reply.until("committed").await;
    let cursor = daemon.snapshot(&client, id).await["cursor"]
        .as_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    let subscribe = |after: i64| {
        client
            .get(format!("{}/bots/{id}/events", daemon.url))
            .bearer_auth(SETTINGS_TOKEN)
            .header("Last-Event-ID", after)
    };
    let mut events = ReplyStream::new(
        subscribe(0)
            .header("x-metheus-catch-up", "1")
            .send()
            .await
            .unwrap(),
    );
    tokio::time::timeout(DEADLINE, async {
        let mut replayed = Vec::new();
        loop {
            let (name, data) = events.next().await.unwrap();
            if name == "caught_up" {
                break;
            }
            if let Some(status) = data["work"]["status"].as_str() {
                replayed.push(status.to_owned());
            }
        }
        assert_eq!(replayed.first().unwrap(), "queued");
        assert_eq!(replayed.last().unwrap(), "completed");
        assert_eq!(events.cursor, None);
        let mut legacy = ReplyStream::new(
            subscribe(cursor)
                .header(
                    PROTOCOL_VERSION_HEADER,
                    metheus_protocol::MIN_CLIENT_PROTOCOL_VERSION,
                )
                .send()
                .await
                .unwrap(),
        );
        let _live = daemon.send(&client, id, "After subscription").await;
        for stream in [&mut events, &mut legacy] {
            assert_eq!(
                stream.expect("item").await["message"]["text"],
                "After subscription"
            );
            assert!(stream.cursor.unwrap() > cursor);
        }
    })
    .await
    .unwrap();
    daemon.stop().await;
}

#[tokio::test]
async fn recall_is_unavailable_without_model_artifacts_and_chat_still_commits() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let mut command = Daemon::command(
        &directory.path().join("daemon/.metheus/metheus.sqlite3"),
        &provider,
    );
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env(
            "METHEUS_AGENT_RECALL_MODEL_DIR",
            directory.path().join("missing-model"),
        );
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Say hello").await);
    let call = provider.next().await;
    call.assert_request(CHAT_PATH, MODEL, BOOTSTRAP_KEY);
    chat_reply(call, &mut stream, "Hello").await;

    let status = recall_status(&client, &daemon, "unavailable").await;
    assert_eq!(status["reason"], "model_missing");
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "What did we discuss?")
            .await,
    );
    let call = provider.next().await;
    let call = tool_discovery_search::load_native(&mut provider, call, "recall").await;
    call.tools(&[
        ("history", "recall", json!({"query":"greeting"})),
        ("lexical", "recall", json!({"query":"hello"})),
    ])
    .await;
    let call = provider.next().await;
    let messages = call.body["messages"].as_array().unwrap();
    let history_out: Value = serde_json::from_str(
        messages
            .iter()
            .find(|m| m["role"] == "tool" && m["tool_call_id"] == "history")
            .unwrap()["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(history_out["mode"], "lexical_only");
    assert!(
        history_out["note"]
            .as_str()
            .unwrap()
            .contains("Recall model is unavailable")
    );
    assert!(history_out["messages"].as_array().unwrap().is_empty());

    let lexical_out: Value = serde_json::from_str(
        messages
            .iter()
            .find(|m| m["role"] == "tool" && m["tool_call_id"] == "lexical")
            .unwrap()["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(lexical_out["mode"], "lexical_only");
    let first_id = lexical_out["messages"][0]["message_id"].as_i64().unwrap();
    call.tools(&[(
        "expand",
        "recall",
        json!({"message_id": first_id, "context_window": 1}),
    )])
    .await;
    let call = provider.next().await;
    let expand_out: Value =
        serde_json::from_str(call.last_message()["content"].as_str().unwrap()).unwrap();
    let expanded = expand_out["messages"].as_array().unwrap();
    assert_eq!(
        expanded.len(),
        2,
        "context_window expands adjacent turn: {expanded:?}"
    );
    assert!(expanded.iter().any(|m| m["text"] == "Say hello"));
    assert!(expanded.iter().any(|m| m["text"] == "Hello"));
    chat_reply(call, &mut stream, "We exchanged greetings.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn recall_rejects_a_corrupt_background_download_while_chat_commits() {
    use std::sync::Arc;
    use tokio::sync::Notify;

    let requested = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind the model fixture");
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let fixture = axum::Router::new().route(
        "/config.json",
        axum::routing::get({
            let requested = requested.clone();
            let release = release.clone();
            move || async move {
                requested.notify_one();
                release.notified().await;
                "invalid model configuration"
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, fixture).await });
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().expect("disposable daemon profile");
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_RECALL_DOWNLOAD", "1")
        .env("METHEUS_AGENT_RECALL_MODEL_SOURCE", endpoint);
    let daemon = Daemon::launch(command).await;
    timeout(DEADLINE, requested.notified())
        .await
        .expect("missing model triggered a background download");
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Say hello").await);
    chat_reply(provider.next().await, &mut stream, "Hello").await;
    release.notify_one();

    let status = recall_status(&client, &daemon, "unavailable").await;
    assert_eq!(status["reason"], "verification_failed");
    assert!(daemon_home(&db).join("cache").is_dir());
    assert!(!daemon_home(&db).join("cache/recall-model").exists());
    daemon.stop().await;
    server.abort();
}

#[tokio::test]
#[ignore = "requires the verified Recall model in METHEUS_AGENT_RECALL_TEST_MODEL_DIR"]
async fn recall_retries_preparation_after_restart_and_reuses_verified_cache_offline() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let model = std::env::var_os("METHEUS_AGENT_RECALL_TEST_MODEL_DIR")
        .map(PathBuf::from)
        .expect("provide the pinned Recall model directory");
    let corrupted = Arc::new(AtomicBool::new(true));
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind the model fixture");
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let fixture = axum::Router::new().route(
        "/{*asset}",
        axum::routing::get({
            let corrupted = corrupted.clone();
            move |axum::extract::Path(asset): axum::extract::Path<String>| async move {
                if corrupted.load(Ordering::Relaxed) {
                    return Ok(b"invalid model configuration".to_vec());
                }
                if !include_str!("../../../crates/daemon-core/recall-model.sha256")
                    .lines()
                    .any(|line| line.split_once("  ").is_some_and(|(_, file)| file == asset))
                {
                    return Err(StatusCode::NOT_FOUND);
                }
                tokio::fs::read(model.join(asset))
                    .await
                    .map_err(|_| StatusCode::NOT_FOUND)
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, fixture).await });
    let provider = Provider::start().await;
    let directory = tempfile::tempdir().expect("disposable daemon profile");
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let command = || {
        let mut command = Daemon::command(&db, &provider);
        command
            .env("METHEUS_AGENT_RECALL_DOWNLOAD", "1")
            .env("METHEUS_AGENT_RECALL_MODEL_SOURCE", &endpoint);
        command
    };
    let client = http_client();
    let daemon = Daemon::launch(command()).await;
    let first = recall_status(&client, &daemon, "unavailable").await;
    assert_eq!(first["reason"], "verification_failed");
    let bot = daemon.create(&client).await;
    daemon.stop().await;

    corrupted.store(false, Ordering::Relaxed);
    let daemon = Daemon::launch(command()).await;
    recall_status(&client, &daemon, "ready").await;
    assert_eq!(daemon.read(&client, bot_id(&bot)).await["bot"], bot);
    daemon.stop().await;

    server.abort();
    let daemon = Daemon::launch(command()).await;
    recall_status(&client, &daemon, "ready").await;
    daemon.stop().await;
}

async fn recall_status(client: &Client, daemon: &Daemon, expected: &str) -> Value {
    timeout(DEADLINE, async {
        loop {
            let status: Value = client
                .get(format!("{}/recall/status", daemon.url))
                .send()
                .await
                .expect("request Recall availability")
                .error_for_status()
                .expect("Recall availability is reported independently of chat")
                .json()
                .await
                .expect("read Recall status");
            if status["status"] != "loading" {
                assert_eq!(status["status"], expected, "Recall status: {status}");
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("Recall finished loading before the deadline")
}

#[tokio::test]
#[ignore = "requires the verified Recall model in METHEUS_AGENT_RECALL_TEST_MODEL_DIR"]
async fn recall_returns_original_messages_from_the_calling_bot_after_restart() {
    let model_dir = std::env::var_os("METHEUS_AGENT_RECALL_TEST_MODEL_DIR")
        .expect("provide the pinned Recall model directory");
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let other = daemon.create(&client).await;
    let fixture: Value = serde_json::from_str(include_str!("fixtures/recall.json")).unwrap();
    let messages = fixture["messages"].as_array().unwrap();
    let original = messages[0].as_str().unwrap();
    let exact = format!(
        "{}\n{}",
        "植物研究のメモ。\n".repeat(70),
        messages[4].as_str().unwrap()
    );
    let mixed = messages[10].as_str().unwrap();
    let token = host_tools::pair(&daemon, &client, "Recall").await;
    let private = "Confidential amount 3281";
    let file = attachments::stage(&daemon, &client, bot, &token, "bill.txt", private).await;
    for (owner, text) in [
        (bot, original),
        (bot, messages[15].as_str().unwrap()),
        (bot, &exact),
        (bot, messages[8].as_str().unwrap()),
        (bot, mixed),
        (bot_id(&other), original),
        (bot_id(&other), messages[4].as_str().unwrap()),
    ] {
        let response = if owner == bot && (text == original || text == exact) {
            attachments::send(
                &daemon,
                &client,
                bot,
                json!({"text":text,"attachments":[file]}),
            )
            .await
        } else {
            daemon.send(&client, owner, text).await
        };
        let mut reply = ReplyStream::new(response);
        chat_reply(provider.next().await, &mut reply, "Recorded").await;
    }
    let history = daemon.read(&client, bot).await;
    daemon.stop().await;

    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_RECALL_MODEL_DIR", model_dir);
    let daemon = Daemon::launch(command).await;
    recall_status(&client, &daemon, "ready").await;
    let query = fixture["queries"][1]["text"].as_str().unwrap();
    let mut reply = ReplyStream::new(daemon.send(&client, bot, query).await);
    let call = provider.next().await;
    let call = tool_discovery_search::load_native(&mut provider, call, "recall").await;
    let cases = [
        ("call_recall", query, &history["messages"][0], original),
        (
            "call_exact",
            fixture["queries"][8]["text"].as_str().unwrap(),
            &history["messages"][4],
            messages[4].as_str().unwrap(),
        ),
        (
            "call_mixed",
            fixture["queries"][12]["text"].as_str().unwrap(),
            &history["messages"][8],
            mixed,
        ),
    ];
    let tool_calls: Vec<_> = cases
        .iter()
        .map(|(id, query, ..)| (*id, "recall", json!({"query":query})))
        .collect();
    call.tools(&tool_calls).await;
    let continuation = provider.next().await;
    let mut document_id = None;
    for (id, lookup, source, expected_text) in cases {
        let result = continuation.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
            .expect("each Recall output reached the same Turn");
        let result: Value = serde_json::from_str(result["content"].as_str().unwrap())
            .expect("Recall output is JSON");
        assert_eq!(result["historical"], true);
        let hits = result["messages"]
            .as_array()
            .expect("Recall returns a message list");
        let first = hits.first().expect("the original message was found");
        assert_eq!(
            first["message_id"], source["id"],
            "expected first hit for {lookup}: {hits:?}"
        );
        assert_eq!(first["role"], "user");
        assert!(!result.to_string().contains(private));
        if id == "call_mixed" {
            assert!(first.get("attachments").is_none());
        } else {
            let linked = &first["attachments"][0]["id"];
            assert!(linked.is_string());
            assert_ne!(linked, &file["id"]);
            let expected = document_id.get_or_insert_with(|| linked.clone());
            assert_eq!(
                first["attachments"],
                json!([{"id": expected, "title":"bill.txt", "kind":"file"}])
            );
        }
        assert!(hits.iter().all(|hit| hit["bot_id"] == bot));
        assert!(hits.iter().all(|hit| hit["text"] != query));
        let start = first["start_byte"].as_u64().unwrap() as usize;
        let end = first["end_byte"].as_u64().unwrap() as usize;
        let original = source["text"].as_str().unwrap();
        assert_eq!(first["text"], &original[start..end]);
        assert!(original[start..end].contains(expected_text));
        if id == "call_exact" {
            assert!(
                start > 0,
                "Recall found an identifier later in a long message"
            );
        }
    }
    chat_reply(continuation, &mut reply, "The bill was due June 14").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_bot_commits_whole_replies_and_keeps_one_conversation_across_restart() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    provision_settings(&db);
    let daemon = Daemon::launch({
        let mut command = settings_command(&db, &provider);
        command
            .env("METHEUS_AGENT_MODEL", MODEL)
            .env("OPENAI_API_KEY", BOOTSTRAP_KEY);
        command
    })
    .await;
    let bootstrap = json!({
        "active": {"provider": "openai", "model": MODEL, "source": "environment"},
        "storedCredentials": {"openai": false, "anthropic": false},
        "writable": true
    });
    assert_eq!(settings(&client, &daemon).await, bootstrap);
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    assert_eq!(bot["name"], "Lumen");
    assert_eq!(
        daemon.snapshot(&client, id).await,
        json!({
            "bot": bot, "items": [], "hasEarlier": false, "unsettled": [], "work": [],
            "provisional": [], "activityStatus": null, "nativeDesktopConsentPending": false,
            "cursor": "0",
        })
    );

    let mut stream = ReplyStream::new(daemon.send(&client, id, "Remember amber.").await);
    let call = provider.next().await;
    call.assert_request(CHAT_PATH, MODEL, BOOTSTRAP_KEY);
    call.assert_messages(&[("user", "Remember amber.")]);
    call.text("Got it: amber.").await;
    let committed = stream.expect("committed").await;
    assert_eq!(committed["text"], "Got it: amber.");
    assert!(stream.next().await.is_none());
    let history = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&history),
        [("user", "Remember amber."), ("assistant", "Got it: amber.")]
    );
    assert_eq!(history["messages"][1], committed_message(&committed));

    let mut stream = ReplyStream::new(daemon.send(&client, id, "Which color?").await);
    let call = provider.next().await;
    call.assert_messages(&[
        ("user", "Remember amber."),
        ("assistant", "Got it: amber."),
        ("user", "Which color?"),
    ]);
    call.text("Amber.").await;
    assert_eq!(stream.expect("committed").await["text"], "Amber.");
    let history = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&history),
        [
            ("user", "Remember amber."),
            ("assistant", "Got it: amber."),
            ("user", "Which color?"),
            ("assistant", "Amber."),
        ]
    );
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(daemon.read(&client, id).await, history);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Use it in a sentence.").await);
    let call = provider.next().await;
    call.assert_messages(&[
        ("user", "Remember amber."),
        ("assistant", "Got it: amber."),
        ("user", "Which color?"),
        ("assistant", "Amber."),
        ("user", "Use it in a sentence."),
    ]);
    call.text("The lamp glowed amber.").await;
    assert_eq!(
        stream.expect("committed").await["text"],
        "The lamp glowed amber."
    );
}

#[tokio::test]
async fn a_disconnected_stream_keeps_its_turn_and_accepts_an_overlap() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let stream = ReplyStream::new(daemon.send(&client, id, "Keep working.").await);
    let call = provider.next().await;
    drop(stream);

    let mut later = ReplyStream::new(daemon.send(&client, id, "One more thought.").await);
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [("user", "Keep working."), ("user", "One more thought.")]
    );

    let snapshot = daemon.snapshot(&client, id).await;
    let before = snapshot["cursor"].as_str().unwrap().parse().unwrap();
    let mut resumed = daemon.events(&client, id, before).await;
    assert_eq!(snapshot["provisional"], json!([]));
    call.text("Superseded reply").await;
    let call = provider.next().await;
    assert_eq!(call.last_message()["content"], "One more thought.");
    call.text("I read your messages.").await;
    let committed = later.expect("committed").await;
    assert_eq!(resumed.expect_reply("committed").await, committed);
    assert_eq!(resumed.cursor, later.cursor);
    assert!(later.next().await.is_none());
    let history = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&history),
        [
            ("user", "Keep working."),
            ("user", "One more thought."),
            ("assistant", "I read your messages.")
        ]
    );
    assert_eq!(history["messages"][2], committed_message(&committed));
    daemon.stop().await;
}

#[tokio::test]
async fn independent_subagents_report_to_the_same_conversation_after_a_new_request() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    provision_settings(&db);
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": MODEL, "apiKey": OPENAI_KEY}),
        StatusCode::OK,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let other_bot = daemon.create(&client).await;
    use activity_status::status_frame;
    let mut live = daemon.events(&client, id, 0).await;
    assert!(status_frame(&mut live).await.is_null());
    let mut started = ReplyStream::new(daemon.send(&client, id, "Check both tiles.").await);
    let call = provider.next().await;
    call.tools(&[
        (
            "t1",
            "task",
            json!({"description": "Check first tile", "prompt": "Inspect tile A.", "purpose":"Comparing tile colors"}),
        ),
        (
            "t2",
            "task",
            json!({"description": "Check second tile", "prompt": "Inspect tile B."}),
        ),
    ])
    .await;

    let (mut root, mut first, mut second) = (None, None, None);
    for _ in 0..3 {
        let call = provider.next().await;
        let last = call.last_message();
        let slot = if last["role"] == "tool" {
            &mut root
        } else if last.to_string().contains("Inspect tile A.") {
            &mut first
        } else {
            assert!(last.to_string().contains("Inspect tile B."), "{last}");
            &mut second
        };
        assert!(slot.replace(call).is_none(), "duplicate scripted call");
    }

    let thinking = status_frame(&mut live).await;
    assert_eq!(thinking["kind"], "thinking");
    assert_eq!(status_frame(&mut live).await["kind"], "delegating");
    // The optional phrase can resolve before the next model call starts.
    let mut next = status_frame(&mut live).await;
    if next["text"] == "Comparing tile colors" {
        next = status_frame(&mut live).await;
    }
    assert_eq!(next, thinking);
    // Each operation blocks in Rig's wait tool. The fixture holds the separate
    // reader's output until after the unrelated request has completed.
    let mut readers = Vec::new();
    for (child, tile) in [(first.unwrap(), "A"), (second.unwrap(), "B")] {
        assert!(
            !child
                .last_message()
                .to_string()
                .contains("Comparing tile colors")
        );
        let prompt = format!("Read swatch {tile}.");
        child
            .tools(&[(
                "read",
                "task",
                json!({"description": "Read swatch", "prompt": prompt}),
            )])
            .await;
        let one = provider.next().await;
        let two = provider.next().await;
        let (continued, reader) = if one.last_message()["role"] == "tool" {
            (one, two)
        } else {
            (two, one)
        };
        assert!(reader.last_message().to_string().contains(&prompt));
        let args = json!({"agent": continued.started_agent()});
        continued.tools(&[("hold", "wait", args)]).await;
        readers.push(reader);
    }
    chat_reply(root.unwrap(), &mut started, "Both checks are underway.").await;
    assert!(started.next().await.is_none());

    assert_eq!(
        daemon.snapshot(&client, id).await["activityStep"]["turnId"],
        thinking["turnId"]
    );
    let mut unrelated = ReplyStream::new(daemon.send(&client, id, "What is 3 times 4?").await);
    // No nested task, wait or child model start changed the root's status.
    assert_eq!(
        status_frame(&mut live).await,
        json!({"turnId":thinking["turnId"],"text":null})
    );
    let replacement = status_frame(&mut live).await;
    assert_eq!(replacement["kind"], "thinking");
    assert_ne!(replacement["turnId"], thinking["turnId"]);
    let call = provider.next().await;
    assert_eq!(call.last_message()["content"], "What is 3 times 4?");
    chat_reply(call, &mut unrelated, "12").await;
    assert!(unrelated.next().await.is_none());
    let denied = put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": "new-model"}),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(denied["code"], "provider_switch_confirmation_required");
    assert_eq!(settings(&client, &daemon).await["active"]["model"], MODEL);

    let mut previous = replacement;
    for (reader, (result, report, reply)) in readers.into_iter().zip([
        (
            "swatch-green",
            "Tile A is green.",
            "The first tile is green.",
        ),
        (
            "swatch-violet",
            "Tile B is violet.",
            "Tile A is green and tile B is violet.",
        ),
    ]) {
        reader.text(result).await;
        let child = provider.next().await;
        assert!(child.last_message().to_string().contains(result));
        child.text(report).await;
        let root = provider.next().await;
        assert!(root.last_message().to_string().contains(report));
        // The provider can receive the call before the Started observer publishes
        // its status. A settled turn can also clear before the next report starts.
        let mut resumed = status_frame(&mut live).await;
        if resumed == json!({"turnId": previous["turnId"], "text": null}) {
            resumed = status_frame(&mut live).await;
        }
        assert_eq!(resumed["kind"], "thinking");
        assert_eq!(
            daemon.snapshot(&client, id).await["activityStep"],
            json!({"turnId": resumed["turnId"], "kind": "thinking"})
        );
        previous = resumed;
        if result == "swatch-violet" {
            assert!(
                root.body["messages"]
                    .to_string()
                    .contains("Tile A is green.")
            );
        }
        root.text(reply).await;
    }

    let history = timeout(DEADLINE, async {
        loop {
            let conversation = daemon.read(&client, id).await;
            if conversation["messages"].as_array().unwrap().len() >= 6 {
                break conversation;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both detached reports reached the original Conversation");
    assert_eq!(history["bot"], bot);
    assert_eq!(
        transcript(&history),
        [
            ("user", "Check both tiles."),
            ("assistant", "Both checks are underway."),
            ("user", "What is 3 times 4?"),
            ("assistant", "12"),
            ("assistant", "The first tile is green."),
            ("assistant", "Tile A is green and tile B is violet.")
        ]
    );
    assert_eq!(
        daemon.read(&client, bot_id(&other_bot)).await["messages"],
        json!([])
    );
    daemon.stop().await;
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "What did the readers report?")
            .await,
    );
    let chat = provider.next().await;
    let sent = chat.body["messages"].to_string();
    assert_eq!(sent.matches("Tile A is green.").count(), 1);
    assert_eq!(sent.matches("Tile B is violet.").count(), 1);
    chat_reply(chat, &mut stream, "Both reports are available.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn committed_replies_match_all_history_views_and_empty_replies_are_dropped() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);

    let mut empty = ReplyStream::new(daemon.send(&client, id, "Say nothing.").await);
    let call = provider.next().await;
    call.text(" ").await;
    let error = empty.expect("error").await;
    assert_eq!(error["code"], "turn_empty_model_reply");
    assert!(empty.next().await.is_none());

    let mut live = daemon.events(&client, id, 0).await;
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Say hello.").await);
    let call = provider.next().await;
    let mid_reply = daemon.snapshot(&client, id).await;
    assert_eq!(mid_reply["provisional"], json!([]));
    assert!(
        !timeline_items(&mid_reply)
            .iter()
            .any(|item| item["message"]["role"] == "assistant")
    );

    let mut joined = daemon
        .events(
            &client,
            id,
            mid_reply["cursor"].as_str().unwrap().parse().unwrap(),
        )
        .await;
    call.text("Hello.").await;
    let committed = reply.expect("committed").await;
    assert_eq!(committed["text"], "Hello.");
    assert_eq!(live.until("committed").await, committed);
    assert_eq!(joined.until("committed").await, committed);

    let snapshot = daemon.snapshot(&client, id).await;
    assert_eq!(snapshot["provisional"], json!([]));
    let items = timeline_items(&snapshot);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["message"]["text"], "Say nothing.");
    assert_eq!(items[1]["message"]["text"], "Say hello.");
    assert_eq!(items[2]["message"], committed_message(&committed));

    let mut bot_events = daemon.events(&client, id, 0).await;
    let cursor = snapshot["cursor"].as_str().unwrap().parse().unwrap();
    let replay = replay_without_fragments(&mut bot_events, cursor).await;
    assert_eq!(replay, [committed]);
    daemon.stop().await;
}

async fn replay_without_fragments(stream: &mut ReplyStream, through: i64) -> Vec<Value> {
    let mut replies = Vec::new();
    loop {
        let (name, data) = stream.next().await.expect("expected a replayed event");
        assert!(
            !matches!(name.as_str(), "fragment" | "delta"),
            "replayed {name}: {data}"
        );
        if name == "committed" {
            replies.push(data);
        }
        if stream.cursor == Some(through) {
            return replies;
        }
    }
}

#[tokio::test]
async fn repeating_a_message_request_id_admits_one_message_and_one_work_record() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let text = "Record today's sample.";
    let body = json!({"text": text, "requestId": uuid::Uuid::new_v4()});
    let send = || {
        client
            .post(format!("{}/bots/{id}/messages", daemon.url))
            .json(&body)
            .send()
    };
    let first = send().await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let call = provider.next().await;
    call.assert_messages(&[("user", text)]);
    drop(first);

    let mut repeat = ReplyStream::new(send().await.unwrap());
    let receipt = repeat.expect("message").await;
    assert!(
        repeat.next().await.is_none(),
        "repeat returns only the original receipt"
    );
    let in_progress = daemon.snapshot(&client, id).await;
    let [item] = timeline_items(&in_progress) else {
        panic!("expected one Timeline item: {in_progress}")
    };
    assert_eq!(item["message"], receipt);
    assert_eq!(receipt["text"], text);
    assert_eq!(receipt["role"], "user");
    assert_eq!(in_progress["work"], json!([item["work"]]));
    assert_eq!(item["work"]["messageId"], receipt["id"]);
    assert_eq!(item["work"]["status"], "running");

    let cursor = in_progress["cursor"].as_str().unwrap().parse().unwrap();
    let mut events = daemon.events(&client, id, cursor).await;
    call.text("Recorded.").await;
    assert_eq!(events.until("committed").await["text"], "Recorded.");
    let completed = daemon.snapshot(&client, id).await;
    assert_eq!(completed["work"], json!([]));
    assert_eq!(timeline_items(&completed).len(), 2);
    assert_eq!(completed["items"][0]["message"], receipt);
    assert_eq!(completed["items"][0]["work"]["status"], "completed");
    daemon.stop().await;
}

#[tokio::test]
async fn an_interrupted_response_neither_publishes_text_nor_executes_a_tool() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let (daemon, workspace) = host_tools::start(directory.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Write a note.").await);
    let call = provider.next().await;
    let original = call.body.clone();
    let partial = json!({
        "id":"chatcmpl-interrupted", "object":"chat.completion.chunk", "created":1, "model":MODEL,
        "choices":[{"index":0, "finish_reason":null, "delta":{
            "role":"assistant", "content":"Unaccepted draft", "tool_calls":[{
                "index":0, "id":"partial", "type":"function", "function":{"name":"write",
                "arguments":json!({"target":"host", "path":"note.txt", "content":"unaccepted"}).to_string()}
            }]
        }}]
    });
    call.frames(vec![partial]).await;
    let retry = provider.next().await;
    assert_eq!(retry.body, original);
    retry
        .chat(
            json!({"role":"assistant", "content":"Accepted result"}),
            "length",
        )
        .await;
    assert_eq!(reply.expect("committed").await["text"], "Accepted result");
    assert!(reply.next().await.is_none());
    assert!(!workspace.join("note.txt").exists());
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [("user", "Write a note."), ("assistant", "Accepted result")]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn an_unavailable_provider_keeps_the_same_reason_live_and_in_history() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Say hello.").await);
    // A clean SSE EOF without a finish reason must spend exactly two automatic retries.
    for _ in 0..3 {
        let partial =
            json!({"choices":[{"index":0, "delta":{"content":"draft"}, "finish_reason":null}]});
        provider.next().await.frames(vec![partial]).await;
    }

    let mut problem = stream.expect("error").await;
    problem.as_object_mut().unwrap().remove("turnId");
    assert!(
        problem
            .as_object_mut()
            .unwrap()
            .remove("messageId")
            .is_some()
    );
    assert_eq!(problem["code"], "turn_provider_unavailable");
    assert!(problem.get("field").is_none());
    assert!(problem.get("output").is_none());
    assert!(stream.next().await.is_none());

    daemon.stop().await;
    let daemon = Daemon::start(&db, &provider).await;
    let snapshot = daemon.snapshot(&client, id).await;
    let [failed] = timeline_items(&snapshot) else {
        panic!("expected only the failed Turn's user message");
    };
    assert_eq!(failed["message"]["text"], "Say hello.");
    assert_eq!(failed["work"]["status"], "failed");
    assert_eq!(failed["work"]["problem"], problem);

    let mut stream = ReplyStream::new(daemon.send(&client, id, "Say goodbye.").await);
    let call = provider.next().await;
    call.text("Goodbye.").await;
    assert_eq!(stream.expect("committed").await["text"], "Goodbye.");

    let latest = daemon.snapshot(&client, id).await;
    let before = timeline_position(&timeline_items(&latest)[1]);
    let older: Value = client
        .get(format!(
            "{}/bots/{id}/timeline?before={before}&limit=1",
            daemon.url
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(timeline_items(&older), std::slice::from_ref(failed));
    daemon.stop().await;
}

#[tokio::test]
async fn a_failed_settlement_reaches_the_live_conversation_subscriber() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&path, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut subscriber = daemon.events(&client, id, 0).await;
    let mut submission = ReplyStream::new(daemon.send(&client, id, "Say hello.").await);
    let call = provider.next().await;
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_settlement BEFORE UPDATE ON conversation_work
         WHEN NEW.status IN ('completed', 'failed')
         BEGIN SELECT RAISE(ABORT, 'fixture refuses settlement'); END;",
        )
        .unwrap();
    call.text("Hello.").await;
    let error = submission.until("error").await;
    assert_eq!(error["code"], "turn_result_unsaved");
    assert_eq!(subscriber.until("error").await, error);
    assert_eq!(
        subscriber.cursor, None,
        "an unsaved error has no durable cursor"
    );
    assert!(
        daemon.snapshot(&client, id).await["provisional"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn conversation_history_preserves_saved_text_and_errors_on_startup() {
    let provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    provision_settings(&path);
    let bot = uuid::Uuid::new_v4();
    let text = "An older message with its original wording.";
    let problem = json!({"code": "turn_failed", "message": "Original failure explanation", "turnId": uuid::Uuid::new_v4()});
    {
        std::fs::File::create(&path).unwrap();
        let db = metheus_daemon_core::store::schema::open(&path).unwrap();
        db.execute(
            "INSERT INTO bots (id, name) VALUES (?1, 'Lumen')",
            [bot.as_bytes()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO messages (id, bot_id, role, text, created_at) VALUES (1, ?1, 0, ?2, 1704110400000)",
            rusqlite::params![bot.as_bytes(), text],
        )
        .unwrap();
        db.execute(
            "INSERT INTO conversation_work (message_id, status) VALUES (1, 'failed')",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO conversation_timeline (bot_id, kind, message_id, settled) VALUES (?1, 'message', 1, 1)", [bot.as_bytes()]).unwrap();
        db.execute(
            "INSERT INTO conversation_events (bot_id, name, data) VALUES (?1, 'error', ?2)",
            rusqlite::params![bot.as_bytes(), problem.to_string()],
        )
        .unwrap();
    }
    let client = http_client();
    let daemon = Daemon::start(&path, &provider).await;
    let id = bot.to_string();
    let snapshot = daemon.snapshot(&client, &id).await;
    let [item] = timeline_items(&snapshot) else {
        panic!("expected the original timeline item")
    };
    assert_eq!(item["message"]["text"], text);
    assert_eq!(item["work"], json!({"messageId": 1, "status": "failed"}));
    assert_eq!(
        daemon.events(&client, &id, 0).await.expect("error").await,
        problem
    );
    daemon.stop().await;
}

const SETTINGS_TOKEN: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
const VAULT_FIXTURE_KEY: &[u8; 32] = b"fixture-external-vault-key-bytes";
const VAULT_FIXTURE_CONFIG: &str =
    "vault_key_file = '$CREDENTIALS_DIRECTORY/metheus-vault-test.key'\n";
const BOOTSTRAP_KEY: &str = "fixture-openai-bootstrap-credential";
const OPENAI_KEY: &str = "fixture-openai-initial-credential";
const REPLACEMENT_KEY: &str = "fixture-openai-replacement-credential";
const ANTHROPIC_KEY: &str = "fixture-anthropic-credential";
const INFERENCE_ERROR_BODY: &str = "fixture raw upstream inference error";
const REJECTED_API_KEY: &str = "fixture-upstream-rejected-credential";
const ROLLBACK_KEY: &str = "fixture-rollback-credential";
const CHAT_PATH: &str = "/v1/chat/completions";
const MESSAGES_PATH: &str = "/v1/messages";
const MESSAGES_MODEL: &str = "gateway/messages-model";

fn assert_secret_free(bytes: &[u8]) {
    for key in [
        SETTINGS_TOKEN,
        BOOTSTRAP_KEY,
        OPENAI_KEY,
        REPLACEMENT_KEY,
        ANTHROPIC_KEY,
        REJECTED_API_KEY,
        ROLLBACK_KEY,
        INFERENCE_ERROR_BODY,
        "deskcheck-secret-", // Synthetic CLI credentials from deploy/agent-daemon/test_cli.py.
    ]
    .into_iter()
    .chain(vault_settings::SECRETS.iter().copied())
    .chain(credential_requests::SECRETS.iter().copied())
    {
        assert!(
            !bytes
                .windows(key.len())
                .any(|window| window == key.as_bytes()),
            "daemon leaked a fixture credential or upstream diagnostic"
        );
    }
    assert!(
        !bytes
            .windows(VAULT_FIXTURE_KEY.len())
            .any(|window| window == VAULT_FIXTURE_KEY)
    );
    vault_http::assert_no_echoes(bytes);
}

fn daemon_home(db: &Path) -> &Path {
    let home = db.parent().expect("database belongs to a Daemon Home");
    assert_eq!(home.file_name().unwrap(), ".metheus");
    home
}

fn provision_settings(db: &Path) {
    let home = daemon_home(db);
    assert!(home.is_absolute(), "fixtures use an absolute Daemon Home");
    std::fs::create_dir_all(home).unwrap();
    let config = home.join("config.toml");
    if !config.exists() {
        let profile = home.parent().unwrap();
        std::fs::write(profile.join("metheus-vault-test.key"), VAULT_FIXTURE_KEY).unwrap();
        // Keep the shared Conversation fixture and reply baseline independent of host tools.
        std::fs::write(
            config,
            format!("listen_port = 0\nhost_tools_enabled = false\n{VAULT_FIXTURE_CONFIG}"),
        )
        .unwrap();
    }
    let token = home.join("settings-token");
    if !token.exists() {
        std::fs::write(token, SETTINGS_TOKEN).unwrap();
    }
}

fn settings_command(db: &Path, provider: &Provider) -> Command {
    let mut command = Daemon::command(db, provider);
    command.env("RUST_LOG", "trace");
    command
}

async fn settings_json(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = response.bytes().await.unwrap();
    assert_secret_free(&bytes);
    serde_json::from_slice(&bytes).unwrap()
}

async fn settings(client: &Client, daemon: &Daemon) -> Value {
    let response = client
        .get(format!("{}/settings", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap();
    settings_json(response, StatusCode::OK).await
}

async fn put_settings(client: &Client, daemon: &Daemon, input: Value, status: StatusCode) -> Value {
    let response = client
        .put(format!("{}/settings", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&input)
        .send()
        .await
        .unwrap();
    settings_json(response, status).await
}

fn assert_host_time(
    value: &str,
    earliest: chrono::DateTime<chrono::Utc>,
    latest: chrono::DateTime<chrono::Utc>,
) {
    let time = chrono::DateTime::parse_from_rfc3339(value).unwrap();
    assert_eq!(time.offset(), time.with_timezone(&chrono::Local).offset());
    assert!(
        (earliest.timestamp_millis()..=latest.timestamp_millis())
            .contains(&time.timestamp_millis()),
        "unexpected time {value}"
    );
}

async fn chat_reply(call: ProviderCall, stream: &mut ReplyStream, reply: &str) {
    call.text(reply).await;

    assert_eq!(stream.expect("committed").await["text"], reply);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn settings_select_rotate_switch_and_restore_provider_credentials() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("settings/.metheus/metheus.sqlite3");
    provision_settings(&db);
    let client = http_client();
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let url = format!("{}/settings", daemon.url);
    let unauthorized_read = client
        .get(&url)
        .bearer_auth("wrong-token")
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized_read.headers()["www-authenticate"], "Bearer");
    assert_eq!(
        settings_json(unauthorized_read, StatusCode::UNAUTHORIZED).await["code"],
        "device_pairing_required"
    );
    let unauthorized_write = unauthenticated_client()
        .put(&url)
        .header("content-type", "application/json")
        .body(format!("{{\"apiKey\":\"{OPENAI_KEY}\","))
        .send()
        .await
        .unwrap();
    settings_json(unauthorized_write, StatusCode::UNAUTHORIZED).await;
    assert_eq!(
        settings(&client, &daemon).await,
        json!({
            "active": null, "storedCredentials": {"openai": false, "anthropic": false}, "writable": true
        })
    );

    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let response = daemon.send(&client, id, "Before setup.").await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.json::<Value>().await.unwrap()["code"],
        "provider_unconfigured"
    );
    assert!(transcript(&daemon.read(&client, id).await).is_empty());
    let configured = put_settings(
        &client,
        &daemon,
        json!({
            "provider": "openai", "model": MODEL, "apiKey": OPENAI_KEY
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        configured,
        json!({
            "active": {"provider": "openai", "model": MODEL, "source": "saved"},
            "storedCredentials": {"openai": true, "anthropic": false}, "writable": true
        })
    );

    for invalid in [
        json!({"provider": "openai", "model": " \n", "apiKey": ROLLBACK_KEY}),
        json!({"provider": "openai", "model": "other-model", "apiKey": "invalid\nheader"}),
        json!({"provider": "openai", "model": "other-model", "apiKey": null}),
        json!({"provider": "openai", "model": "other-model", "apiKey": ROLLBACK_KEY, "baseUrl": "http://elsewhere.invalid"}),
        json!({"provider": ROLLBACK_KEY, "model": "other-model", "apiKey": REPLACEMENT_KEY}),
        json!({"provider": "anthropic", "model": MESSAGES_MODEL}),
    ] {
        let response = client
            .put(&url)
            .bearer_auth(SETTINGS_TOKEN)
            .json(&invalid)
            .send()
            .await
            .unwrap();
        let status = response.status();
        assert!(matches!(
            status,
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
        ));
        settings_json(response, status).await;
        assert_eq!(settings(&client, &daemon).await, configured);
    }

    let mut first = ReplyStream::new(daemon.send(&client, id, "Remember amber.").await);
    let first_call = provider.next().await;
    first_call.assert_request(CHAT_PATH, MODEL, OPENAI_KEY);
    first_call.assert_messages(&[("user", "Remember amber.")]);
    put_settings(
        &client,
        &daemon,
        json!({
            "provider": "openai", "model": MODEL, "apiKey": REPLACEMENT_KEY
        }),
        StatusCode::OK,
    )
    .await;
    let rotated_bot = daemon.create(&client).await;
    let mut rotated = ReplyStream::new(
        daemon
            .send(&client, bot_id(&rotated_bot), "Say hello.")
            .await,
    );
    let rotated_call = provider.next().await;
    rotated_call.assert_request(CHAT_PATH, MODEL, REPLACEMENT_KEY);
    chat_reply(rotated_call, &mut rotated, "Hello.").await;
    chat_reply(first_call, &mut first, "Amber remembered.").await;

    let switched = put_settings(
        &client,
        &daemon,
        json!({
            "provider": "anthropic", "model": MESSAGES_MODEL, "apiKey": ANTHROPIC_KEY
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        switched["storedCredentials"],
        json!({"openai": true, "anthropic": true})
    );
    let mut messages = ReplyStream::new(daemon.send(&client, id, "Which color?").await);
    let call = provider.next().await;
    call.assert_request(MESSAGES_PATH, MESSAGES_MODEL, ANTHROPIC_KEY);
    assert!(
        call.body["max_tokens"]
            .as_u64()
            .is_some_and(|tokens| tokens > 0)
    );
    assert_eq!(
        call.body["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "Remember amber."}]},
            {"role": "assistant", "content": [{"type": "text", "text": "Amber remembered."}]},
            {"role": "user", "content": [{"type": "text", "text": "Which color?"}]}
        ])
    );
    call.messages_reply("Amber.").await;

    assert_eq!(messages.expect("committed").await["text"], "Amber.");
    let history = daemon.read(&client, id).await;
    daemon.stop().await;
    let database = std::fs::read(&db).unwrap();
    for key in [REPLACEMENT_KEY, ANTHROPIC_KEY] {
        assert!(
            database
                .windows(key.len())
                .any(|bytes| bytes == key.as_bytes())
        );
    }

    let mut command = settings_command(&db, &provider);
    command
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", "bootstrap-model");
    let daemon = Daemon::launch(command).await;
    assert_eq!(settings(&client, &daemon).await, switched);
    assert_eq!(daemon.read(&client, id).await, history);
    let mut resumed = ReplyStream::new(daemon.send(&client, id, "Say it again.").await);
    let call = provider.next().await;
    call.assert_request(MESSAGES_PATH, MESSAGES_MODEL, ANTHROPIC_KEY);
    call.messages_reply("Amber again.").await;

    assert_eq!(resumed.expect("committed").await["text"], "Amber again.");

    let restored = put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": "second-chat-model"}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        restored["active"],
        json!({"provider": "openai", "model": "second-chat-model", "source": "saved"})
    );
    let mut chat = ReplyStream::new(daemon.send(&client, id, "Say goodbye.").await);
    let call = provider.next().await;
    call.assert_request(CHAT_PATH, "second-chat-model", REPLACEMENT_KEY);
    chat_reply(call, &mut chat, "Goodbye.").await;

    for (provider_name, path, model) in [
        ("openai", CHAT_PATH, MODEL),
        ("anthropic", MESSAGES_PATH, MESSAGES_MODEL),
    ] {
        put_settings(
            &client,
            &daemon,
            json!({"provider": provider_name, "model": model, "apiKey": REJECTED_API_KEY}),
            StatusCode::OK,
        )
        .await;
        let mut rejected = ReplyStream::new(daemon.send(&client, id, "Check upstream auth.").await);
        provider
            .next()
            .await
            .assert_request(path, model, REJECTED_API_KEY);
        assert_eq!(
            rejected.expect("error").await["code"],
            "turn_provider_authentication_failed"
        );
        assert!(rejected.next().await.is_none());
    }
    let history = daemon.read(&client, id).await;
    assert_secret_free(history.to_string().as_bytes());
    assert_eq!(
        transcript(&history).last(),
        Some(&("user", "Check upstream auth."))
    );
    daemon.stop().await;
}

#[tokio::test]
async fn settings_preserve_existing_conversations_and_roll_back_storage_failure() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Remember saffron.").await);
    chat_reply(provider.next().await, &mut reply, "Saffron remembered.").await;
    daemon.stop().await;

    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let saved = put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": MODEL, "apiKey": OPENAI_KEY}),
        StatusCode::OK,
    )
    .await;
    let conversation = daemon.read(&client, id).await;
    assert_eq!(
        transcript(&conversation),
        [
            ("user", "Remember saffron."),
            ("assistant", "Saffron remembered.")
        ]
    );
    daemon.stop().await;

    {
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute_batch(
                "CREATE TRIGGER reject_selection BEFORE UPDATE ON model_settings
             BEGIN SELECT RAISE(ABORT, 'fixture storage failure'); END;",
            )
            .unwrap();
    }
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    assert_eq!(daemon.read(&client, id).await, conversation);
    let failed = put_settings(
        &client,
        &daemon,
        json!({
            "provider": "openai", "model": "rollback-model", "apiKey": ROLLBACK_KEY
        }),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    assert_eq!(failed["code"], "storage_failed");
    assert_eq!(settings(&client, &daemon).await, saved);
    let probe = daemon.create(&client).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot_id(&probe), "Still configured?")
            .await,
    );
    let call = provider.next().await;
    call.assert_request(CHAT_PATH, MODEL, OPENAI_KEY);
    chat_reply(call, &mut reply, "Still configured.").await;
    daemon.stop().await;

    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    assert_eq!(settings(&client, &daemon).await, saved);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Which spice?").await);
    let call = provider.next().await;
    call.assert_request(CHAT_PATH, MODEL, OPENAI_KEY);
    call.assert_messages(&[
        ("user", "Remember saffron."),
        ("assistant", "Saffron remembered."),
        ("user", "Which spice?"),
    ]);
    chat_reply(call, &mut stream, "Saffron.").await;
    daemon.stop().await;
}
