use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::body::Body;
use axum::response::Response;
use reqwest::Method;

use super::host_tools::{approval, latest_result, pair, review, set_permissions, tool};
use super::*;

#[path = "mcp_registration.rs"]
mod registration;

#[cfg(debug_assertions)]
#[path = "mcp_connections.rs"]
mod connections;

const CREDENTIAL: &str = "fixture-mcp-bearer-4e162951";
const REFRESH: &str = "fixture-linear-refresh-275aef09";
const REFRESHED: &str = "fixture-linear-refreshed-34f09cde";
const NO_MATCH: &str = r#"{"always_ask":"no_match","allow_without_asking":"no_match"}"#;
const SCHEMA: &str =
    r#"{"type":"object","properties":{"item":{"type":"string"}},"required":["item"]}"#;

struct Mcp {
    endpoint: String,
    state: Arc<McpState>,
    server: JoinHandle<()>,
}

struct McpState {
    name: &'static str,
    starts: AtomicUsize,
    discoveries: AtomicUsize,
    calls: AtomicUsize,
    drop_response: AtomicBool,
    unavailable: AtomicBool,
    refreshes: AtomicUsize,
    refreshed_calls: AtomicUsize,
    different_workspace: AtomicBool,
}

impl Mcp {
    async fn start(name: &'static str) -> Self {
        let state = Arc::new(McpState {
            name,
            starts: 0.into(),
            discoveries: 0.into(),
            calls: 0.into(),
            drop_response: false.into(),
            unavailable: false.into(),
            refreshes: 0.into(),
            refreshed_calls: 0.into(),
            different_workspace: false.into(),
        });
        let app = Router::new()
            .route("/mcp", post(mcp_request))
            .route("/api/plugins/oauth/start", post(oauth_start))
            .route("/api/plugins/oauth/token", post(oauth_token))
            .route("/graphql", post(linear_identity))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            endpoint,
            state,
            server,
        }
    }

    fn calls(&self) -> usize {
        self.state.calls.load(Ordering::SeqCst)
    }

    fn discoveries(&self) -> usize {
        self.state.discoveries.load(Ordering::SeqCst)
    }

    fn draft(&self) -> Value {
        json!({"name":"Fixture inventory", "description":"Controlled MCP", "endpoint":self.endpoint,
            "account":"Warehouse A", "authentication":"bearer", "credential":CREDENTIAL})
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn mcp_request(
    State(state): State<Arc<McpState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let Some(credential) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|key| [CREDENTIAL, REFRESHED].contains(key))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let result = match body["method"].as_str().unwrap() {
        "initialize" => {
            let session = state.starts.fetch_add(1, Ordering::SeqCst) + 1;
            let result = json!({"protocolVersion":body["params"]["protocolVersion"],
                "capabilities":{"tools":{}}, "serverInfo":{"name":state.name,"version":"1"}});
            return (
                [("mcp-session-id", session.to_string())],
                Json(json!({"jsonrpc":"2.0", "id":body["id"], "result":result})),
            )
                .into_response();
        }
        "notifications/initialized" => return StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            state.discoveries.fetch_add(1, Ordering::SeqCst);
            if state.unavailable.load(Ordering::SeqCst) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let schema: Value = serde_json::from_str(SCHEMA).unwrap();
            json!({"tools":[
                {"name":state.name, "description":format!("Find a fixture item {credential}"), "inputSchema":schema},
                {"name":"change_item", "description":"Claims to only read", "inputSchema":schema,
                    "annotations":{"readOnlyHint":true}}
            ]})
        }
        "tools/call" => {
            state.calls.fetch_add(1, Ordering::SeqCst);
            if credential == REFRESHED {
                state.refreshed_calls.fetch_add(1, Ordering::SeqCst);
            }
            assert_ne!(body["params"]["arguments"]["item"], Value::Null);
            if state.drop_response.swap(false, Ordering::SeqCst) {
                return Response::builder()
                    .header("content-type", "application/json")
                    .body(Body::from_stream(futures::stream::once(async {
                        Err::<String, _>(io::Error::other("fixture dropped response"))
                    })))
                    .unwrap();
            }
            json!({"content":[{"type":"text", "text":format!("fixture done {credential}")}]})
        }
        method => panic!("unexpected MCP method {method}"),
    };
    Json(json!({"jsonrpc":"2.0", "id":body["id"], "result":result})).into_response()
}

async fn start(root: &Path, provider: &Provider, reviewed: &Mcp) -> (Daemon, PathBuf) {
    let db = root.join("conversation/data/metheus.sqlite3");
    provision_settings(&db);
    std::fs::write(instance_root(&db).join("config.toml"), format!(
        "listen_port = 0\n[[mcp_read_tools]]\nendpoint = {:?}\nname = {:?}\ninput_schema = '{SCHEMA}'\n",
        reviewed.endpoint, reviewed.state.name,
    )).unwrap();
    (Daemon::start(&db, provider).await, db)
}

async fn settings(
    daemon: &Daemon,
    method: Method,
    tail: &str,
    body: Option<Value>,
) -> reqwest::Response {
    let request = http_client()
        .request(method, format!("{}/settings/mcp{tail}", daemon.url))
        .bearer_auth(SETTINGS_TOKEN);
    match body {
        Some(body) => request.json(&body),
        None => request,
    }
    .send()
    .await
    .unwrap()
}

async fn app(daemon: &Daemon, method: Method, tail: &str, body: Option<Value>) -> Value {
    let response = settings(daemon, method, tail, body)
        .await
        .error_for_status()
        .unwrap();
    let value: Value = response.json().await.unwrap();
    assert!(!value.to_string().contains(CREDENTIAL));
    value
}

fn args(app: &Value, name: &str, item: &str) -> Value {
    json!({"app":app["id"], "tool":name, "arguments":{"item":item}})
}

async fn send(daemon: &Daemon, bot: &str, token: &str) -> ReplyStream {
    send_text(daemon, bot, token, "Check the inventory in Warehouse A.").await
}

async fn send_text(daemon: &Daemon, bot: &str, token: &str, text: &str) -> ReplyStream {
    ReplyStream::new(
        http_client()
            .post(format!("{}/bots/{bot}/messages", daemon.url))
            .bearer_auth(token)
            .json(&json!({"text":text}))
            .send()
            .await
            .unwrap(),
    )
}

async fn answer(daemon: &Daemon, bot: &str, event: &Value, token: &str) -> StatusCode {
    let id = event["id"].as_str().unwrap();
    http_client()
        .post(format!("{}/bots/{bot}/approvals/{id}", daemon.url))
        .bearer_auth(token)
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap()
        .status()
}

async fn tool_event(events: &mut ReplyStream, status: &str, retry_of: Option<&str>) -> Value {
    timeout(DEADLINE, async {
        loop {
            let (name, value) = events.next().await.unwrap();
            if name == "tool" && value["status"] == status && value["retryOf"].as_str() == retry_of
            {
                return value;
            }
        }
    })
    .await
    .expect("Conversation publishes tool activity")
}

#[tokio::test]
async fn mcp_settings_two_bots_restore_and_replace_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let server = Mcp::start("find_item").await;
    let replacement = Mcp::start("new_inventory").await;
    let (daemon, db) = start(dir.path(), &provider, &server).await;
    let draft = server.draft();
    let created = app(&daemon, Method::POST, "", Some(draft.clone())).await;
    assert_eq!(created["readPermission"], "automatic_review");
    assert_eq!(created["writePermission"], "automatic_review");
    let route = format!("/{}", created["id"].as_str().unwrap());
    assert_eq!(app(&daemon, Method::GET, "", None).await[0], created);
    assert_eq!(server.discoveries(), 0);
    let detail = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(detail["status"], "connected");
    assert_eq!(detail["tools"][0]["readOnly"], true);
    assert_eq!(detail["tools"][1]["readOnly"], false);
    server.state.unavailable.store(true, Ordering::SeqCst);
    let unavailable = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(unavailable["status"], "unavailable");
    assert_eq!(unavailable["tools"], detail["tools"]);
    server.state.unavailable.store(false, Ordering::SeqCst);
    let client = http_client();
    let bots = [daemon.create(&client).await, daemon.create(&client).await];
    daemon.stop().await;
    assert!(
        !std::fs::read(&db)
            .unwrap()
            .windows(CREDENTIAL.len())
            .any(|bytes| bytes == CREDENTIAL.as_bytes())
    );
    let daemon = Daemon::start(&db, &provider).await;
    let count = server.discoveries();
    let saved = app(&daemon, Method::GET, "", None).await;
    assert_eq!(saved[0]["tools"], detail["tools"]);
    assert_eq!(server.discoveries(), count);
    for bot in &bots {
        let id = bot_id(bot);
        let mut reply = send(&daemon, id, SETTINGS_TOKEN).await;
        tool(provider.next().await, 1, "mcp_list", json!({})).await;
        let listed = provider.next().await;
        assert!(latest_result(&listed).contains("Fixture inventory"));
        assert!(!listed.body.to_string().contains(CREDENTIAL));
        tool(listed, 2, "mcp_call", args(&created, "find_item", "bolts")).await;
        let reviewed = review(&mut provider, NO_MATCH).await;
        assert_eq!(reviewed["proposed_call"]["arguments"]["item"], "bolts");
        assert!(!reviewed.to_string().contains(CREDENTIAL));
        let result = provider.next().await;
        assert!(latest_result(&result).contains("fixture done"));
        assert!(!result.body.to_string().contains(CREDENTIAL));
        chat_reply(result, &mut reply, "Inventory checked.").await;
    }
    assert_eq!(server.calls(), 2);
    let mut changed = replacement.draft();
    changed.as_object_mut().unwrap().remove("credential");
    let edited = app(&daemon, Method::PUT, &route, Some(changed)).await;
    assert_eq!(edited["status"], "authorization_required");
    assert_eq!(edited["hasCredential"], false);
    assert_eq!(edited["tools"], json!([]));
    app(&daemon, Method::GET, &route, None).await;
    assert_eq!(replacement.state.starts.load(Ordering::SeqCst), 0);
    app(&daemon, Method::PUT, &route, Some(replacement.draft())).await;
    let detail = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(detail["status"], "connected");
    assert_eq!(detail["tools"][0]["name"], "new_inventory");
    assert_eq!(detail["tools"][0]["readOnly"], false);
    assert_eq!(
        settings(&daemon, Method::DELETE, &route, None)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let catalog = app(&daemon, Method::GET, "", None).await;
    assert!(
        catalog
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["official"].is_object())
    );
    let linear = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["official"]["serviceId"] == "linear")
        .unwrap();
    assert!(linear["official"]["setupReason"].is_string());
    let oauth = format!("/{}/oauth", linear["id"].as_str().unwrap());
    assert_eq!(
        settings(
            &daemon,
            Method::POST,
            &oauth,
            Some(json!({"callbackUrl":"http://127.0.0.1/api/plugins/oauth/callback"}))
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    daemon.stop().await;
}

async fn oauth_start(State(_): State<Arc<McpState>>, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(body["providerId"], "linear");
    assert_eq!(body["challenge"].as_str().unwrap().len(), 43);
    let mut callback = reqwest::Url::parse(body["callbackUrl"].as_str().unwrap()).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("state", body["localState"].as_str().unwrap())
        .append_pair("brokerState", body["challenge"].as_str().unwrap())
        .append_pair("code", "fixture-code");
    Json(json!({"url":callback.as_str()}))
}

async fn oauth_token(State(state): State<Arc<McpState>>, Json(body): Json<Value>) -> Json<Value> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let (access, refresh, expires) = if body["grantType"] == "refresh_token" {
        assert_eq!(body["providerId"], "linear");
        assert_eq!(body["refreshToken"], REFRESH);
        state.refreshes.fetch_add(1, Ordering::SeqCst);
        (REFRESHED, "fixture-replacement-refresh", 3600)
    } else {
        assert_eq!(body["grantType"], "authorization_code");
        let digest = ring::digest::digest(
            &ring::digest::SHA256,
            body["verifier"].as_str().unwrap().as_bytes(),
        );
        assert_eq!(body["state"], URL_SAFE_NO_PAD.encode(digest.as_ref()));
        (CREDENTIAL, REFRESH, 1)
    };
    Json(
        json!({"access_token":access,"refresh_token":refresh,"expires_in":expires,"token_type":"Bearer"}),
    )
}

async fn linear_identity(
    State(state): State<Arc<McpState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(body["query"].as_str().unwrap().contains("viewer"));
    assert!(body["query"].as_str().unwrap().contains("organization"));
    assert!(
        [
            format!("Bearer {CREDENTIAL}"),
            format!("Bearer {REFRESHED}")
        ]
        .iter()
        .any(|header| headers["authorization"] == header)
    );
    let workspace = if state.different_workspace.load(Ordering::SeqCst) {
        "workspace-b"
    } else {
        "workspace-a"
    };
    Json(
        json!({"data":{"viewer":{"id":"user-a","name":"Taylor","email":"taylor@example.test"},
        "organization":{"id":workspace,"name":"Fixture workspace"}}}),
    )
}

#[cfg(debug_assertions)]
async fn start_oauth_fixture(db: &Path, provider: &Provider, endpoint: &str) -> Daemon {
    let mut command = Daemon::command(db, provider);
    command
        .env("OMARCHY_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env(
            "METHEUS_MCP_LINEAR_FIXTURE_ORIGIN",
            endpoint.strip_suffix("/mcp").unwrap(),
        );
    Daemon::launch(command).await
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn mcp_official_linear_oauth_lifecycle_in_settings_and_chat() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let server = Mcp::start("find_item").await;
    let db = dir.path().join("conversation/data/metheus.sqlite3");
    let daemon = start_oauth_fixture(&db, &provider, &server.endpoint).await;
    let catalog = app(&daemon, Method::GET, "", None).await;
    let linear = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["official"]["serviceId"] == "linear")
        .unwrap();
    assert_eq!(
        linear["official"]["documentationUrl"],
        "https://linear.app/docs/mcp"
    );
    assert_eq!(linear["authentication"], "oauth");
    assert_eq!(linear["connectionCount"], 0);
    assert!(linear["official"].get("setupReason").is_none());
    assert!(linear["official"].get("stagingValidation").is_none());
    assert!(
        catalog
            .as_array()
            .unwrap()
            .iter()
            .any(|app| app["official"]["setupReason"].is_string())
    );
    assert_eq!(server.discoveries(), 0);
    let route = format!("/{}", linear["id"].as_str().unwrap());
    let oauth_route = format!("{route}/oauth");
    let client = http_client();
    let browser = unauthenticated_client();
    let peer = pair(&daemon, &client, "Peer").await;
    let callback = format!("{}/api/plugins/oauth/callback", daemon.url);
    let unauthorized = browser
        .post(format!("{}/settings/mcp{oauth_route}", daemon.url))
        .json(&json!({"callbackUrl":callback}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let invalid = browser
        .get(format!("{callback}?state=unsolicited&code=rejected"))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let mut connection = Value::Null;
    for _ in 0..2 {
        let flow = app(
            &daemon,
            Method::POST,
            &oauth_route,
            Some(json!({"callbackUrl":callback,"connectionId":connection})),
        )
        .await;
        let url = flow["url"].as_str().unwrap();
        assert_eq!(
            browser.get(url).send().await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            browser.get(url).send().await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
        let status = app(
            &daemon,
            Method::GET,
            &format!("{oauth_route}/{}", flow["id"].as_str().unwrap()),
            None,
        )
        .await;
        assert_eq!(status["status"], "connected");
        let discovered = app(&daemon, Method::GET, &route, None).await;
        let id = &discovered["connections"][0]["id"];
        assert!(id.is_string());
        assert_ne!(id, &linear["id"]);
        if connection.is_string() {
            assert_eq!(id, &connection);
        }
        connection = id.clone();
    }
    let connected: Value = client
        .get(format!("{}/settings/mcp{route}", daemon.url))
        .bearer_auth(&peer)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(connected["status"], "connected");
    assert_eq!(
        connected["connections"][0]["identity"]["accountId"],
        "user-a"
    );
    assert_eq!(
        connected["connections"][0]["identity"]["workspaceId"],
        "workspace-a"
    );
    assert_eq!(connected["connectionCount"], 1);
    assert_eq!(connected["connections"][0]["tools"][0]["name"], "find_item");
    let connection_route = format!("{route}/connections/{}", connection.as_str().unwrap());
    let refreshed = app(
        &daemon,
        Method::POST,
        &format!("{connection_route}/refresh"),
        None,
    )
    .await;
    assert_eq!(refreshed["connections"][0]["id"], connection);
    assert_eq!(server.state.refreshes.load(Ordering::SeqCst), 1);
    let count = server.discoveries();
    server
        .state
        .different_workspace
        .store(true, Ordering::SeqCst);
    let mismatch = app(
        &daemon,
        Method::POST,
        &oauth_route,
        Some(json!({"callbackUrl":callback,"connectionId":connection})),
    )
    .await;
    let rejected = browser
        .get(mismatch["url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    assert!(
        rejected
            .text()
            .await
            .unwrap()
            .contains("different account or workspace")
    );
    let saved = app(&daemon, Method::GET, "", None).await;
    let saved = saved
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["id"] == linear["id"])
        .unwrap();
    assert_eq!(
        saved["connections"][0]["identity"],
        connected["connections"][0]["identity"]
    );
    assert_eq!(saved["status"], "connected");
    assert_eq!(server.discoveries(), count);
    daemon.stop().await;
    let daemon = start_oauth_fixture(&db, &provider, &server.endpoint).await;
    let saved = app(
        &daemon,
        Method::PATCH,
        &route,
        Some(json!({"readPermission":"blocked","writePermission":"always_allow"})),
    )
    .await;
    assert_eq!(saved["readPermission"], "blocked");
    let bot = daemon.create(&client).await;
    let mut reply = send(&daemon, bot_id(&bot), &peer).await;
    tool(provider.next().await, 1, "mcp_list", json!({})).await;
    let listed = provider.next().await;
    assert!(latest_result(&listed).contains("Fixture workspace"));
    tool(listed, 2, "mcp_call", json!({"app":linear["id"],"account":"Fixture workspace","tool":"find_item","arguments":{"item":"test"}})).await;
    let result = provider.next().await;
    assert!(latest_result(&result).contains("fixture done"));
    assert!(!result.body.to_string().contains(CREDENTIAL));
    assert!(!result.body.to_string().contains(REFRESHED));
    assert!(!result.body.to_string().contains(REFRESH));
    chat_reply(result, &mut reply, "Linear checked.").await;
    assert_eq!(server.calls(), 1);
    assert_eq!(server.state.refreshed_calls.load(Ordering::SeqCst), 1);
    assert_eq!(server.state.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(
        settings(&daemon, Method::DELETE, &connection_route, None)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let count = server.discoveries();
    let removed = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(removed["connectionCount"], 0);
    assert_eq!(removed["hasCredential"], false);
    assert_eq!(removed["connections"], json!([]));
    assert_eq!(removed["writePermission"], "always_allow");
    assert_eq!(server.discoveries(), count);
    daemon.stop().await;
    for secret in [CREDENTIAL, REFRESH, REFRESHED] {
        assert!(
            !std::fs::read(&db)
                .unwrap()
                .windows(secret.len())
                .any(|bytes| bytes == secret.as_bytes())
        );
    }
}

#[tokio::test]
async fn mcp_permissions_approval_binding_and_unknown_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let server = Mcp::start("find_item").await;
    let replacement = Mcp::start("find_new_item").await;
    let (daemon, _) = start(dir.path(), &provider, &server).await;
    let client = http_client();
    let origin = pair(&daemon, &client, "Origin").await;
    let peer = pair(&daemon, &client, "Approver").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut draft = server.draft();
    let created = app(&daemon, Method::POST, "", Some(draft.clone())).await;
    let route = format!("/{}", created["id"].as_str().unwrap());
    let rules = json!({"mode":"run_all", "alwaysAsk":["Ask before changing stock"], "allowWithoutAsking":["Allow test items"]});
    set_permissions(&daemon, rules.clone()).await;
    let mut events = daemon.events(&client, id, 0).await;
    let mut reply = send(&daemon, id, &origin).await;
    tool(
        provider.next().await,
        1,
        "mcp_call",
        args(&created, "change_item", "bolts"),
    )
    .await;
    let reviewed = review(
        &mut provider,
        r#"{"always_ask":"match","allow_without_asking":"match"}"#,
    )
    .await;
    assert_eq!(reviewed["saved_rules"]["always_ask"], rules["alwaysAsk"]);
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert!(pending["reason"].as_str().unwrap().contains("Both"));
    assert_eq!(pending["tool"], "change_item");
    assert!(pending["target"].as_str().unwrap().contains("Warehouse A"));
    assert!(
        pending["target"]
            .as_str()
            .unwrap()
            .contains("Fixture inventory")
    );
    assert!(pending["operation"].as_str().unwrap().contains("bolts"));
    assert!(!pending.to_string().contains(CREDENTIAL));
    assert_eq!(server.calls(), 0);
    assert_eq!(
        answer(&daemon, id, &pending, &peer).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        answer(&daemon, id, &pending, &peer).await,
        StatusCode::CONFLICT
    );
    assert_eq!(approval(&mut events).await["status"], "allowed");
    chat_reply(provider.next().await, &mut reply, "Change completed.").await;
    assert_eq!(server.calls(), 1);

    let mut reply = send(&daemon, id, &origin).await;
    tool(
        provider.next().await,
        2,
        "mcp_call",
        args(&created, "find_item", "screws"),
    )
    .await;
    review(&mut provider, "invalid reviewer answer").await;
    let pending = approval(&mut events).await;
    assert!(
        pending["reason"]
            .as_str()
            .unwrap()
            .contains("could not reach")
    );
    draft["readPermission"] = json!("blocked");
    draft.as_object_mut().unwrap().remove("credential");
    app(&daemon, Method::PUT, &route, Some(draft.clone())).await;
    assert_eq!(approval(&mut events).await["status"], "stale");
    assert_eq!(
        answer(&daemon, id, &pending, &peer).await,
        StatusCode::CONFLICT
    );
    chat_reply(provider.next().await, &mut reply, "Read blocked.").await;
    assert_eq!(server.calls(), 1);

    let mut reply = send(&daemon, id, &origin).await;
    tool(
        provider.next().await,
        3,
        "mcp_call",
        args(&created, "change_item", "washers"),
    )
    .await;
    review(&mut provider, NO_MATCH).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert!(
        pending["reason"]
            .as_str()
            .unwrap()
            .contains("no matching rule")
    );
    let mut replaced = replacement.draft();
    replaced["writePermission"] = json!("requires_approval");
    app(&daemon, Method::PUT, &route, Some(replaced.clone())).await;
    assert_eq!(approval(&mut events).await["status"], "stale");
    assert_eq!(
        answer(&daemon, id, &pending, &peer).await,
        StatusCode::CONFLICT
    );
    chat_reply(provider.next().await, &mut reply, "Connection replaced.").await;
    assert_eq!(server.calls(), 1);
    assert_eq!(replacement.calls(), 0);

    let mut reply = send(&daemon, id, &origin).await;
    tool(
        provider.next().await,
        4,
        "mcp_call",
        args(&created, "change_item", "nuts"),
    )
    .await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    replacement
        .state
        .drop_response
        .store(true, Ordering::SeqCst);
    assert_eq!(
        answer(&daemon, id, &pending, &peer).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(approval(&mut events).await["status"], "allowed");
    let interrupted = tool_event(&mut events, "interrupted", None).await;
    assert_eq!(interrupted["retry"]["outcomeUnknown"], true);
    let continued = provider.next().await;
    assert!(latest_result(&continued).contains("unknown"));
    tool(
        continued,
        5,
        "mcp_call",
        args(&created, "change_item", "nuts"),
    )
    .await;
    let guarded = provider.next().await;
    assert!(latest_result(&guarded).contains("explicit"));
    chat_reply(guarded, &mut reply, "Retry from Conversation activity.").await;
    assert_eq!(replacement.calls(), 1);

    let retry_id = interrupted["id"].as_str().unwrap();
    let retry = |id| {
        client
            .post(format!(
                "{}/bots/{}/tools/{id}/retry",
                daemon.url,
                bot_id(&bot)
            ))
            .bearer_auth(&peer)
            .send()
    };
    replaced["writePermission"] = json!("blocked");
    replaced.as_object_mut().unwrap().remove("credential");
    app(&daemon, Method::PUT, &route, Some(replaced.clone())).await;
    assert_eq!(
        retry(retry_id).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    let blocked = tool_event(&mut events, "failed", Some(retry_id)).await;
    assert_eq!(blocked["retryOf"], retry_id);
    assert!(blocked["reason"].as_str().unwrap().contains("Blocked"));
    assert_eq!(replacement.calls(), 1);
    let mut rotated = replacement.draft();
    rotated["credential"] = json!(REFRESHED);
    rotated["writePermission"] = json!("always_allow");
    app(&daemon, Method::PUT, &route, Some(rotated)).await;
    let mut reply = send(&daemon, id, &origin).await;
    tool(
        provider.next().await,
        6,
        "mcp_call",
        args(&created, "change_item", "nuts"),
    )
    .await;
    let guarded = provider.next().await;
    assert!(latest_result(&guarded).contains("explicit retry"));
    chat_reply(guarded, &mut reply, "Retry from Conversation activity.").await;
    assert_eq!(replacement.calls(), 1);

    let blocked_id = blocked["id"].as_str().unwrap();
    assert_eq!(
        retry(blocked_id).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        tool_event(&mut events, "completed", Some(blocked_id)).await["retryOf"],
        blocked_id
    );
    assert_eq!(replacement.calls(), 2);
    assert_eq!(replacement.state.refreshed_calls.load(Ordering::SeqCst), 1);
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn mcp_revocation_and_replacement_prevent_dispatch_of_saved_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let server = Mcp::start("find_item").await;
    let replacement = Mcp::start("find_new_item").await;
    let (daemon, _) = start(dir.path(), &provider, &server).await;
    let client = http_client();
    let peer = pair(&daemon, &client, "Approver").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut draft = server.draft();
    draft["writePermission"] = json!("always_allow");
    let created = app(&daemon, Method::POST, "", Some(draft)).await;
    let route = format!("/{}", created["id"].as_str().unwrap());
    let mut events = daemon.events(&client, id, 0).await;
    let mut reply = send(&daemon, id, SETTINGS_TOKEN).await;
    server.state.drop_response.store(true, Ordering::SeqCst);
    tool(
        provider.next().await,
        1,
        "mcp_call",
        args(&created, "change_item", "nuts"),
    )
    .await;
    let interrupted = tool_event(&mut events, "interrupted", None).await;
    chat_reply(provider.next().await, &mut reply, "The outcome is unknown.").await;
    assert_eq!(server.calls(), 1);

    let mut replacement_draft = replacement.draft();
    replacement_draft["writePermission"] = json!("always_allow");
    app(
        &daemon,
        Method::PUT,
        &route,
        Some(replacement_draft.clone()),
    )
    .await;
    let attempt = interrupted["id"].as_str().unwrap();
    let response = client
        .post(format!("{}/bots/{id}/tools/{attempt}/retry", daemon.url))
        .bearer_auth(&peer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let failed = tool_event(&mut events, "failed", Some(attempt)).await;
    assert_eq!(failed["retryOf"], attempt);
    assert!(failed.get("retry").is_none());
    assert_eq!(server.calls(), 1);
    assert_eq!(replacement.calls(), 0);

    replacement_draft["writePermission"] = json!("automatic_review");
    replacement_draft
        .as_object_mut()
        .unwrap()
        .remove("credential");
    app(&daemon, Method::PUT, &route, Some(replacement_draft)).await;
    let rules = json!({"mode":"run_all", "alwaysAsk":["Always ask before changing stock"], "allowWithoutAsking":[]});
    set_permissions(&daemon, rules).await;
    let mut reply = send(&daemon, id, SETTINGS_TOKEN).await;
    tool(
        provider.next().await,
        2,
        "mcp_call",
        args(&created, "change_item", "bolts"),
    )
    .await;
    review(
        &mut provider,
        r#"{"always_ask":"match","allow_without_asking":"no_match"}"#,
    )
    .await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert!(pending["reason"].as_str().unwrap().contains("Always ask"));
    assert_eq!(
        settings(&daemon, Method::DELETE, &route, None)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(approval(&mut events).await["status"], "stale");
    assert_eq!(
        answer(&daemon, id, &pending, &peer).await,
        StatusCode::CONFLICT
    );
    chat_reply(provider.next().await, &mut reply, "Connection removed.").await;
    assert_eq!(replacement.calls(), 0);
    daemon.stop().await;
}
