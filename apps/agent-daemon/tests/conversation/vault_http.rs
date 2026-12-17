use std::io;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::header::{CONTENT_TYPE, LOCATION};
use axum::response::Response;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::host_tools::{approval, latest_result, pair, set_permissions, tool};
use super::scheduled_tasks::{chat_tool, discovery::search, tool_definition};
use super::tool_discovery_search::{external::unavailable, load_native};
use super::{
    BOOTSTRAP_KEY, DEADLINE, Daemon, ObserverReplies, Provider, ProviderCall, ReplyStream,
    StatusCode, assert_secret_free, bot_id, chat_reply, daemon_home, http_client,
    provision_settings, settings_command, settings_json,
};

const TOKEN: &str = "vault-http-use>>? +&";
const LITERAL: &str = "{{secret:vault:unlisted.token}}";
const BAD_HEADER: &str = "vault-http-crlf\r\nfixture";
const HTTP: &str = "http_request";
const LIST: &str = "vault_list";
const MODEL_ID: &str = "gpt-4.1-mini";

fn echoes() -> &'static [String] {
    static ECHOES: LazyLock<Vec<String>> = LazyLock::new(|| {
        let form: String = url::form_urlencoded::byte_serialize(TOKEN.as_bytes()).collect();
        vec![
            TOKEN.to_owned(),
            form.replace('+', "%20"),
            form,
            STANDARD.encode(TOKEN),
            STANDARD_NO_PAD.encode(TOKEN),
            URL_SAFE.encode(TOKEN),
            URL_SAFE_NO_PAD.encode(TOKEN),
        ]
    });
    &ECHOES
}

pub(super) fn assert_no_echoes(bytes: &[u8]) {
    for value in echoes()
        .iter()
        .map(String::as_str)
        .chain([LITERAL, BAD_HEADER, "vault-http-crlf"])
    {
        assert!(
            !bytes
                .windows(value.len())
                .any(|window| window == value.as_bytes()),
            "daemon leaked a bound HTTP fixture value"
        );
    }
}

struct Server {
    port: u16,
    hits: Arc<Mutex<Vec<Hit>>>,
    task: JoinHandle<()>,
}

struct Hit {
    method: String,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    body: Bytes,
}

#[derive(Clone)]
struct Upstream {
    port: u16,
    other_port: u16,
    hits: Arc<Mutex<Vec<Hit>>>,
}

impl Server {
    async fn start(other_port: u16) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().fallback(upstream).with_state(Upstream {
            port,
            other_port,
            hits: hits.clone(),
        });
        let task = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        Self { port, hits, task }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn take(&self) -> Vec<Hit> {
        std::mem::take(&mut *self.hits.lock().unwrap())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn upstream(State(state): State<Upstream>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_owned();
    let body = to_bytes(body, 512 * 1024).await.unwrap();
    state.hits.lock().unwrap().push(Hit {
        method: parts.method.to_string(),
        uri: parts.uri,
        headers: parts.headers,
        body,
    });
    let location = match path.as_str() {
        "/other-host" => Some(format!(
            "http://127.0.0.1:{}/destination?{}",
            state.port,
            echoes()[1]
        )),
        "/other-port" => Some(format!(
            "http://localhost:{}/destination?{}",
            state.other_port,
            echoes()[1]
        )),
        _ => path
            .strip_prefix("/chain/")
            .map(|hop| format!("/chain/{}", hop.parse::<u8>().unwrap() + 1)),
    };
    if let Some(location) = location.filter(|_| path != "/chain/5") {
        return Response::builder()
            .status(307)
            .header(LOCATION, location)
            .body(Body::empty())
            .unwrap();
    }
    match path.as_str() {
        "/uncertain" => Response::builder()
            .status(500)
            .header(CONTENT_TYPE, "text/plain")
            .body(Body::from("Readable upstream failure"))
            .unwrap(),
        "/large" => {
            let mut text = echoes().join("\n");
            text.push('\n');
            text.push_str(&"x".repeat(512 * 1024));
            let body = tokio_stream::iter([Ok::<_, io::Error>(Bytes::from(text))]);
            let body = tokio_stream::StreamExt::chain(body, tokio_stream::pending());
            Response::builder()
                .header(CONTENT_TYPE, "text/plain")
                .header("x-upstream-echo", &echoes()[2])
                .header("Set-Cookie", "fixture-private-cookie")
                .body(Body::from_stream(body))
                .unwrap()
        }
        "/broken" => {
            let body = tokio_stream::iter([
                Ok(Bytes::from(echoes().join(" "))),
                Err(io::Error::other(echoes().join(" "))),
            ]);
            Response::builder()
                .header(CONTENT_TYPE, "text/plain")
                .body(Body::from_stream(body))
                .unwrap()
        }
        "/binary" => Response::builder()
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(vec![0u8, 159, 0, 255]))
            .unwrap(),
        _ => Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from("{\"fixture\":true}"))
            .unwrap(),
    }
}

async fn save(client: &Client, daemon: &Daemon, input: Value) -> Value {
    settings_json(
        client
            .post(format!("{}/settings/credential-vault", daemon.url))
            .json(&input)
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await
}

fn api_token(name: &str, origin: &str) -> Value {
    json!({"kind":"api_token", "name":name, "description":"Bound demo account", "allowedHosts":[origin],
        "fields":[{"name":"token", "value":TOKEN}, {"name":"header_name", "value":"X-Private-Token"}]})
}

fn field(handle: &str, name: &str) -> String {
    format!("{{{{secret:{handle}.{name}}}}}")
}

fn auth(url: String, method: &str, handle: &str) -> Value {
    json!({"url":url, "method":method, "credentials":[handle],
        "headers":{"X-Private-Token":field(handle, "token")}})
}

async fn call_tool(
    provider: &mut Provider,
    call: ProviderCall,
    index: usize,
    name: &str,
    input: Value,
) -> (ProviderCall, Value) {
    tool(call, index, name, input).await;
    let call = tokio::time::timeout(DEADLINE, provider.calls.recv())
        .await
        .unwrap_or_else(|_| panic!("provider did not continue after {name} call {index}"))
        .expect("scripted provider is running");
    assert_secret_free(call.body.to_string().as_bytes());
    let value = serde_json::from_str(latest_result(&call))
        .expect("fixture receives a structured tool result");
    (call, value)
}

async fn sync_event(stream: &mut ReplyStream, expected: &str) -> Value {
    loop {
        let (name, data) = stream
            .next()
            .await
            .expect("Message History stream stays open");
        if name == expected {
            return data;
        }
    }
}

#[tokio::test]
async fn stopped_vault_snapshot_dispatches_with_the_original_key_on_a_separate_profile() {
    let upstream = Server::start(0).await;
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source/.metheus");
    let db = source.join("metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = Daemon::start_with_model(&db, &provider, MODEL_ID).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let saved = save(
        &client,
        &daemon,
        api_token("Offline restore token", &upstream.url("")),
    )
    .await;
    let handle = saved["handle"].as_str().unwrap();
    daemon.stop().await;

    let backup = directory.path().join("offline-backup");
    let restored = directory.path().join("destination/.metheus");
    std::fs::create_dir(&backup).unwrap();
    std::fs::create_dir_all(&restored).unwrap();
    let snapshot = backup.join("metheus.sqlite3");
    {
        let source_db = rusqlite::Connection::open(&db).unwrap();
        let mut backup_db = rusqlite::Connection::open(&snapshot).unwrap();
        rusqlite::backup::Backup::new(&source_db, &mut backup_db)
            .unwrap()
            .run_to_completion(128, Duration::from_millis(1), None)
            .unwrap();
    }
    assert_secret_free(&std::fs::read(&snapshot).unwrap());
    for name in ["config.toml", "instance-id", "settings-token"] {
        std::fs::copy(source.join(name), backup.join(name)).unwrap();
    }
    for name in [
        "config.toml",
        "instance-id",
        "settings-token",
        "metheus.sqlite3",
    ] {
        std::fs::copy(backup.join(name), restored.join(name)).unwrap();
    }

    let source_key = source.parent().unwrap().join("metheus-vault-test.key");
    let key = restored.parent().unwrap().join("metheus-vault-test.key");
    let db = restored.join("metheus.sqlite3");
    let metadata_url =
        |daemon: &Daemon| format!("{}/settings/credential-vault/{handle}", daemon.url);
    for expected_error in [
        Some("vault_key_unavailable"),
        Some("vault_ciphertext_unreadable"),
        None,
    ] {
        match expected_error {
            Some("vault_key_unavailable") => assert!(!key.exists()),
            Some(_) => std::fs::write(&key, [0; 32]).unwrap(),
            None => {
                std::fs::copy(&source_key, &key).unwrap();
            }
        }
        let daemon = Daemon::start_with_model(&db, &provider, MODEL_ID).await;
        assert_eq!(
            settings_json(
                client.get(metadata_url(&daemon)).send().await.unwrap(),
                StatusCode::OK,
            )
            .await["fields"],
            saved["fields"],
        );
        let mut stream = ReplyStream::new(
            daemon
                .send(&client, bot, "Check the restored credential.")
                .await,
        );
        let call = provider.next().await;
        let (call, output) = call_tool(
            &mut provider,
            call,
            1,
            HTTP,
            auth(upstream.url("/status"), "GET", handle),
        )
        .await;
        let hits = upstream.take();
        if let Some(code) = expected_error {
            assert_eq!(output["code"], code);
            assert!(hits.is_empty());
        } else {
            assert_eq!(output["status"], 200);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].headers["x-private-token"], TOKEN);
        }
        chat_reply(call, &mut stream, "Fixture finished.").await;
        daemon.stop().await;
    }
}

#[tokio::test]
async fn only_confirmed_key_loss_clears_secret_values_and_expires_affected_approvals() {
    let upstream = Server::start(0).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let key = directory.path().join("metheus-vault-test.key");
    let mut provider = Provider::start().await;
    let daemon = Daemon::start_with_model(&db, &provider, MODEL_ID).await;
    let operator = http_client();
    let browser = super::unauthenticated_client();
    let device = pair(&daemon, &browser, "Vault Settings desktop").await;
    let mut gated = api_token("Credential to refill", &upstream.url(""));
    gated["requireApprovalOnUse"] = json!(true);
    let gated = save(&operator, &daemon, gated).await;
    let handle = gated["handle"].as_str().unwrap();
    let get_url = |daemon: &Daemon| format!("{}/settings/credential-vault/{handle}", daemon.url);
    let mut other = save(
        &operator,
        &daemon,
        json!({"kind":"custom", "name":"Second credential", "fields":[
            {"name":"backup", "value":TOKEN}, {"name":"primary", "value":TOKEN},
        ]}),
    )
    .await;
    other["revision"] = json!(2);
    other["fields"][0]["hasValue"] = json!(false);
    other["fields"][1]["hasValue"] = json!(false);
    let empty = save(
        &operator,
        &daemon,
        json!({"kind":"custom", "name":"Metadata only", "fields":[{"name":"key"}]}),
    )
    .await;
    let bot = daemon.create(&operator).await;
    let bot = bot_id(&bot);
    let mut events = daemon.events(&operator, bot, 0).await;
    let mut reply = ReplyStream::new(daemon.send(&operator, bot, "Use the stored token.").await);
    let request = auth(upstream.url("/status"), "GET", handle);
    tool(provider.next().await, 1, HTTP, request.clone()).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    std::fs::remove_file(&key).unwrap();

    let clear_url = format!("{}/api/credential-vault/clear-secret-values", daemon.url);
    let confirmation = json!({"confirm":"key_lost"});
    for request in [
        browser.post(&clear_url),
        browser.post(&clear_url).bearer_auth(&device),
    ] {
        let denied = request.json(&confirmation).send().await.unwrap();
        assert_eq!(
            settings_json(denied, StatusCode::UNAUTHORIZED).await["code"],
            "device_operator_token_required",
        );
    }
    for body in [json!({}), json!({"confirm":true})] {
        let rejected = operator.post(&clear_url).json(&body).send().await.unwrap();
        let status = rejected.status();
        assert!(matches!(
            status,
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
        ));
        assert_eq!(
            settings_json(rejected, status).await["code"],
            "request_invalid",
        );
    }
    let before = operator.get(get_url(&daemon)).send().await.unwrap();
    assert_eq!(settings_json(before, StatusCode::OK).await, gated);
    for _ in 0..2 {
        let cleared = operator
            .post(&clear_url)
            .json(&confirmation)
            .send()
            .await
            .unwrap();
        assert_eq!(cleared.status(), StatusCode::NO_CONTENT);
        assert_eq!(cleared.headers()["cache-control"], "no-store");
        assert!(cleared.bytes().await.unwrap().is_empty());
    }
    assert!(
        !key.exists(),
        "clearing must work without provisioning a key"
    );
    let stale = approval(&mut events).await;
    assert_eq!(stale["id"], pending["id"]);
    assert_eq!(stale["status"], "stale");
    let approve_url = |daemon: &Daemon, id: &Value| {
        format!(
            "{}/bots/{bot}/approvals/{}",
            daemon.url,
            id.as_str().unwrap()
        )
    };
    let rejected = operator
        .post(approve_url(&daemon, &pending["id"]))
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::CONFLICT);
    let call = provider.next().await;
    assert!(latest_result(&call).contains("vault_approval_denied_or_stale"));
    assert!(upstream.take().is_empty());
    chat_reply(call, &mut reply, "The approval expired.").await;

    let mut expected = gated.clone();
    expected["revision"] = json!(2);
    expected["fields"][1]["hasValue"] = json!(false);
    let response = operator
        .get(format!("{}/settings/credential-vault", daemon.url))
        .send()
        .await
        .unwrap();
    let list = settings_json(response, StatusCode::OK).await;
    let credentials = list.as_array().unwrap();
    assert_eq!(credentials.len(), 3);
    assert!(credentials.contains(&expected));
    assert!(credentials.contains(&other));
    assert!(credentials.contains(&empty));
    let conversation = daemon.read(&operator, bot).await;
    daemon.stop().await;

    let replacement_key = [0x37; 32];
    std::fs::write(&key, replacement_key).unwrap();
    let daemon = Daemon::start_with_model(&db, &provider, MODEL_ID).await;
    assert_eq!(daemon.read(&operator, bot).await, conversation);
    let replacement_token = super::vault_settings::SECRETS[4];
    let refill = json!({"revision":2,"fields":[{"name":"token","value":replacement_token}]});
    let mut stale_edit = refill.clone();
    stale_edit["revision"] = gated["revision"].clone();
    let rejected = operator
        .patch(get_url(&daemon))
        .json(&stale_edit)
        .send()
        .await
        .unwrap();
    assert_eq!(
        settings_json(rejected, StatusCode::CONFLICT).await["code"],
        "vault_revision_conflict",
    );
    let response = operator
        .patch(get_url(&daemon))
        .json(&refill)
        .send()
        .await
        .unwrap();
    let refilled = settings_json(response, StatusCode::OK).await;
    assert_eq!(refilled["revision"], 3);
    assert_eq!(refilled["fields"], gated["fields"]);
    assert_eq!(std::fs::read(&key).unwrap(), replacement_key.as_slice());

    let mut events = daemon.events(&operator, bot, 0).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&operator, bot, "Use the replacement token.")
            .await,
    );
    tool(provider.next().await, 1, HTTP, request).await;
    let pending = loop {
        let event = approval(&mut events).await;
        if event["status"] == "pending" && event["id"] != stale["id"] {
            break event;
        }
    };
    let accepted = operator
        .post(approve_url(&daemon, &pending["id"]))
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let call = provider.next().await;
    assert_eq!(
        serde_json::from_str::<Value>(latest_result(&call)).unwrap()["status"],
        200
    );
    let hits = upstream.take();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].headers["x-private-token"], replacement_token);
    chat_reply(call, &mut reply, "The replacement token worked.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn dispatches_bound_http_and_scrubs_model_events_history_and_logs() {
    let rejected = Server::start(0).await;
    let upstream = Server::start(rejected.port).await;
    let proxy = Server::start(0).await;
    let origin = format!("http://localhost:{}", upstream.port);
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
    let mut command = settings_command(&db, &provider);
    let proxy_url = proxy.url("");
    command
        .arg("--file-logs")
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", MODEL_ID)
        .env("METHEUS_AGENT_OBSERVATION_MESSAGE_TOKENS", "180")
        .env("HTTP_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("all_proxy", &proxy_url)
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1");
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut input = api_token("Demo token", &origin);
    input["allowInQuery"] = json!(true);
    input["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"literal", "value":LITERAL}));
    let saved = save(&client, &daemon, input).await;
    let handle = saved["handle"].as_str().unwrap();
    let placeholder = field(handle, "token");
    let request = format!(
        "Check the bound demo endpoint. {}",
        "Record the outcome of the integration check. ".repeat(80)
    );
    let mut stream = ReplyStream::new(daemon.send(&client, bot, &request).await);
    let call = provider.next().await;
    let call = unavailable(&mut provider, call, "shell").await;
    // The original query remains in this model's call pair, never in results or logs.
    let private_query = "private-lookup-fixture";
    let (call, unrelated) = search(
        &mut provider,
        call,
        "unknown",
        json!({"query":private_query}),
    )
    .await;
    assert_eq!(unrelated["status"], "no_match");
    assert!(!unrelated.to_string().contains(private_query));
    assert_secret_free(unrelated.to_string().as_bytes());
    let call = load_native(&mut provider, call, LIST).await;
    assert!(tool_definition(&call, HTTP).is_none());
    let (call, listed) = call_tool(
        &mut provider,
        call,
        1,
        LIST,
        json!({"filter":"DeMO account"}),
    )
    .await;
    let entries = listed["credentials"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["handle"], handle);
    assert_eq!(entries[0]["allowedHosts"], json!([origin]));
    assert_eq!(
        entries[0]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["name"] == "header_name")
            .unwrap()["value"],
        "X-Private-Token"
    );
    assert!(entries[0].get("revision").is_none());
    assert_eq!(listed["truncated"], false);

    let mut args = auth(
        format!("{origin}/large?inline={placeholder}"),
        "POST",
        handle,
    );
    args["headers"]["Authorization"] = json!(format!("Bearer {placeholder}"));
    args["headers"]["Cookie"] = json!("fixture-request-cookie");
    args["headers"]["Proxy-Authorization"] = json!("fixture-request-proxy");
    args["body"] = json!(format!("payload {}", field(handle, "literal")));
    args["query"] = json!({"token": placeholder});
    args["purpose"] = json!("Checking report availability");
    let call = load_native(&mut provider, call, HTTP).await;
    let loaded = call.body["tools"].to_string();
    let (call, output) = call_tool(&mut provider, call, 2, HTTP, args.clone()).await;
    let (mut call, recent) = search(
        &mut provider,
        call,
        "recent",
        json!({"query":"", "summaries_only":true}),
    )
    .await;
    assert_eq!(recent["candidates"][0]["target"], HTTP);
    assert_eq!(recent["candidates"][1]["target"], LIST);
    assert_eq!(call.body["tools"].to_string(), loaded);
    let recent = recent.to_string();
    assert_secret_free(recent.as_bytes());
    for private in [
        handle,
        private_query,
        &origin,
        "Demo token",
        "fixture-request-cookie",
        "DeMO account",
    ] {
        assert!(!recent.contains(private));
    }
    let hits = upstream.take();
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(hit.method, "POST");
    assert_eq!(hit.uri.path(), "/large");
    assert!(!format!("{:?}", hit.headers).contains("Checking report availability"));
    assert!(hit.headers["x-private-token"] == TOKEN);
    assert!(hit.headers["authorization"] == format!("Bearer {TOKEN}"));
    assert!(hit.body.as_ref() == format!("payload {LITERAL}").as_bytes());
    let query: Vec<_> = url::form_urlencoded::parse(hit.uri.query().unwrap().as_bytes()).collect();
    assert!(
        query
            .iter()
            .map(|(key, value)| (key.as_ref(), value.as_ref()))
            .eq([("inline", TOKEN), ("token", TOKEN)])
    );
    let original = call
        .chat_messages()
        .iter()
        .find_map(|message| {
            message["tool_calls"]
                .as_array()?
                .iter()
                .find(|tool| tool["id"] == "call_fixture_2")
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(original["function"]["arguments"].as_str().unwrap()).unwrap(),
        args
    );
    assert_eq!(output["status"], 200);
    assert_eq!(output["truncated"], true);
    let text = output["untrusted_content"]["text"].as_str().unwrap();
    assert_eq!(text.len(), 24 * 1024);
    assert!(text.starts_with("[redacted]\n[redacted]"));
    assert_eq!(
        output["request"]["header_names"],
        json!(vec!["[redacted]"; 4])
    );
    assert!(
        output["untrusted_content"]["headers"]
            .as_array()
            .unwrap()
            .contains(&json!(["x-upstream-echo", "[redacted]"]))
    );
    assert!(!output.to_string().contains("fixture-private-cookie"));

    for (index, path, expected) in [
        (3, "/other-host", "redirect_origin_refused"),
        (4, "/other-port", "redirect_origin_refused"),
        (5, "/chain/0", ""),
        (6, "/chain/6", "redirect_limit"),
        (7, "/binary", ""),
        (8, "/broken", "http_transport_failed"),
    ] {
        let (next, value) = call_tool(
            &mut provider,
            call,
            index,
            HTTP,
            auth(format!("{origin}{path}"), "GET", handle),
        )
        .await;
        call = next;
        let hits = upstream.take();
        if path.starts_with("/chain/") {
            assert_eq!(hits.len(), 6);
            assert!(
                hits.iter()
                    .all(|hit| hit.headers["x-private-token"] == TOKEN)
            );
        } else {
            assert_eq!(hits.len(), 1);
        }
        if expected.is_empty() {
            assert_eq!(value["status"], 200);
        } else {
            assert_eq!(value["code"], expected);
        }
        match path {
            "/other-host" => assert_eq!(
                value["untrusted_redirect_target"],
                json!({"scheme":"http", "host":"127.0.0.1", "port":upstream.port})
            ),
            "/other-port" => assert_eq!(
                value["untrusted_redirect_target"],
                json!({"scheme":"http", "host":"localhost", "port":rejected.port})
            ),
            "/binary" => assert!(value["untrusted_content"]["omitted"].is_string()),
            _ => {}
        }
    }
    assert!(proxy.take().is_empty());
    assert!(rejected.take().is_empty());
    let current = client
        .get(format!("{}/settings/credential-vault/{handle}", daemon.url))
        .send()
        .await
        .unwrap();
    let current = settings_json(current, StatusCode::OK).await;
    assert!(current["lastUsedAt"].is_string());
    assert_eq!(current["revision"], saved["revision"]);
    chat_reply(
        call,
        &mut stream,
        "Checked the bound demo endpoint and received redacted results.",
    )
    .await;

    let mut events = daemon.events(&client, bot, 0).await;
    loop {
        let (name, data) = tokio::time::timeout(DEADLINE, events.next())
            .await
            .unwrap()
            .unwrap();
        assert_secret_free(data.to_string().as_bytes());
        assert_ne!(data["kind"], "tool");
        if name == "committed" {
            break;
        }
        assert_ne!(name, "approval");
    }
    let history = daemon.read(&client, bot).await;
    assert_secret_free(history.to_string().as_bytes());
    // Push the completed exchange into the observer's input window.
    let longer = "The demo endpoint returned redacted results. ".repeat(190);
    let mut followup = ReplyStream::new(daemon.send(&client, bot, &longer).await);
    let mut observed = false;
    loop {
        let call = provider.next().await;
        assert_secret_free(call.body.to_string().as_bytes());
        if call.is_observation() || call.is_reflection() {
            observed |= call
                .body
                .to_string()
                .contains("Check the bound demo endpoint");
            call.text("The demo endpoint returned redacted results.")
                .await;
        } else {
            chat_reply(call, &mut followup, "The demo results are recorded.").await;
            break;
        }
    }
    if !observed {
        let call = provider.next().await;
        assert!(call.is_observation());
        assert!(
            call.body
                .to_string()
                .contains("Check the bound demo endpoint")
        );
        assert_secret_free(call.body.to_string().as_bytes());
        call.text("The demo endpoint returned redacted results.")
            .await;
    }
    let sqlite = rusqlite::Connection::open(&db).unwrap();
    let observations = tokio::time::timeout(DEADLINE, async {
        loop {
            let text: Option<String> = sqlite
                .query_row(
                    "SELECT group_concat(text, char(10)) FROM memory_observations",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            if let Some(text) = text {
                break text;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the observation was stored");
    assert_secret_free(observations.as_bytes());
    daemon.stop().await;
    let log = std::fs::read(daemon_home(&db).join("logs/agent-daemon.log")).unwrap();
    assert_secret_free(&log);
    let log = String::from_utf8(log).unwrap();
    for private in [
        handle,
        private_query,
        "fixture-request-cookie",
        "fixture-request-proxy",
        "DeMO account",
    ] {
        assert!(!log.contains(private));
    }
    let mut http_activity = log
        .lines()
        .filter(|line| line.contains("activity_name=\"http_request\""));
    assert!(
        http_activity
            .clone()
            .any(|line| line.contains("Activity started"))
    );
    assert!(http_activity.any(|line| {
        line.contains("Activity completed") && line.contains("terminal_status=\"completed\"")
    }));
    assert!(
        !log.contains("/broken"),
        "activity logs must omit destination URLs"
    );
    let tools: i64 = sqlite
        .query_row(
            "SELECT count(*) FROM conversation_timeline WHERE kind = 'tool'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tools, 0);
    let source: String = sqlite
        .query_row(
            "SELECT group_concat(text, char(10)) FROM conversation_messages",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(source.contains("Checked the bound demo endpoint"));
    assert_secret_free(source.as_bytes());
}

#[tokio::test]
async fn refuses_ineligible_templates_atomically_and_bounds_metadata() {
    let server = Server::start(0).await;
    let origin = server.url("");
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut command = settings_command(&db, &provider);
    command
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", MODEL_ID);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let mut token = api_token("Alpha", &origin);
    token["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"invalid", "value":BAD_HEADER}));
    let saved = save(&client, &daemon, token).await;
    let handle = saved["handle"].as_str().unwrap();
    let secret = field(handle, "token");
    let unbound = save(
        &client,
        &daemon,
        json!({"kind":"custom", "name":"Shell only", "fields":[{"name":"token", "value":TOKEN}]}),
    )
    .await;
    let unbound = unbound["handle"].as_str().unwrap();
    let other = save(
        &client,
        &daemon,
        api_token("Different port", "http://127.0.0.1:1"),
    )
    .await;
    let other = other["handle"].as_str().unwrap();
    for i in 0..51 {
        save(
            &client,
            &daemon,
            json!({"kind":"custom", "name":format!("Batch sample {i:02}")}),
        )
        .await;
    }
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Inspect the demo vault.").await);
    let call = provider.next().await;
    let (mut call, output) = call_tool(
        &mut provider,
        call,
        1,
        LIST,
        json!({"filter":"batch sample"}),
    )
    .await;
    assert_eq!(output["credentials"].as_array().unwrap().len(), 50);
    assert_eq!(output["truncated"], true);
    let nominal = auth(format!("{origin}/destination"), "POST", handle);
    let cases = [
        (
            "invalid_url",
            "url",
            json!(format!("http://{secret}/destination")),
        ),
        (
            "invalid_placeholder_location",
            "url",
            json!(format!("{origin}/{secret}")),
        ),
        (
            "invalid_placeholder_location",
            "url",
            json!(format!("{origin}/destination?{secret}=value")),
        ),
        (
            "credential_query_disallowed",
            "query",
            json!({"token":secret}),
        ),
        (
            "invalid_header",
            "headers",
            json!({"x-demo":field(handle,"invalid")}),
        ),
        ("invalid_header", "headers", json!({"host":secret})),
        (
            "credential_handles_mismatch",
            "credentials",
            json!([handle, other]),
        ),
        ("credential_handles_mismatch", "credentials", json!([other])),
    ];
    for (index, (code, key, value)) in cases.into_iter().enumerate() {
        let mut input = nominal.clone();
        input[key] = value;
        let (next, outcome) = call_tool(&mut provider, call, index + 2, HTTP, input).await;
        call = next;
        assert_eq!(outcome["code"], code, "case {index}");
    }
    for (index, other) in [unbound, other].into_iter().enumerate() {
        let mut input = nominal.clone();
        input["credentials"] = json!([handle, other]);
        input["body"] = json!(field(other, "token"));
        let (next, outcome) = call_tool(&mut provider, call, index + 10, HTTP, input).await;
        call = next;
        assert_eq!(outcome["code"], "credential_host_mismatch");
    }
    assert!(server.take().is_empty());
    let current = client
        .get(format!("{}/settings/credential-vault/{handle}", daemon.url))
        .send()
        .await
        .unwrap();
    assert!(settings_json(current, StatusCode::OK).await["lastUsedAt"].is_null());
    chat_reply(call, &mut stream, "The ineligible requests were refused.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn oversized_legacy_metadata_stays_editable_without_growing_and_is_skipped_by_vault_list() {
    let upstream = Server::start(0).await;
    let rotated_token = "fixture-rotated-legacy-token";
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let mut command = settings_command(&db, &provider);
    command
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", MODEL_ID);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let settings = format!("{}/settings/credential-vault", daemon.url);
    // JSON escaping makes this exceed the budget even though the input text is smaller.
    let description = "\"".repeat(13 * 1024);
    let response = client
        .post(&settings)
        .json(&json!({"kind":"custom", "name":"Rejected", "description":description}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        settings_json(response, StatusCode::BAD_REQUEST).await["code"],
        "vault_metadata_too_large"
    );

    let legacy = save(&client, &daemon, api_token("Legacy", &upstream.url(""))).await;
    let legacy_handle = legacy["handle"].as_str().unwrap();
    let legacy_url = format!("{settings}/{legacy_handle}");
    let patch_legacy = |input: Value| client.patch(&legacy_url).json(&input).send();
    let current = save(&client, &daemon, json!({"kind":"custom", "name":"Current"})).await;
    let current_url = format!("{settings}/{}", current["handle"].as_str().unwrap());
    let response = client
        .patch(&current_url)
        .json(&json!({"description":description}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        settings_json(response, StatusCode::BAD_REQUEST).await["code"],
        "vault_metadata_too_large"
    );
    let response = client.get(current_url).send().await.unwrap();
    assert_eq!(settings_json(response, StatusCode::OK).await, current);

    // Simulate data saved before the entry limit, ordered before the ordinary entry.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE vault_credentials SET metadata = json_set(metadata, '$.description', ?1),
             created_at = '1970-01-01T00:00:00Z' WHERE handle = ?2",
            rusqlite::params![description, legacy_handle],
        )
        .unwrap();

    let response = patch_legacy(json!({
        "revision": 1, "fields": [{"name":"token", "value":rotated_token}]
    }))
    .await
    .unwrap();
    let rotated = settings_json(response, StatusCode::OK).await;
    assert_eq!(rotated["revision"], 2);
    assert_eq!(rotated["fields"], legacy["fields"]);

    let response = patch_legacy(json!({
        "description": format!("{description}x"), "requireApprovalOnUse": true
    }))
    .await
    .unwrap();
    assert_eq!(
        settings_json(response, StatusCode::BAD_REQUEST).await["code"],
        "vault_metadata_too_large"
    );
    let response = client.get(&legacy_url).send().await.unwrap();
    assert_eq!(settings_json(response, StatusCode::OK).await, rotated);

    let response = patch_legacy(json!({
        "revision": 2, "name": "Edited", "requireApprovalOnUse": true
    }))
    .await
    .unwrap();
    let edited = settings_json(response, StatusCode::OK).await;
    assert_eq!(edited["name"], "Edited");
    assert_eq!(edited["requireApprovalOnUse"], true);
    assert_eq!(edited["revision"], 3);

    let response = patch_legacy(json!({"revision":3, "requireApprovalOnUse":false}))
        .await
        .unwrap();
    let edited = settings_json(response, StatusCode::OK).await;
    assert_eq!(edited["requireApprovalOnUse"], false);
    assert_eq!(edited["revision"], 4);
    assert_eq!(edited["description"], description);

    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "List my vault.").await);
    let call = provider.next().await;
    let (call, output) = call_tool(&mut provider, call, 1, LIST, json!({})).await;
    let entries = output["credentials"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["handle"], current["handle"]);
    assert_eq!(output["truncated"], true);
    let (call, output) = call_tool(
        &mut provider,
        call,
        2,
        HTTP,
        auth(upstream.url("/legacy"), "GET", legacy_handle),
    )
    .await;
    assert_eq!(output["status"], 200);
    let hits = upstream.take();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].headers["x-private-token"] == rotated_token);
    chat_reply(
        call,
        &mut stream,
        "The current entry remains available and the rotated token works.",
    )
    .await;
    daemon.stop().await;
}

#[tokio::test]
async fn correction_keeps_a_readable_http_500_mutation_outcome_unknown() {
    let server = Server::start(0).await;
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(
        &directory.path().join(".metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let client = http_client();
    let credential = save(&client, &daemon, api_token("Reports", &server.url(""))).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let prompt = "Submit the weekly report.";
    let mut initial = ReplyStream::new(daemon.send(&client, id, prompt).await);
    provider
        .next()
        .await
        .tools(&[(
            "post",
            "task",
            json!({"description":"Weekly report", "prompt":prompt, "tools":[HTTP]}),
        )])
        .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    let target = super::work_control::task_id(&root, "Weekly report").to_owned();
    chat_reply(root, &mut initial, "Submitting the report.").await;
    let args = auth(
        server.url("/uncertain"),
        "POST",
        credential["handle"].as_str().unwrap(),
    );
    let (held, result) = call_tool(&mut provider, child, 1, HTTP, args).await;
    assert_eq!(result["status"], 500);
    assert!(result.to_string().contains("Readable upstream failure"));
    let change = "Pause the submission and check the receipt.";
    let mut correction = ReplyStream::new(daemon.send(&client, id, change).await);
    provider
        .next()
        .await
        .tools(&[(
            "change",
            "redirect_work",
            json!({"agent":target,"text":change,"evidence":change}),
        )])
        .await;
    chat_reply(
        provider.next().await,
        &mut correction,
        "Checking the receipt.",
    )
    .await;
    held.text("Previous plan.").await;
    let corrected = provider.next().await;
    let history = corrected.body["messages"].to_string();
    assert!(
        history.contains(change)
            && history.contains(
                "Outcome unknown for http_request. Verify external state before repeating."
            ),
        "{history}"
    );
    assert_eq!(server.take().len(), 1);
    corrected.text("Receipt needed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_card_response_requires_separate_approval_for_an_automatic_vault_credential() {
    check_card_approval(None).await;
}

#[tokio::test]
async fn a_report_only_follow_up_keeps_the_original_card_credential_review() {
    check_card_approval(Some("Identify the report to fetch.")).await;
}

async fn check_card_approval(brief: Option<&str>) {
    let server = Server::start(0).await;
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let credential = save(&client, &daemon, api_token("Reports", &server.url(""))).await;
    assert_eq!(credential["requireApprovalOnUse"], false);
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut events = daemon.events(&client, bot, 0).await;
    let mut reply = ReplyStream::new(daemon.send(&client, bot, "Ask what to do next.").await);
    tool(
        provider.next().await,
        1,
        "ask_question",
        json!({"questions": [{"id": "reports", "kind": "single", "prompt": "Use the reports token?",
            "options": [{"id": "use", "label": "Approve credential use"}, {"id": "skip", "label": "Skip"}]}]}),
    )
    .await;
    provider.next().await.finish().await;
    let card = reply.expect("committed").await;
    let response = client
        .post(format!("{}/bots/{bot}/card-responses", daemon.url))
        .json(&json!({"requestId": uuid::Uuid::new_v4(),
            "card": {"messageId": card["id"], "cardId": card["cards"][0]["id"]},
            "selection": {"questionId": "reports", "optionId": "use"},
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let mut call = provider.next().await;
    if let Some(brief) = brief {
        assert_eq!(events.until("committed").await["id"], card["id"]);
        tool(
            call,
            2,
            "task",
            json!({
                "description": "Reports", "prompt": brief, "tools": [HTTP],
            }),
        )
        .await;
        let (root, child) = provider.delegated_calls(brief).await;
        let agent = root.started_agent().to_owned();
        root.text("Checking the report.").await;
        events.until("committed").await;
        child.text("The weekly report is available.").await;
        let report = provider.next().await;
        assert!(report.last_message().to_string().contains("weekly report"));
        let follow_up = "Fetch the weekly report.";
        tool(
            report,
            3,
            "message",
            json!({"agent":agent, "text":follow_up}),
        )
        .await;
        let (root, child) = provider.delegated_calls(follow_up).await;
        root.text("Fetching the weekly report.").await;
        assert_eq!(
            events.until("committed").await["text"],
            "Fetching the weekly report."
        );
        call = child;
    }
    tool(
        call,
        4,
        HTTP,
        auth(
            server.url("/report"),
            "GET",
            credential["handle"].as_str().unwrap(),
        ),
    )
    .await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["tool"], HTTP);
    assert!(server.take().is_empty());
    let response = client
        .post(format!(
            "{}/bots/{bot}/approvals/{}",
            daemon.url,
            pending["id"].as_str().unwrap()
        ))
        .json(&json!({"decision": "deny"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let result = provider.next().await;
    assert!(latest_result(&result).contains("vault_approval_denied_or_stale"));
    assert!(server.take().is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn retry_after_restart_recognizes_http_defaults_before_credential_substitution() {
    let server = Server::start(0).await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = Daemon::start_with_model(&db, &provider, MODEL_ID).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut input = api_token("First", &server.url(""));
    input["allowInQuery"] = json!(true);
    let first = save(&client, &daemon, input.clone()).await;
    input["name"] = json!("Second");
    let second = save(&client, &daemon, input).await;
    let request = |handle: &str| {
        json!({
            "method":"POST", "credentials":[handle],
            "url":server.url(&format!("/submit?token={}", field(handle, "token")))
        })
    };
    let handle = first["handle"].as_str().unwrap();
    let original = request(handle);
    let stream = ReplyStream::new(daemon.send(&client, bot, "Post the update.").await);
    let call = provider.next().await;
    let (held, result) = call_tool(&mut provider, call, 1, HTTP, original.clone()).await;
    assert_eq!(result["status"], 200);
    assert_eq!(server.take().len(), 1);
    let message = daemon.read(&client, bot).await["messages"][0]["id"]
        .as_i64()
        .unwrap();
    daemon.stop().await;
    drop((held, stream));

    let daemon = Daemon::start_with_model(&db, &provider, MODEL_ID).await;
    let rotated = client.patch(format!("{}/settings/credential-vault/{handle}", daemon.url))
        .json(&json!({"revision":first["revision"], "fields":[{"name":"token","value":"rotated-token"}]}))
        .send().await.unwrap();
    settings_json(rotated, StatusCode::OK).await;
    let mut events = daemon.events(&client, bot, 0).await;
    let retry = client
        .post(format!("{}/bots/{bot}/work/{message}/retry", daemon.url))
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), StatusCode::ACCEPTED);
    let mut call = provider.next().await;
    let brief = call.last_message()["content"].to_string();
    assert!(brief.contains(HTTP), "{brief}");
    assert!(!brief.contains(handle) && !brief.contains("/submit"));
    assert_no_echoes(brief.as_bytes());
    for (index, (key, value)) in [
        ("method", json!("PATCH")),
        (
            "url",
            json!(server.url(&format!("/elsewhere?token={}", field(handle, "token")))),
        ),
        ("headers", json!({"X-Report":"draft"})),
        ("query", json!({"format":"text"})),
        ("body", json!("")),
        ("body", json!("payload")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut changed = original.clone();
        changed[key] = value;
        let (next, result) = call_tool(&mut provider, call, index + 2, HTTP, changed).await;
        assert_eq!(result["status"], 200, "changed {key}");
        assert_eq!(server.take().len(), 1);
        call = next;
    }
    let (call, result) = call_tool(
        &mut provider,
        call,
        8,
        HTTP,
        request(second["handle"].as_str().unwrap()),
    )
    .await;
    assert_eq!(result["status"], 200);
    assert_eq!(server.take().len(), 1);
    let mut repeated = original;
    repeated["headers"] = json!({});
    repeated["query"] = json!({});
    repeated["body"] = Value::Null;
    tool(call, 9, HTTP, repeated).await;
    let pending = tokio::select! {
        pending = approval(&mut events) => pending,
        _ = provider.next() => panic!("equivalent request ran without confirmation"),
    };
    assert_eq!(pending["outcomeUnknown"], true);
    assert!(server.take().is_empty());
    assert_no_echoes(pending.to_string().as_bytes());
    assert!(!pending.to_string().contains("rotated-token"));
    daemon.stop().await;
}

#[tokio::test]
async fn interactive_http_requires_fresh_approval_for_the_entire_credential_set() {
    let server = Server::start(0).await;
    let other = Server::start(0).await;
    let origin = server.url("");
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut command = settings_command(&db, &provider);
    command
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", MODEL_ID);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    set_permissions(&daemon, json!({"mode":"run_all", "alwaysAsk":[], "allowWithoutAsking":["Allow all HTTP requests."]})).await;
    let mut gated = api_token("Demo token", &origin);
    gated["requireApprovalOnUse"] = json!(true);
    let gated = save(&client, &daemon, gated).await;
    let gated = gated["handle"].as_str().unwrap();
    let second = save(
        &client,
        &daemon,
        json!({"kind":"custom", "name":"Demo payload", "allowedHosts":[origin],
        "fields":[{"name":"payload", "value":LITERAL}]}),
    )
    .await;
    let second = second["handle"].as_str().unwrap();
    let wrong_host = save(
        &client,
        &daemon,
        api_token("Other destination", &other.url("")),
    )
    .await;
    let wrong_host = wrong_host["handle"].as_str().unwrap();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut events = daemon.events(&client, bot, 0).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot, "Post to the bound demo endpoint.")
            .await,
    );
    let mut request = auth(server.url("/destination"), "POST", gated);
    request["credentials"] = json!([gated, second]);
    request["body"] = json!(field(second, "payload"));
    let respond = |event: &Value, decision: &str| {
        client
            .post(format!(
                "{}/bots/{bot}/approvals/{}",
                daemon.url,
                event["id"].as_str().unwrap()
            ))
            .json(&json!({"decision": decision}))
            .send()
    };
    let second_url = format!("{}/settings/credential-vault/{second}", daemon.url);

    let mut call = provider.next().await;
    for (index, (handle, code)) in [
        ("vault:missing", "vault_credential_missing"),
        (wrong_host, "credential_host_mismatch"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut invalid = request.clone();
        invalid["credentials"] = json!([gated, handle]);
        invalid["body"] = json!(field(handle, "token"));
        let (next, result) = call_tool(&mut provider, call, index + 1, HTTP, invalid).await;
        assert_eq!(result["code"], code);
        assert!(server.take().is_empty() && other.take().is_empty());
        call = next;
    }
    let call = load_native(&mut provider, call, HTTP).await;
    tool(call, 3, HTTP, request.clone()).await;
    let denied = approval(&mut events).await;
    assert_eq!(denied["status"], "pending");
    assert_eq!(denied["tool"], HTTP);
    assert_eq!(denied["target"], origin);
    let detail = &denied["credentialDetail"];
    assert_eq!(detail["method"], "POST");
    assert_eq!(detail["targetHost"], format!("127.0.0.1:{}", server.port));
    assert_eq!(
        detail["credentialLabels"],
        json!(["Demo payload", "Demo token"])
    );
    assert_eq!(detail["fieldNames"], json!(["payload", "token"]));
    assert_eq!(detail["plaintextCommandAccess"], false);
    assert_secret_free(denied.to_string().as_bytes());
    assert!(server.take().is_empty());
    assert_eq!(
        respond(&denied, "deny").await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(approval(&mut events).await["status"], "denied");
    let call = provider.next().await;
    assert!(latest_result(&call).contains("vault_approval_denied_or_stale"));
    assert!(server.take().is_empty());
    chat_reply(call, &mut reply, "The request was denied.").await;

    // The HTTP deadline covers the entire SSE response. Resume at the last
    // approval each turn so unrelated turns don't share one deadline.
    events = daemon.events(&client, bot, events.cursor.unwrap()).await;
    let mut repeated = ReplyStream::new(
        daemon
            .send(&client, bot, "Try the same bound request again.")
            .await,
    );
    tool(provider.next().await, 1, HTTP, request.clone()).await;
    let retried = approval(&mut events).await;
    assert_eq!(retried["status"], "pending");
    assert_ne!(retried["id"], denied["id"]);
    assert_eq!(retried["credentialDetail"], *detail);
    assert!(server.take().is_empty());
    settings_json(
        client
            .patch(&second_url)
            .json(&json!({"name":"Renamed payload"}))
            .send()
            .await
            .unwrap(),
        StatusCode::OK,
    )
    .await;
    let stale = approval(&mut events).await;
    assert_eq!(stale["id"], retried["id"]);
    assert_eq!(stale["status"], "stale");
    assert_eq!(
        respond(&retried, "approve").await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let refused = provider.next().await;
    assert!(latest_result(&refused).contains("vault_approval_denied_or_stale"));
    chat_reply(
        refused,
        &mut repeated,
        "The credential changed before approval.",
    )
    .await;
    assert!(server.take().is_empty());

    events = daemon.events(&client, bot, events.cursor.unwrap()).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot, "Use the renamed demo credential.")
            .await,
    );
    tool(provider.next().await, 4, HTTP, request.clone()).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(
        pending["credentialDetail"]["credentialLabels"],
        json!(["Demo token", "Renamed payload"])
    );
    assert!(server.take().is_empty());
    assert_eq!(
        respond(&pending, "approve").await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let allowed = approval(&mut events).await;
    assert_eq!(allowed["id"], pending["id"]);
    assert_eq!(allowed["status"], "allowed");
    assert_eq!(allowed["credentialDetail"], pending["credentialDetail"]);
    assert_secret_free(allowed.to_string().as_bytes());
    let call = provider.next().await;
    assert_eq!(
        serde_json::from_str::<Value>(latest_result(&call)).unwrap()["status"],
        200
    );
    let hits = server.take();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].method, "POST");
    assert!(hits[0].headers["x-private-token"] == TOKEN);
    assert!(hits[0].body.as_ref() == LITERAL.as_bytes());

    tool(call, 5, HTTP, request).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(
        client.delete(&second_url).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let stale = approval(&mut events).await;
    assert_eq!(stale["id"], pending["id"]);
    assert_eq!(stale["status"], "stale");
    assert_eq!(
        respond(&pending, "approve").await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let call = provider.next().await;
    assert!(latest_result(&call).contains("vault_approval_denied_or_stale"));
    assert!(server.take().is_empty());
    chat_reply(
        call,
        &mut reply,
        "The deleted credential could not be used.",
    )
    .await;

    events = daemon.events(&client, bot, events.cursor.unwrap()).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot, "Delegate the demo request.")
            .await,
    );
    tool(
        provider.next().await,
        6,
        "task",
        json!({"description":"Post demo", "prompt":"Send one bound demo request."}),
    )
    .await;
    let (one, two) = (provider.next().await, provider.next().await);
    let (root, child) = if one.last_message()["role"] == "tool" {
        (one, two)
    } else {
        (two, one)
    };
    let child_id = root.started_agent().to_owned();
    tool(
        child,
        7,
        HTTP,
        auth(server.url("/destination"), "POST", gated),
    )
    .await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    chat_reply(
        root,
        &mut reply,
        "The demo request is waiting for approval.",
    )
    .await;
    events = daemon.events(&client, bot, events.cursor.unwrap()).await;
    let stop = "Stop the demo request.";
    let mut reply = ReplyStream::new(daemon.send(&client, bot, stop).await);
    tool(
        provider.next().await,
        8,
        "stop_work",
        json!({"agent":child_id, "evidence":stop}),
    )
    .await;
    let stale = approval(&mut events).await;
    assert_eq!(stale["id"], pending["id"]);
    assert_eq!(stale["status"], "stale");
    assert_eq!(
        respond(&pending, "approve").await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert!(server.take().is_empty());
    chat_reply(
        provider.next().await,
        &mut reply,
        "The demo request was stopped.",
    )
    .await;
    daemon.stop().await;
}

#[tokio::test]
async fn unattended_runs_retain_credential_failures_until_a_run_uses_current_settings() {
    use super::scheduled_tasks::wait_for_failures;

    let server = Server::start(0).await;
    let origin = server.url("");
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let mut command = settings_command(&db, &provider);
    command
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", MODEL_ID);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let mut gated = api_token("Needs approval", &origin);
    gated["requireApprovalOnUse"] = json!(true);
    let gated = save(&client, &daemon, gated).await;
    let gated = gated["handle"].as_str().unwrap();
    let normal = save(&client, &daemon, api_token("Ready", &origin)).await;
    let normal = normal["handle"].as_str().unwrap();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let request = "Use webhooks to check the demo endpoint.";
    let mut hooks = Vec::new();
    for permission_mode in ["normal", "read_only"] {
        let (mut reply, call, saved) = chat_tool(&daemon, &client, bot, &mut provider, request,
            json!({"action":"create", "name":format!("Demo {permission_mode}"), "instructions":"Check the bound demo endpoint.", "evidence":request,
                "trigger":{"kind":"webhook"}, "permissionMode":permission_mode, "reportingMode":"new_findings"})).await;
        chat_reply(call, &mut reply, "The demo webhook is ready.").await;
        let plan = saved["plan"]["id"].as_str().unwrap();
        let hook: Value = client
            .get(format!(
                "{}/bots/{bot}/scheduled-tasks/{plan}/webhook",
                daemon.url
            ))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        hooks.push(hook);
    }
    daemon.stop().await;
    let daemon = Daemon::start_with_model(&db, &provider, MODEL_ID).await;
    let fire = |hook: &Value| {
        client
            .post(format!("{}{}", daemon.url, hook["path"].as_str().unwrap()))
            .bearer_auth(hook["token"].as_str().unwrap())
            .json(&json!({"event":"demo"}))
            .send()
    };
    let paired = pair(&daemon, &client, "Vault demo notifications").await;
    let url = server.url("/destination");
    assert_eq!(
        fire(&hooks[0]).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let call = provider.next().await;
    let (call, result) = call_tool(
        &mut provider,
        call,
        1,
        HTTP,
        auth(url.clone(), "GET", normal),
    )
    .await;
    assert_eq!(result["status"], 200);
    call.text(r#"{"findings":[]}"#).await;
    assert_eq!(server.take().len(), 1);

    assert_eq!(
        fire(&hooks[1]).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let call = provider.next().await;
    let call = load_native(&mut provider, call, LIST).await;
    let call = load_native(&mut provider, call, HTTP).await;
    let (mut call, output) =
        call_tool(&mut provider, call, 1, LIST, json!({"filter":"Ready"})).await;
    assert_eq!(output["credentials"][0]["handle"], normal);
    for (index, method) in ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"]
        .into_iter()
        .enumerate()
    {
        let (next, outcome) = call_tool(
            &mut provider,
            call,
            index + 2,
            HTTP,
            auth(url.clone(), method, normal),
        )
        .await;
        call = next;
        if matches!(method, "GET" | "HEAD") {
            assert_eq!(outcome["status"], 200);
        } else {
            assert_eq!(outcome["code"], "READ_ONLY_REFUSAL");
        }
    }
    let hits = server.take();
    assert_eq!(
        hits.iter()
            .map(|hit| hit.method.as_str())
            .collect::<Vec<_>>(),
        ["GET", "HEAD"]
    );
    let before = daemon.snapshot(&client, bot).await;
    let notifications = super::unauthenticated_client();
    let mut global = ReplyStream::new(
        notifications
            .get(format!("{}/conversations/events", daemon.url))
            .bearer_auth(&paired)
            .send()
            .await
            .unwrap(),
    );
    sync_event(&mut global, "caught_up").await;
    let unavailable = save(&client, &daemon, api_token("Old account", &origin)).await;
    let missing = unavailable["handle"].as_str().unwrap();
    let deleted = client
        .delete(format!(
            "{}/settings/credential-vault/{missing}",
            daemon.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    for (index, (handle, code)) in [
        (gated, "tool_vault_approval_required"),
        (missing, "tool_vault_credential_missing"),
        (
            "ephemeral:3781395a-231c-4c78-aa81-5dea42f56a2e",
            "tool_ephemeral_credential_unavailable",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        tool(call, 8, HTTP, auth(url.clone(), "GET", handle)).await;
        let notification = sync_event(&mut global, "device_notification").await;
        assert_eq!(notification["kind"], "actionable_failure");
        assert_eq!(notification["destination"], "scheduled_tasks");
        assert_eq!(notification["bot"], bot);
        assert!(notification.get("requestId").is_none());
        assert!(notification.get("toolId").is_none());
        let failures = wait_for_failures(&daemon, &client, bot, index + 1).await;
        assert_eq!(failures[0]["problem"]["code"], code);
        assert_eq!(failures[0]["settingsShortcut"], "credentials");
        assert!(server.take().is_empty());
        assert_eq!(
            daemon.snapshot(&client, bot).await["items"],
            before["items"]
        );
        assert_eq!(
            fire(&hooks[1]).await.unwrap().status(),
            StatusCode::ACCEPTED
        );
        call = provider.next().await;
    }

    let replacement = save(&client, &daemon, api_token("Replacement", &origin)).await;
    let eligible = replacement["handle"].as_str().unwrap();
    assert_ne!(eligible, missing);
    let (call, listed) = call_tool(
        &mut provider,
        call,
        1,
        LIST,
        json!({"filter":"Replacement"}),
    )
    .await;
    assert_eq!(listed["credentials"][0]["handle"], eligible);
    let (call, output) = call_tool(&mut provider, call, 2, HTTP, auth(url, "GET", eligible)).await;
    assert_eq!(output["status"], 200);
    call.text(r#"{"findings":[]}"#).await;
    wait_for_failures(&daemon, &client, bot, 0).await;
    let hits = server.take();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].method, "GET");
    assert_eq!(hits[0].headers["x-private-token"], TOKEN);
    let sqlite = rusqlite::Connection::open(&db).unwrap();
    let approval_events: i64 = sqlite
        .query_row(
            "SELECT count(*) FROM conversation_events WHERE name = 'approval'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(approval_events, 0);
    daemon.stop().await;
}

#[tokio::test]
async fn disabled_http_keeps_metadata_and_host_tools_available() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    provision_settings(&db);
    std::fs::write(
        daemon_home(&db).join("config.toml"),
        "listen_port = 0\nhost_tools_enabled = true\nhttp_request_enabled = false\n",
    )
    .unwrap();
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot, "Show the available local tools.")
            .await,
    );
    let call = provider.next().await;
    let call = unavailable(&mut provider, call, HTTP).await;
    let call = load_native(&mut provider, call, LIST).await;
    let call = load_native(&mut provider, call, "read").await;
    chat_reply(call, &mut reply, "Local tools are available.").await;
    daemon.stop().await;
}
