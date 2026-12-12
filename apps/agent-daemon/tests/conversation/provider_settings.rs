use std::convert::Infallible;

use super::scheduled_tasks::{DISCOVER_TOOL, TOOL, tool_definition};
use super::{
    BOOTSTRAP_KEY, Daemon, INFERENCE_ERROR_BODY, MODEL, OPENAI_KEY, ObserverReplies, Provider,
    ProviderCall, REJECTED_API_KEY, REPLACEMENT_KEY, ReplyStream, SETTINGS_TOKEN, completion,
    daemon_home, http_client, provision_settings, put_settings, settings, settings_command,
    settings_json, unauthenticated_client,
};
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, LOCATION, RETRY_AFTER};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const REASONING_ID: &str = "rs_service_private";
const REASONING_BLOB: &str = "encrypted-service-private-state";
const TOOL_ITEM_ID: &str = "fc_service_private";
const TOOL_CALL_ID: &str = "call_inspect_memory";

struct ModelsCall {
    path: String,
    headers: HeaderMap,
    reply: oneshot::Sender<Response>,
}

impl ModelsCall {
    fn reply(self, models: &[&str]) {
        let data: Vec<_> = models.iter().map(|id| json!({"id": id})).collect();
        self.reply_entries(&data);
    }

    fn reply_entries(self, data: &[Value]) {
        self.reply
            .send(Json(json!({"data": data})).into_response())
            .unwrap();
    }
}

pub(super) struct Upstream {
    pub(super) provider: Provider,
    models: mpsc::Receiver<ModelsCall>,
}

impl Upstream {
    async fn start() -> Self {
        let (turns, calls) = mpsc::channel(8);
        let (models, discovery) = mpsc::channel(8);
        let app = Router::new()
            .route("/{service}/responses", post(completion))
            .route("/retry-budget/responses", post(retry_budget_failure))
            .with_state((turns, ObserverReplies::Scripted))
            .route("/auth-failure/responses", post(responses_failure))
            .route("/rate-limit/responses", post(responses_failure))
            .route("/{service}/models", get(list_models))
            .with_state(models);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            provider: Provider { url, calls, server },
            models: discovery,
        }
    }

    fn base_url(&self, service: &str) -> String {
        format!("{}/{service}", self.provider.url)
    }

    async fn list(&mut self, service: &str, key: Option<&str>) -> ModelsCall {
        let call = timeout(super::DEADLINE, self.models.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.path, format!("/{service}/models"));
        assert_auth(&call.headers, key);
        call
    }

    async fn turn(&mut self, service: &str, key: Option<&str>, model: &str) -> ProviderCall {
        let call = self.provider.next().await;
        assert_eq!(call.uri.path(), format!("/{service}/responses"));
        assert_auth(&call.headers, key);
        assert_eq!(call.body["model"], model);
        assert_eq!(call.body["stream"], true);
        call
    }

    fn assert_no_discovery(&mut self) {
        assert!(matches!(
            self.models.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}

async fn list_models(
    State(models): State<mpsc::Sender<ModelsCall>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (reply, response) = oneshot::channel();
    models
        .send(ModelsCall {
            path: uri.path().to_owned(),
            headers,
            reply,
        })
        .await
        .unwrap();
    response.await.unwrap()
}

fn assert_auth(headers: &HeaderMap, key: Option<&str>) {
    match key {
        Some(key) => assert!(
            headers
                .get(AUTHORIZATION)
                .is_some_and(|value| value == format!("Bearer {key}").as_str())
        ),
        None => assert!(!headers.contains_key(AUTHORIZATION)),
    }
}

async fn responses_failure(uri: Uri, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    assert_auth(&headers, Some(OPENAI_KEY));
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["stream"], true);
    let status = match uri.path() {
        "/auth-failure/responses" => StatusCode::UNAUTHORIZED,
        "/rate-limit/responses" => StatusCode::TOO_MANY_REQUESTS,
        _ => unreachable!("inference failure fixture has a fixed route"),
    };
    let mut response = (
        status,
        Json(json!({"error": {"message": format!("{INFERENCE_ERROR_BODY} {OPENAI_KEY}")}})),
    )
        .into_response();
    if status == StatusCode::TOO_MANY_REQUESTS {
        response
            .headers_mut()
            .insert(RETRY_AFTER, "31".parse().unwrap());
    }
    response
}

pub(super) fn retry_now_response() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(RETRY_AFTER, "0")],
        Json(json!({"error": {"message": INFERENCE_ERROR_BODY}})),
    )
        .into_response()
}

async fn retry_budget_failure(
    state: State<(mpsc::Sender<ProviderCall>, ObserverReplies)>,
    uri: Uri,
    headers: HeaderMap,
    body: Json<Value>,
) -> Response {
    // Record the request through the same fixture used for streamed replies.
    drop(completion(state, uri, headers, body).await);
    retry_now_response()
}

async fn responses_reply(call: ProviderCall, stream: &mut ReplyStream, text: &str) {
    send_responses_reply(call, text).await;
    assert_eq!(stream.expect("fragment").await["text"], text);
    assert_eq!(stream.expect("committed").await["text"], text);
    assert!(stream.next().await.is_none());
}

pub(super) async fn send_responses_reply(call: ProviderCall, text: &str) {
    let item = json!({
        "type": "message", "id": "msg_fixture", "role": "assistant", "status": "completed",
        "content": [{"type": "output_text", "text": text, "annotations": []}]
    });
    let reasoning = json!({"type": "reasoning", "id": REASONING_ID,
        "summary": [], "encrypted_content": REASONING_BLOB});
    for frame in [
        json!({"type": "response.output_item.done", "output_index": 0, "item": reasoning}),
        json!({"type": "response.output_item.added", "output_index": 1, "item": {
            "type": "message", "id": "msg_fixture", "role": "assistant", "content": []
        }}),
        json!({"type": "response.output_text.delta", "output_index": 1, "content_index": 0, "item_id": "msg_fixture", "delta": text}),
        json!({"type": "response.output_item.done", "output_index": 1, "item": item}),
        json!({"type": "response.completed", "response": {
            "id": "resp_fixture", "object": "response", "model": call.body["model"],
            "status": "completed", "output": [reasoning, item],
            "usage": {"input_tokens": 9, "output_tokens": 2, "total_tokens": 11}
        }}),
    ] {
        call.frame(frame.to_string()).await;
    }
}

async fn responses_tool(call: ProviderCall, name: &str) {
    send_responses_tool(call, TOOL_ITEM_ID, TOOL_CALL_ID, name, json!({})).await;
}

pub(super) async fn send_responses_tool(
    call: ProviderCall,
    item: &str,
    id: &str,
    name: &str,
    args: Value,
) {
    let tool = json!({"type": "function_call", "id": item, "call_id": id,
        "name": name, "arguments": args.to_string(), "status": "completed"});
    for frame in [
        json!({"type": "response.output_item.added", "output_index": 0, "item": {
            "type": "function_call", "id": item, "call_id": id,
            "name": name, "arguments": ""
        }}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 0, "delta": args.to_string()}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": tool}),
        json!({"type": "response.completed", "response": {
            "id": "resp_tool_fixture", "object": "response", "model": call.body["model"],
            "status": "completed", "output": [tool]
        }}),
    ] {
        call.frame(frame.to_string()).await;
    }
}

fn request(client: &Client, daemon: &Daemon, method: Method, path: &str) -> RequestBuilder {
    client.request(method, format!("{}/settings/providers{path}", daemon.url))
}

async fn status(client: &Client, daemon: &Daemon, key: &str) -> Value {
    let response = request(client, daemon, Method::GET, "")
        .bearer_auth(key)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap();
    settings_json(response, StatusCode::OK).await
}

async fn paired_device(client: &Client, daemon: &Daemon) -> Value {
    let issued: Value = client
        .post(format!("{}/api/pairing/codes", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"name": "Fixture desktop"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    client
        .post(format!("{}/api/pairing/exchange", daemon.url))
        .json(&json!({"code": issued["code"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

pub(super) async fn start_responses(db: &std::path::Path) -> (Daemon, Upstream) {
    let mut upstream = Upstream::start().await;
    let client = http_client();
    let daemon = Daemon::launch(settings_command(db, &upstream.provider)).await;
    let save = request(&client, &daemon, Method::POST, "")
        .bearer_auth(SETTINGS_TOKEN)
        .json(
            &json!({"name":"Fixture", "baseUrl":upstream.base_url("schedule"),
            "authentication":"none", "model":MODEL}),
        );
    let (response, ()) = tokio::join!(save.send(), async {
        upstream.list("schedule", None).await.reply(&[MODEL]);
    });
    settings_json(response.unwrap(), StatusCode::OK).await;
    (daemon, upstream)
}

#[tokio::test]
async fn scheduled_task_discovery_offers_the_native_tool_in_custom_responses() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("settings/.metheus/metheus.sqlite3");
    let client = http_client();
    let (daemon, mut upstream) = start_responses(&db).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, super::bot_id(&bot), "List my tasks.")
            .await,
    );
    let call = upstream.turn("schedule", None, MODEL).await;
    assert!(tool_definition(&call, "tool_search").is_some());
    assert!(tool_definition(&call, DISCOVER_TOOL).is_none());
    assert!(tool_definition(&call, TOOL).is_none());
    responses_tool(call, DISCOVER_TOOL).await;
    let continued = upstream.turn("schedule", None, MODEL).await;
    let definition = tool_definition(&continued, TOOL).unwrap();
    assert!(
        definition["parameters"]["required"]
            .as_array()
            .unwrap()
            .contains(&json!("action"))
    );
    responses_reply(continued, &mut stream, "Scheduled Tasks are available.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn saves_and_switches_custom_providers_across_restart_and_turns() {
    let mut upstream = Upstream::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("settings/.metheus/metheus.sqlite3");
    provision_settings(&db);
    let client = http_client();
    let daemon = Daemon::launch(settings_command(&db, &upstream.provider)).await;
    let device = paired_device(&client, &daemon).await;
    let device_token = device["token"].as_str().unwrap();
    assert_eq!(
        status(&client, &daemon, device_token).await,
        json!({"configurations": [], "currentId": null})
    );

    let first_base = upstream.base_url("first");
    let second_base = upstream.base_url("second");
    let connection = json!({"baseUrl": format!("{first_base}/"), "authentication": "apiKey", "apiKey": OPENAI_KEY});
    let unauthenticated = unauthenticated_client();
    let discovery = request(&unauthenticated, &daemon, Method::POST, "/models").json(&connection);
    let denied = discovery.try_clone().unwrap().send().await.unwrap();
    assert_eq!(
        settings_json(denied, StatusCode::UNAUTHORIZED).await["code"],
        "device_pairing_required"
    );
    upstream.assert_no_discovery();
    let discovery = discovery
        .bearer_auth(device_token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION);
    let (response, ()) = tokio::join!(discovery.send(), async {
        upstream
            .list("first", Some(OPENAI_KEY))
            .await
            .reply_entries(&[json!({
                "id": MODEL,
                "context_window": -1,
                "context_length": 4_294_967_296u64,
                "max_input_tokens": "unknown",
                "max_output_tokens": 0,
                "max_completion_tokens": {},
                "top_provider": {"max_completion_tokens": "unknown"}
            })]);
    });
    assert_eq!(
        settings_json(response.unwrap(), StatusCode::OK).await,
        json!({"models": [MODEL]})
    );

    assert_eq!(
        status(&client, &daemon, device_token).await,
        json!({"configurations": [], "currentId": null})
    );

    let mut first = connection;
    first["name"] = json!("First");
    first["model"] = json!(MODEL);
    let save = request(&client, &daemon, Method::POST, "")
        .bearer_auth(device_token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&first);
    let (response, ()) = tokio::join!(save.send(), async {
        upstream
            .list("first", Some(OPENAI_KEY))
            .await
            .reply_entries(&[json!({
                "id": MODEL, "context_window": 196_608, "max_input_tokens": 131_072,
                "max_output_tokens": 32_768
            })]);
    });
    let first_saved = settings_json(response.unwrap(), StatusCode::OK).await;
    let first_id = first_saved["currentId"].as_str().unwrap();
    assert_eq!(
        first_saved["configurations"],
        json!([{
            "id": first_id, "name": "First", "baseUrl": first_base,
            "authentication": "apiKey", "hasApiKey": true, "model": MODEL, "revision": 0
        }])
    );
    assert_eq!(
        settings(&client, &daemon).await,
        json!({
            "active": {"provider": "custom", "name": "First", "model": MODEL, "source": "saved"},
            "storedCredentials": {"openai": false, "anthropic": false}, "writable": true
        })
    );

    let first_bot = daemon.create(&client).await;
    let first_bot_id = super::bot_id(&first_bot);
    let mut original =
        ReplyStream::new(daemon.send(&client, first_bot_id, "Remember amber.").await);
    responses_reply(
        upstream.turn("first", Some(OPENAI_KEY), MODEL).await,
        &mut original,
        "Amber remembered.",
    )
    .await;
    let mut held = ReplyStream::new(daemon.send(&client, first_bot_id, "Hold this turn.").await);
    let held_call = upstream.turn("first", Some(OPENAI_KEY), MODEL).await;
    assert!(
        held_call.body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == REASONING_ID),
        "the same provider should receive its native reasoning item"
    );
    let second =
        json!({"name": "Second", "baseUrl": second_base, "authentication": "none", "model": MODEL});
    let save = request(&client, &daemon, Method::POST, "")
        .bearer_auth(SETTINGS_TOKEN)
        .json(&second);
    let (response, ()) = tokio::join!(save.send(), async {
        upstream.list("second", None).await.reply_entries(&[json!({
            "id": MODEL, "context_length": 65_536, "max_input_tokens": 32_768,
            "max_output_tokens": 8_192
        })]);
    });
    let second_saved = settings_json(response.unwrap(), StatusCode::OK).await;
    let second_id = second_saved["configurations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Second")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_ne!(first_id, second_id);
    assert_eq!(second_saved["currentId"], first_id);

    let activate = |suffix| {
        request(
            &client,
            &daemon,
            Method::POST,
            &format!("/{second_id}/activate{suffix}"),
        )
        .bearer_auth(SETTINGS_TOKEN)
    };
    let response = activate("").send().await.unwrap();
    assert_eq!(
        settings_json(response, StatusCode::CONFLICT).await["code"],
        "provider_switch_confirmation_required"
    );
    assert_eq!(status(&client, &daemon, SETTINGS_TOKEN).await, second_saved);
    let response = activate("?confirmSwitch=true").send().await.unwrap();
    let activated = settings_json(response, StatusCode::OK).await;
    assert_eq!(activated["currentId"], second_id);
    assert_eq!(activated["configurations"], second_saved["configurations"]);
    upstream.assert_no_discovery();
    let second_bot = daemon.create(&client).await;
    let mut anonymous = ReplyStream::new(
        daemon
            .send(
                &client,
                super::bot_id(&second_bot),
                "Use the new connection.",
            )
            .await,
    );
    responses_reply(
        upstream.turn("second", None, MODEL).await,
        &mut anonymous,
        "Anonymous reply.",
    )
    .await;
    responses_tool(held_call, "inspect_user_memory").await;
    let continuation = upstream.turn("first", Some(OPENAI_KEY), MODEL).await;
    let input = continuation.body["input"].as_array().unwrap();
    assert!(
        input
            .iter()
            .any(|item| item["id"] == TOOL_ITEM_ID && item["call_id"] == TOOL_CALL_ID)
    );
    assert!(
        input
            .iter()
            .any(|item| item["type"] == "function_call_output" && item["call_id"] == TOOL_CALL_ID)
    );
    responses_reply(continuation, &mut held, "Original reply.").await;
    let mut switched =
        ReplyStream::new(daemon.send(&client, first_bot_id, "What did I say?").await);
    let switched_call = upstream.turn("second", None, MODEL).await;
    let history = switched_call.body["input"].to_string();
    for text in [
        "Remember amber.",
        "Amber remembered.",
        "Hold this turn.",
        "Original reply.",
        "What did I say?",
    ] {
        assert!(history.contains(text), "missing canonical history: {text}");
    }
    let switched_body = switched_call.body.to_string();
    for native in [
        REASONING_ID,
        REASONING_BLOB,
        "msg_fixture",
        "resp_fixture",
        TOOL_ITEM_ID,
    ] {
        assert!(
            !switched_body.contains(native),
            "replayed provider-native state: {native}"
        );
    }
    responses_reply(switched_call, &mut switched, "You said amber.").await;
    daemon.stop().await;
    let database = std::fs::read(&db).unwrap();
    assert!(
        database
            .windows(OPENAI_KEY.len())
            .any(|bytes| bytes == OPENAI_KEY.as_bytes())
    );

    let mut command = settings_command(&db, &upstream.provider);
    command.env("OPENAI_API_KEY", BOOTSTRAP_KEY);
    let daemon = Daemon::launch(command).await;
    assert_eq!(status(&client, &daemon, device_token).await, activated);
    assert_eq!(settings(&client, &daemon).await["active"]["name"], "Second");
    let mut resumed = ReplyStream::new(
        daemon
            .send(
                &client,
                super::bot_id(&second_bot),
                "Use the restored connection.",
            )
            .await,
    );
    responses_reply(
        upstream.turn("second", None, MODEL).await,
        &mut resumed,
        "Restored reply.",
    )
    .await;

    let reuse = json!({"id": first_id, "baseUrl": first_base, "authentication": "apiKey"});
    let discovery = request(&client, &daemon, Method::POST, "/models")
        .bearer_auth(device_token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&reuse);
    let (response, ()) = tokio::join!(discovery.try_clone().unwrap().send(), async {
        upstream
            .list("first", Some(OPENAI_KEY))
            .await
            .reply(&[MODEL]);
    });
    assert_eq!(
        settings_json(response.unwrap(), StatusCode::OK).await,
        json!({"models": [MODEL]})
    );

    let device_id = device["device"]["id"].as_str().unwrap();
    let revoked = client
        .post(format!(
            "{}/api/devices/paired/{device_id}/revoke",
            daemon.url
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let denied_save = request(&client, &daemon, Method::POST, "")
        .bearer_auth(device_token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&first);
    assert_eq!(
        denied_save.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        discovery.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    upstream.assert_no_discovery();

    let builtin = put_settings(
        &client,
        &daemon,
        json!({"provider": "openai", "model": MODEL, "apiKey": OPENAI_KEY}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(builtin["active"]["provider"], "openai");
    let inactive = status(&client, &daemon, SETTINGS_TOKEN).await;
    assert_eq!(
        inactive,
        json!({"configurations": activated["configurations"], "currentId": null})
    );
    daemon.stop().await;
}

#[tokio::test]
async fn saved_custom_model_limits_select_observational_memory_defaults() {
    let mut upstream = Upstream::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("settings/.metheus/metheus.sqlite3");
    let client = http_client();
    let flags = [
        "METHEUS_AGENT_OBSERVATION_MESSAGE_TOKENS",
        "METHEUS_AGENT_REFLECTION_OBSERVATION_TOKENS",
        "METHEUS_AGENT_OBSERVATION_BATCH_TOKENS",
        "METHEUS_AGENT_OBSERVATION_RETAIN_TOKENS",
    ];
    let memory_command = |upstream: &Upstream| {
        let mut command = settings_command(&db, &upstream.provider);
        command
            .arg("--file-logs")
            .env("RUST_LOG", "metheus_agent_daemon::memory_eval=debug");
        command
    };
    let mut command = memory_command(&upstream);
    for flag in flags {
        command.env_remove(flag);
    }
    let daemon = Daemon::launch(command).await;
    let bot = daemon.create(&client).await;
    let cases = [
        // After the safety margin, exactly 150,000 tokens are usable before the Turn is counted.
        (
            "wide-input",
            json!({"id": MODEL, "context_window": 1_048_576, "max_input_tokens": 158_192,
                   "max_output_tokens": 32_768}),
            [60_000, 12_000, 16_000, 12_000],
        ),
        (
            "output-reserve",
            json!({"id": MODEL, "context_window": 196_608, "max_input_tokens": 190_000,
                   "max_output_tokens": 40_000}),
            [16_000, 12_000, 3_200, 3_200],
        ),
        (
            "unknown-limits",
            json!({"id": "scripted-model"}),
            [16_000, 12_000, 3_200, 3_200],
        ),
        (
            "narrow-input",
            json!({"id": MODEL, "context_window": 1_048_576, "max_input_tokens": 156_000,
                   "max_output_tokens": 32_768}),
            [16_000, 12_000, 3_200, 3_200],
        ),
    ];
    for (service, model, _) in &cases {
        let slug = model["id"].as_str().unwrap();
        let save = request(&client, &daemon, Method::POST, "")
            .bearer_auth(SETTINGS_TOKEN)
            .json(
                &json!({"name": service, "baseUrl": upstream.base_url(service),
                          "authentication": "none", "model": slug}),
            );
        let (response, ()) = tokio::join!(save.send(), async {
            upstream
                .list(service, None)
                .await
                .reply_entries(std::slice::from_ref(model));
        });
        let saved = settings_json(response.unwrap(), StatusCode::OK).await;
        let id = saved["configurations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == *service)
            .unwrap()["id"]
            .as_str()
            .unwrap();
        if saved["currentId"] != id {
            let response = request(
                &client,
                &daemon,
                Method::POST,
                &format!("/{id}/activate?confirmSwitch=true"),
            )
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .unwrap();
            settings_json(response, StatusCode::OK).await;
        }
        let mut reply =
            ReplyStream::new(daemon.send(&client, super::bot_id(&bot), "Continue.").await);
        responses_reply(
            upstream.turn(service, None, slug).await,
            &mut reply,
            "Ready.",
        )
        .await;
    }
    daemon.stop().await;

    let fixture = [60_000, 12_000, 16_000, 12_000];
    let mut command = memory_command(&upstream);
    command.envs(
        flags
            .into_iter()
            .zip(fixture.map(|value| value.to_string())),
    );
    let daemon = Daemon::launch(command).await;
    let mut reply = ReplyStream::new(daemon.send(&client, super::bot_id(&bot), "Continue.").await);
    responses_reply(
        upstream.turn("narrow-input", None, MODEL).await,
        &mut reply,
        "Ready with overrides.",
    )
    .await;
    daemon.stop().await;

    let logs = std::fs::read_to_string(daemon_home(&db).join("logs/agent-daemon.log")).unwrap();
    let policies: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("memory_request"))
        .collect();
    assert_eq!(policies.len(), cases.len() + 1, "{logs}");
    let expected = cases
        .into_iter()
        .map(|(service, _, policy)| (service, policy))
        .chain([("fixture overrides", fixture)]);
    for (line, (service, expected)) in policies.into_iter().zip(expected) {
        for (field, value) in [
            "message_tokens",
            "reflection_tokens",
            "batch_tokens",
            "retain_tokens",
        ]
        .into_iter()
        .zip(expected)
        {
            let setting = format!("{field}={value}");
            assert!(
                line.split_whitespace().any(|word| word == setting),
                "{service}: expected {setting} in {line}"
            );
        }
    }
}

#[tokio::test]
async fn validates_edits_against_the_exact_connection_and_preserves_committed_settings() {
    let mut upstream = Upstream::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("settings/.metheus/metheus.sqlite3");
    provision_settings(&db);
    let client = http_client();
    let log_directory = daemon_home(&db).join("logs");
    let mut command = settings_command(&db, &upstream.provider);
    command.arg("--file-logs");
    let daemon = Daemon::launch(command).await;
    let device = paired_device(&client, &daemon).await;
    let device_token = device["token"].as_str().unwrap();
    let base = upstream.base_url("first");
    let create = request(&client, &daemon, Method::POST, "").bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"name": "Original", "baseUrl": base, "authentication": "apiKey", "model": MODEL, "apiKey": OPENAI_KEY}));
    let (response, ()) = tokio::join!(create.send(), async {
        upstream
            .list("first", Some(OPENAI_KEY))
            .await
            .reply(&[MODEL]);
    });
    let saved = settings_json(response.unwrap(), StatusCode::OK).await;
    let id = saved["currentId"].as_str().unwrap();
    let revision = &saved["configurations"][0]["revision"];
    let edit =
        request(&client, &daemon, Method::PUT, &format!("/{id}")).bearer_auth(SETTINGS_TOKEN);

    for (mut invalid, code, field) in [
        (
            json!({"baseUrl": upstream.base_url("second"), "authentication": "apiKey"}),
            "provider_api_key_required",
            "apiKey",
        ),
        (
            json!({"baseUrl": "file:///tmp/models", "authentication": "none"}),
            "provider_base_url_invalid",
            "baseUrl",
        ),
        (
            json!({"baseUrl": base, "authentication": "apiKey", "apiKey": "key with spaces"}),
            "provider_api_key_invalid",
            "apiKey",
        ),
        (
            json!({"baseUrl": base, "authentication": "none", "apiKey": OPENAI_KEY}),
            "provider_api_key_must_be_omitted",
            "apiKey",
        ),
        (
            json!({"baseUrl": base, "authentication": "none", "model": " bad-model"}),
            "provider_model_invalid",
            "model",
        ),
    ] {
        invalid["name"] = json!("Uncommitted");
        if invalid["model"].is_null() {
            invalid["model"] = json!(MODEL);
        }
        invalid["revision"] = revision.clone();
        let rejected = edit
            .try_clone()
            .unwrap()
            .json(&invalid)
            .send()
            .await
            .unwrap();
        let problem = settings_json(rejected, StatusCode::BAD_REQUEST).await;
        assert_eq!(problem["code"], code);
        assert_eq!(problem["field"], field);
        assert!(problem.get("output").is_none());
        upstream.assert_no_discovery();
    }

    let discovery = request(&client, &daemon, Method::POST, "/models")
        .bearer_auth(device_token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&json!({"id": id, "baseUrl": base, "authentication": "apiKey"}));
    let (response, ()) = tokio::join!(discovery.try_clone().unwrap().send(), async {
        upstream.list("first", Some(OPENAI_KEY)).await.reply(&[]);
    });
    assert_eq!(
        settings_json(response.unwrap(), StatusCode::OK).await,
        json!({"models": []})
    );
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let (response, ()) = tokio::join!(discovery.try_clone().unwrap().send(), async {
            upstream
                .list("first", Some(OPENAI_KEY))
                .await
                .reply
                .send((status, REJECTED_API_KEY).into_response())
                .unwrap();
        });
        let problem = settings_json(response.unwrap(), StatusCode::BAD_GATEWAY).await;
        assert_eq!(problem["code"], "provider_api_key_rejected");
        assert_eq!(problem["field"], "apiKey");
        assert!(problem.get("output").is_none());
    }
    let anonymous = request(&client, &daemon, Method::POST, "/models")
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"baseUrl": base, "authentication": "none"}));
    let (response, ()) = tokio::join!(anonymous.send(), async {
        upstream
            .list("first", None)
            .await
            .reply
            .send(StatusCode::UNAUTHORIZED.into_response())
            .unwrap();
    });
    let problem = settings_json(response.unwrap(), StatusCode::BAD_GATEWAY).await;
    assert_eq!(problem["code"], "provider_api_key_required");
    assert_eq!(problem["field"], "apiKey");

    let (response, ()) = tokio::join!(discovery.try_clone().unwrap().send(), async {
        let chunks = std::iter::once(Bytes::from_static(br#"{"data":[]}"#)).chain(
            std::iter::repeat_n(Bytes::from_static(&[b' '; 64 * 1024]), 128),
        );
        upstream
            .list("first", Some(OPENAI_KEY))
            .await
            .reply
            .send(
                Body::from_stream(tokio_stream::iter(chunks.map(Ok::<_, Infallible>)))
                    .into_response(),
            )
            .unwrap();
    });
    let problem = settings_json(response.unwrap(), StatusCode::BAD_GATEWAY).await;
    assert_eq!(problem["code"], "provider_model_list_too_large");
    assert_eq!(problem["params"], json!({"max_mib": 8}));
    let (response, ()) = tokio::join!(discovery.send(), async {
        upstream
            .list("first", Some(OPENAI_KEY))
            .await
            .reply
            .send(
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(LOCATION, format!("{}/models", upstream.base_url("second")))],
                    REJECTED_API_KEY,
                )
                    .into_response(),
            )
            .unwrap();
    });
    assert_eq!(
        settings_json(response.unwrap(), StatusCode::BAD_GATEWAY).await["code"],
        "provider_discovery_failed"
    );
    upstream.assert_no_discovery();

    let mut lost = json!({"name": "Stale", "baseUrl": base, "authentication": "apiKey", "model": "stale-model", "revision": revision});
    let rejected = edit.try_clone().unwrap().json(&lost);
    let (response, ()) = tokio::join!(rejected.send(), async {
        upstream
            .list("first", Some(OPENAI_KEY))
            .await
            .reply(&[MODEL]);
    });
    let problem = settings_json(response.unwrap(), StatusCode::BAD_REQUEST).await;
    assert_eq!(problem["code"], "provider_model_not_listed");
    assert_eq!(problem["field"], "model");
    assert_eq!(status(&client, &daemon, SETTINGS_TOKEN).await, saved);

    let held_bot = daemon.create(&client).await;
    let mut held = ReplyStream::new(
        daemon
            .send(&client, super::bot_id(&held_bot), "Hold during an edit.")
            .await,
    );
    let held_call = upstream.turn("first", Some(OPENAI_KEY), MODEL).await;

    let stale_request = request(&client, &daemon, Method::PUT, &format!("/{id}"))
        .bearer_auth(device_token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&lost);
    let stale = tokio::spawn(stale_request.try_clone().unwrap().send());
    let pending = upstream.list("first", Some(OPENAI_KEY)).await;
    lost["name"] = json!("Updated");
    lost["model"] = json!("updated-model");
    lost["apiKey"] = json!(REPLACEMENT_KEY);
    let (response, ()) = tokio::join!(edit.try_clone().unwrap().json(&lost).send(), async {
        upstream
            .list("first", Some(REPLACEMENT_KEY))
            .await
            .reply(&["updated-model"]);
    });
    assert_eq!(
        settings_json(response.unwrap(), StatusCode::CONFLICT).await["code"],
        "provider_switch_confirmation_required"
    );
    assert_eq!(status(&client, &daemon, SETTINGS_TOKEN).await, saved);
    let (response, ()) = tokio::join!(
        request(
            &client,
            &daemon,
            Method::PUT,
            &format!("/{id}?confirmSwitch=true")
        )
        .bearer_auth(device_token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&lost)
        .send(),
        async {
            upstream
                .list("first", Some(REPLACEMENT_KEY))
                .await
                .reply(&["updated-model"]);
        }
    );
    let updated = settings_json(response.unwrap(), StatusCode::OK).await;
    assert_eq!(updated["currentId"], id);
    assert_eq!(updated["configurations"][0]["id"], id);
    assert_eq!(updated["configurations"][0]["name"], "Updated");
    assert_ne!(updated["configurations"][0]["revision"], *revision);
    assert_eq!(
        settings(&client, &daemon).await["active"]["name"],
        "Updated"
    );
    pending.reply(&["stale-model"]);
    let stale = settings_json(stale.await.unwrap().unwrap(), StatusCode::CONFLICT).await;
    assert_eq!(stale["code"], "provider_configuration_changed");

    let stale = stale_request.send().await.unwrap();
    assert_eq!(
        settings_json(stale, StatusCode::CONFLICT).await["code"],
        "provider_configuration_changed"
    );
    upstream.assert_no_discovery();
    assert_eq!(status(&client, &daemon, SETTINGS_TOKEN).await, updated);

    let bot = daemon.create(&client).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, super::bot_id(&bot), "Use the committed edit.")
            .await,
    );
    responses_reply(
        upstream
            .turn("first", Some(REPLACEMENT_KEY), "updated-model")
            .await,
        &mut reply,
        "Updated reply.",
    )
    .await;
    responses_reply(held_call, &mut held, "Pre-edit reply.").await;
    daemon.stop().await;
    let logs = std::fs::read_to_string(log_directory.join("agent-daemon.log")).unwrap();
    assert!(logs.contains("model_count=1"));
    assert!(logs.contains("provider_authentication_failed"));
    assert!(logs.contains("upstream_status=Some(401)"));
    super::assert_secret_free(logs.as_bytes());
    assert!(!logs.contains(device_token));
    assert!(!logs.contains("Hold during an edit."));
    assert!(!logs.contains("Updated reply."));

    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_provider_edit BEFORE UPDATE ON provider_configurations
         WHEN NEW.name = 'Rollback' BEGIN SELECT RAISE(ABORT, 'fixture storage failure'); END;",
        )
        .unwrap();
    let mut command = settings_command(&db, &upstream.provider);
    command.arg("--file-logs");
    let daemon = Daemon::launch(command).await;
    assert_eq!(status(&client, &daemon, SETTINGS_TOKEN).await, updated);
    let rejected = request(&client, &daemon, Method::PUT, &format!("/{id}")).bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"name": "Rollback", "baseUrl": base, "authentication": "apiKey", "model": "rollback-model", "revision": updated["configurations"][0]["revision"]}));
    let (response, ()) = tokio::join!(rejected.send(), async {
        upstream
            .list("first", Some(REPLACEMENT_KEY))
            .await
            .reply(&["rollback-model"]);
    });
    assert_eq!(
        settings_json(response.unwrap(), StatusCode::INTERNAL_SERVER_ERROR).await["code"],
        "storage_failed"
    );
    assert_eq!(status(&client, &daemon, SETTINGS_TOKEN).await, updated);
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, super::bot_id(&bot), "Check the restored key.")
            .await,
    );
    responses_reply(
        upstream
            .turn("first", Some(REPLACEMENT_KEY), "updated-model")
            .await,
        &mut reply,
        "Restored edit.",
    )
    .await;
    daemon.stop().await;
    let logs = std::fs::read_to_string(log_directory.join("agent-daemon.log")).unwrap();
    assert!(
        logs.lines()
            .any(|line| line.contains("storage_failed") && line.contains("ConstraintViolation"))
    );
    super::assert_secret_free(logs.as_bytes());
    assert!(!logs.contains("fixture storage failure"));
}

async fn start_retry_fixture(service: &str) -> (tempfile::TempDir, Upstream, Daemon, Client) {
    let mut upstream = Upstream::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("settings/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::launch(settings_command(&db, &upstream.provider)).await;
    let save = request(&client, &daemon, Method::POST, "")
        .bearer_auth(SETTINGS_TOKEN)
        .json(
            &json!({"name": "Fixture", "baseUrl": upstream.base_url(service),
            "authentication": "none", "model": MODEL}),
        );
    let (response, ()) = tokio::join!(save.send(), async {
        upstream.list(service, None).await.reply(&[MODEL]);
    });
    settings_json(response.unwrap(), StatusCode::OK).await;
    (directory, upstream, daemon, client)
}

async fn expect_model_call_failure(
    upstream: &mut Upstream,
    reply: &mut ReplyStream,
    code: &str,
) -> Value {
    let failure = tokio::select! {
        biased;
        _ = upstream.provider.next() => panic!("model call unexpectedly retried"),
        failure = reply.expect("error") => failure,
    };
    assert_eq!(failure["code"], code);
    assert!(reply.next().await.is_none());
    failure
}

async fn retry_failed_message(
    daemon: &Daemon,
    client: &Client,
    bot: &str,
    alerts: &mut ReplyStream,
    failure: Value,
) -> ReplyStream {
    let notice = alerts.expect("device_notification").await;
    assert_eq!(notice["bot"], bot);
    assert_eq!(notice["kind"], "actionable_failure");
    assert_eq!(notice["destination"], "conversation");
    let mut replay = daemon.events(client, bot, 0).await;
    assert_eq!(replay.until("error").await, failure);
    let snapshot = daemon.snapshot(client, bot).await;
    let work = &super::timeline_items(&snapshot)[0]["work"];
    assert_eq!(work["status"], "failed");
    assert_eq!(work["problem"]["code"], failure["code"]);
    assert_eq!(work["messageId"], failure["messageId"]);
    assert!(!snapshot.to_string().contains(INFERENCE_ERROR_BODY));
    let message = failure["messageId"].as_i64().unwrap();
    assert_eq!(
        daemon.retry_work(client, bot, message).await,
        StatusCode::ACCEPTED
    );
    replay
}

#[tokio::test]
async fn model_call_retries_at_most_twice_before_streaming() {
    let service = "retry-budget";
    let (_directory, mut upstream, daemon, client) = start_retry_fixture(service).await;
    let bot = daemon.create(&client).await;
    let token = super::host_tools::pair(&daemon, &client, "Retry desktop").await;
    let mut alerts = daemon.notifications(&client, &token).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, super::bot_id(&bot), "Retry before streaming.")
            .await,
    );
    for _ in 0..3 {
        tokio::select! {
            biased;
            _ = upstream.turn(service, None, MODEL) => {},
            _ = reply.next() => panic!("model call ended before using its retry budget"),
        }
    }
    let failure =
        expect_model_call_failure(&mut upstream, &mut reply, "turn_provider_unavailable").await;
    let mut events =
        retry_failed_message(&daemon, &client, super::bot_id(&bot), &mut alerts, failure).await;
    for _ in 0..3 {
        upstream.turn(service, None, MODEL).await;
    }
    assert_eq!(
        events.until("error").await["code"],
        "turn_provider_unavailable"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn model_call_does_not_retry_after_streaming() {
    let (_directory, mut upstream, daemon, client) = start_retry_fixture("retry").await;
    let bot = daemon.create(&client).await;
    let token = super::host_tools::pair(&daemon, &client, "Retry desktop").await;
    let mut alerts = daemon.notifications(&client, &token).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, super::bot_id(&bot), "Stream a partial reply.")
            .await,
    );
    let call = upstream.turn("retry", None, MODEL).await;
    call.frame(
        json!({"type": "response.output_text.delta", "output_index": 0,
        "content_index": 0, "item_id": "msg_fixture", "delta": "Partial reply."})
        .to_string(),
    )
    .await;
    assert_eq!(reply.expect("fragment").await["text"], "Partial reply.");
    call.server_error().await;
    let failure =
        expect_model_call_failure(&mut upstream, &mut reply, "turn_stream_truncated").await;
    let mut events =
        retry_failed_message(&daemon, &client, super::bot_id(&bot), &mut alerts, failure).await;
    send_responses_reply(upstream.turn("retry", None, MODEL).await, "Recovered.").await;
    assert_eq!(events.until("committed").await["text"], "Recovered.");

    let bot = daemon.create(&client).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, super::bot_id(&bot), "Stream a partial tool call.")
            .await,
    );
    let call = upstream.turn("retry", None, MODEL).await;
    call.frame(
        json!({"type": "response.output_item.added", "output_index": 0, "item": {
            "type": "function_call", "id": TOOL_ITEM_ID, "call_id": TOOL_CALL_ID,
            "name": "inspect_user_memory", "arguments": ""
        }})
        .to_string(),
    )
    .await;
    call.frame(
        json!({"type": "response.function_call_arguments.delta", "output_index": 0,
        "item_id": TOOL_ITEM_ID, "delta": "{"})
        .to_string(),
    )
    .await;
    call.server_error().await;
    expect_model_call_failure(&mut upstream, &mut reply, "turn_stream_truncated").await;
    daemon.stop().await;
}

#[tokio::test]
async fn custom_inference_failures_log_only_safe_diagnostics() {
    let mut upstream = Upstream::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("settings/.metheus/metheus.sqlite3");
    provision_settings(&db);
    let client = http_client();
    let log_directory = daemon_home(&db).join("logs");
    let mut command = settings_command(&db, &upstream.provider);
    command.arg("--file-logs");
    let daemon = Daemon::launch(command).await;

    for (service, code) in [
        ("auth-failure", "turn_provider_authentication_failed"),
        ("rate-limit", "turn_provider_rate_limited"),
    ] {
        let create = request(&client, &daemon, Method::POST, "")
            .bearer_auth(SETTINGS_TOKEN)
            .json(
                &json!({"name": service, "baseUrl": upstream.base_url(service),
                "authentication": "apiKey", "model": MODEL, "apiKey": OPENAI_KEY}),
            );
        let (response, ()) = tokio::join!(create.send(), async {
            upstream
                .list(service, Some(OPENAI_KEY))
                .await
                .reply(&[MODEL]);
        });
        let saved = settings_json(response.unwrap(), StatusCode::OK).await;
        let id = saved["configurations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|config| config["name"] == service)
            .unwrap()["id"]
            .as_str()
            .unwrap();
        let response = request(&client, &daemon, Method::POST, &format!("/{id}/activate"))
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .unwrap();
        settings_json(response, StatusCode::OK).await;

        let bot = daemon.create(&client).await;
        let mut reply = ReplyStream::new(
            daemon
                .send(&client, super::bot_id(&bot), "Private inference prompt.")
                .await,
        );
        let failure = reply.expect("error").await;
        assert_eq!(failure["code"], code);
        assert!(!failure.to_string().contains(INFERENCE_ERROR_BODY));
        assert!(reply.next().await.is_none());
    }
    daemon.stop().await;

    let logs = std::fs::read_to_string(log_directory.join("agent-daemon.log")).unwrap();
    for (status, code) in [
        (401, "provider_authentication_failed"),
        (429, "provider_rate_limited"),
    ] {
        let failures = logs
            .lines()
            .filter(|line| {
                line.contains("Provider inference failed")
                    && line.contains(&format!("upstream_status=Some({status})"))
                    && line.contains(code)
                    && line.contains("duration_ms=")
            })
            .count();
        assert_eq!(failures, 1, "expected one attempt for HTTP {status}");
    }
    super::assert_secret_free(logs.as_bytes());
    assert!(!logs.contains(INFERENCE_ERROR_BODY));
    assert!(!logs.contains("Private inference prompt."));
}
