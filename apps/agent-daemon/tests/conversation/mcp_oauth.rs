use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use axum::body::Bytes;
use axum::http::header::{HOST, LOCATION, WWW_AUTHENTICATE};
use axum::routing::get;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Method, Url};
use ring::digest::{SHA256, digest};
use uuid::Uuid;

use super::host_tools::{approval, latest_result, pair, tool};
use super::*;

const SERVICE: &str = "controlled-fixture";
const CLIENT_ID: &str = "fixture-client";
const CALLBACK: &str = "/mcp/oauth/callback";
const HTTPS_CALLBACK: &str = "https://daemon.example.test/mcp/oauth/callback";
const SECRET_PREFIX: &str = "oauth-private-fixture-";
const MODERN: &str = "2026-07-28";
const TOOL: &str = "read_inventory";
const TOOL_RESULT: &str = "Warehouse A has 24 bolts";

type Fields = HashMap<String, String>;

#[derive(Clone, Copy)]
enum Protocol {
    Modern,
    Legacy,
}

struct IssuedCode {
    challenge: String,
    redirect: String,
    identity: Identity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    account: &'static str,
    workspace: &'static str,
}

const OWNER: Identity = Identity {
    account: "inventory-user",
    workspace: "warehouse-a",
};

struct Grant {
    access: String,
    refresh: String,
    identity: Identity,
    expires: Instant,
    rejected: bool,
}

struct IssuerState {
    identity: Identity,
    pending: HashMap<String, IssuedCode>,
    grants: Vec<Grant>,
    sensitive: Vec<String>,
    lifetime: Duration,
    exchanges: usize,
    refreshes: usize,
    requests: usize,
    discoveries: usize,
    last_discovery_identity: Option<Identity>,
    calls: usize,
    insufficient_scope: bool,
    reject_next_access: bool,
}

#[derive(Clone)]
struct Issuer {
    origin: Url,
    protocol: Protocol,
    state: Arc<Mutex<IssuerState>>,
}

impl Issuer {
    fn state(&self) -> MutexGuard<'_, IssuerState> {
        self.state.lock().expect("OAuth fixture state")
    }

    fn url(&self, path: &str) -> Url {
        self.origin.join(path).unwrap()
    }

    fn identity(&self) -> &str {
        self.origin.as_str().trim_end_matches('/')
    }

    fn assert_redacted(&self, bytes: &[u8]) {
        let content = String::from_utf8_lossy(bytes);
        assert!(
            !content.contains(SECRET_PREFIX),
            "OAuth fixture secret leaked"
        );
        for value in &self.state().sensitive {
            assert!(!content.contains(value), "OAuth state or verifier leaked");
        }
    }
}

pub(super) struct OAuthFixture {
    issuer: Issuer,
    server: JoinHandle<()>,
}

impl OAuthFixture {
    pub(super) async fn for_transport(db: &Path, tls: Option<&super::https::Https>) -> Self {
        let fixture = Self::start(Protocol::Modern).await;
        let callback = tls.map(|tls| format!("{}{CALLBACK}", tls.url()));
        fixture.config(db, callback.as_deref());
        fixture
    }

    pub(super) async fn check_callback(
        &self,
        daemon: &Daemon,
        origin: &str,
        client: &Client,
        token: &str,
    ) {
        let settings = Settings {
            daemon,
            token,
            client,
            issuer: &self.issuer,
        };
        let app = settings.app().await;
        let attempt = settings
            .authorize(app["id"].as_str().unwrap(), json!({}))
            .await;
        let redirect = self.browser_redirect(&attempt).await;
        assert_eq!(
            redirect.as_str().split('?').next().unwrap(),
            format!("{origin}{CALLBACK}")
        );
        let response = client.get(redirect).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        self.issuer
            .assert_redacted(&response.bytes().await.unwrap());
        settings.outcome(&attempt, "connected").await;
    }

    async fn start(protocol: Protocol) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = Issuer {
            origin: Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap(),
            protocol,
            state: Arc::new(Mutex::new(IssuerState {
                identity: OWNER,
                pending: HashMap::new(),
                grants: Vec::new(),
                sensitive: Vec::new(),
                lifetime: Duration::from_secs(3600),
                exchanges: 0,
                refreshes: 0,
                requests: 0,
                discoveries: 0,
                last_discovery_identity: None,
                calls: 0,
                insufficient_scope: false,
                reject_next_access: false,
            })),
        };
        let app = Router::new()
            .route("/mcp", get(resource_challenge).post(mcp))
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(resource_metadata),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(issuer_metadata),
            )
            .route("/authorize", get(authorize))
            .route("/token", post(exchange_token))
            .with_state(issuer.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { issuer, server }
    }

    fn config(&self, db: &Path, https_callback: Option<&str>) {
        provision_settings(db);
        let mut config = format!(
            "listen_port = 0\n[[mcp_read_tools]]\nendpoint = {:?}\nname = {TOOL:?}\ninput_schema = '{{\"type\":\"object\"}}'\n",
            self.issuer.url("/mcp").as_str(),
        );
        if let Some(url) = https_callback {
            config.push_str(&format!("[mcp_oauth]\nhttps_callback_url = {url:?}\n"));
        }
        config.push_str(&format!(
            "[mcp_oauth.apps.{SERVICE}]\nregistration = \"controlled_fixture\"\nfixture_endpoint = {:?}\nclient_id = {CLIENT_ID:?}\n",
            self.issuer.url("/mcp").as_str(),
        ));
        std::fs::write(daemon_home(db).join("config.toml"), config).unwrap();
    }

    async fn browser_redirect(&self, attempt: &Attempt) -> Url {
        let response = browser().get(attempt.url.clone()).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        Url::parse(response.headers()[LOCATION].to_str().unwrap()).unwrap()
    }

    async fn stop_daemon(&self, mut daemon: Daemon) {
        daemon.child.kill().expect("stop Agent Daemon");
        let stdout = daemon.stdout.await.unwrap();
        let stderr = daemon.stderr.await.unwrap();
        assert!(String::from_utf8_lossy(&stderr).contains("Agent Daemon startup"));
        for log in [&stdout, &stderr] {
            self.issuer.assert_redacted(log);
            assert_secret_free(log);
        }
    }
}

impl Drop for OAuthFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn browser() -> Client {
    http_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn resource_challenge(State(issuer): State<Issuer>) -> FixtureResponse {
    challenge(&issuer)
}

fn challenge(issuer: &Issuer) -> FixtureResponse {
    (
        StatusCode::UNAUTHORIZED,
        [(
            WWW_AUTHENTICATE,
            format!(
                "Bearer resource_metadata=\"{}\"",
                issuer.url("/.well-known/oauth-protected-resource/mcp")
            ),
        )],
    )
        .into_response()
}

async fn resource_metadata(State(issuer): State<Issuer>) -> Json<Value> {
    Json(json!({
        "resource": issuer.url("/mcp").as_str(),
        "authorization_servers": [issuer.identity()],
        "bearer_methods_supported": ["header"]
    }))
}

async fn issuer_metadata(State(issuer): State<Issuer>) -> Json<Value> {
    Json(json!({
        "issuer": issuer.identity(),
        "authorization_endpoint": issuer.url("/authorize").as_str(),
        "token_endpoint": issuer.url("/token").as_str(),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true
    }))
}

fn fields(query: &str) -> Fields {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

async fn authorize(State(issuer): State<Issuer>, uri: Uri) -> FixtureResponse {
    let query = fields(uri.query().expect("OAuth authorization parameters"));
    assert_eq!(query["client_id"], CLIENT_ID);
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["resource"], issuer.url("/mcp").as_str());
    assert_eq!(query["code_challenge_method"], "S256");
    assert!(!query["state"].is_empty());
    assert!(!query["code_challenge"].is_empty());

    let code = format!("{SECRET_PREFIX}code-{}", Uuid::new_v4());
    let mut redirect = Url::parse(&query["redirect_uri"]).unwrap();
    let mut state = issuer.state();
    let identity = state.identity;
    state.sensitive.push(query["state"].clone());
    state.pending.insert(
        code.clone(),
        IssuedCode {
            challenge: query["code_challenge"].clone(),
            redirect: redirect.to_string(),
            identity,
        },
    );
    redirect.query_pairs_mut().extend_pairs([
        ("code", code.as_str()),
        ("state", &query["state"]),
        ("iss", issuer.identity()),
    ]);
    (StatusCode::FOUND, [(LOCATION, redirect.as_str())]).into_response()
}

async fn exchange_token(State(issuer): State<Issuer>, body: Bytes) -> FixtureResponse {
    let form = fields(std::str::from_utf8(&body).expect("OAuth token form"));
    assert_eq!(form["client_id"], CLIENT_ID);
    assert_eq!(form["resource"], issuer.url("/mcp").as_str());
    let mut state = issuer.state();
    let identity = match form["grant_type"].as_str() {
        "authorization_code" => {
            state.exchanges += 1;
            let Some(code) = state.pending.remove(&form["code"]) else {
                return invalid_grant();
            };
            assert_eq!(form["redirect_uri"], code.redirect);
            let verifier = &form["code_verifier"];
            assert_eq!(
                URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes())),
                code.challenge
            );
            state.sensitive.push(verifier.clone());
            code.identity
        }
        "refresh_token" => {
            state.refreshes += 1;
            let Some(index) = state
                .grants
                .iter()
                .position(|grant| grant.refresh == form["refresh_token"])
            else {
                return invalid_grant();
            };
            state.grants.swap_remove(index).identity
        }
        grant => panic!("unexpected OAuth grant {grant}"),
    };
    let access = format!("{SECRET_PREFIX}access-{}", Uuid::new_v4());
    let refresh = format!("{SECRET_PREFIX}refresh-{}", Uuid::new_v4());
    let expires_in = state.lifetime.as_secs();
    let expires = Instant::now() + state.lifetime;
    let rejected = std::mem::take(&mut state.reject_next_access);
    state.grants.push(Grant {
        access: access.clone(),
        refresh: refresh.clone(),
        identity,
        expires,
        rejected,
    });
    Json(json!({
        "access_token": access, "refresh_token": refresh, "expires_in": expires_in,
        "token_type": "Bearer", "user_id": identity.account, "workspace_id": identity.workspace
    }))
    .into_response()
}

fn invalid_grant() -> FixtureResponse {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":"invalid_grant"})),
    )
        .into_response()
}

async fn mcp(State(issuer): State<Issuer>, headers: HeaderMap, body: Bytes) -> FixtureResponse {
    let mut state = issuer.state();
    state.requests += 1;
    let bearer = headers
        .get("authorization")
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "));
    let Some(grant) = state.grants.iter().find(|grant| {
        !grant.rejected && bearer == Some(grant.access.as_str()) && Instant::now() < grant.expires
    }) else {
        return challenge(&issuer);
    };
    let access = grant.access.clone();
    let identity = grant.identity;
    let body: Value = serde_json::from_slice(&body).expect("MCP JSON-RPC request");
    let result = match body["method"].as_str().expect("MCP method") {
        "server/discover" if matches!(issuer.protocol, Protocol::Legacy) => {
            return StatusCode::BAD_REQUEST.into_response();
        }
        "server/discover" => json!({
            "resultType":"complete", "supportedVersions":[MODERN],
            "capabilities":{"tools":{}}, "ttlMs":0, "cacheScope":"private"
        }),
        "initialize" => {
            assert!(matches!(issuer.protocol, Protocol::Legacy));
            json!({"protocolVersion":body["params"]["protocolVersion"],
                "capabilities":{"tools":{}}, "serverInfo":{"name":"OAuth fixture", "version":"1"}})
        }
        "notifications/initialized" => return StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            state.discoveries += 1;
            state.last_discovery_identity = Some(identity);
            if state.insufficient_scope {
                return (
                    StatusCode::FORBIDDEN,
                    [(WWW_AUTHENTICATE, "Bearer error=\"insufficient_scope\"")],
                )
                    .into_response();
            }
            json!({"resultType":"complete", "ttlMs":60000, "cacheScope":"private", "tools":[{
                "name":TOOL, "description":format!("Read inventory {access}"),
                "inputSchema":{"type":"object"}, "annotations":{"readOnlyHint":true}
            }]})
        }
        "tools/call" => {
            assert_eq!(body["params"]["name"], TOOL);
            state.calls += 1;
            json!({"resultType":"complete", "content":[{
                "type":"text", "text":format!("{TOOL_RESULT} {access}")
            }]})
        }
        method => panic!("unexpected MCP method {method}"),
    };
    let reply = Json(json!({"jsonrpc":"2.0", "id":body["id"], "result":result}));
    if body["method"] == "initialize" {
        ([("mcp-session-id", "oauth-fixture-session")], reply).into_response()
    } else {
        reply.into_response()
    }
}

struct Settings<'a> {
    daemon: &'a Daemon,
    token: &'a str,
    client: &'a Client,
    issuer: &'a Issuer,
}

impl Settings<'_> {
    async fn request(&self, method: Method, tail: &str, body: Option<Value>) -> Response {
        let request = self
            .client
            .request(method, format!("{}/settings/mcp{tail}", self.daemon.url))
            .bearer_auth(self.token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION);
        let request = match body {
            Some(body) => request.json(&body),
            None => request,
        };
        request.send().await.unwrap()
    }

    async fn json(&self, method: Method, tail: &str, body: Option<Value>) -> Value {
        let response = self.request(method, tail, body).await;
        let bytes = self.checked_body(response).await;
        serde_json::from_slice(&bytes).expect("Settings returns JSON")
    }

    async fn checked_body(&self, response: Response) -> Bytes {
        let status = response.status();
        let bytes = response.bytes().await.unwrap();
        self.issuer.assert_redacted(&bytes);
        assert!(
            status.is_success(),
            "Settings request returned {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        bytes
    }

    async fn app(&self) -> Value {
        self.json(Method::GET, "", None)
            .await
            .as_array()
            .unwrap()
            .iter()
            .find(|app| app["official"]["serviceId"] == SERVICE)
            .expect("configured OAuth fixture is listed in Connect Apps")
            .clone()
    }

    async fn authorize(&self, app: &str, input: Value) -> Attempt {
        let response = self
            .request(Method::POST, &format!("/{app}/authorization"), Some(input))
            .await;
        let start: Value = response
            .error_for_status()
            .expect("paired device can authorize")
            .json()
            .await
            .unwrap();
        let id = start["id"]
            .as_str()
            .expect("authorization attempt ID")
            .to_owned();
        let url = Url::parse(
            start["authorizationUrl"]
                .as_str()
                .expect("browser authorization URL"),
        )
        .unwrap();
        assert_eq!(url.origin(), self.issuer.origin.origin());
        assert_eq!(url.path(), "/authorize");
        Attempt { id, url }
    }

    async fn status(&self, attempt: &Attempt) -> Value {
        self.json(Method::GET, &attempt.route(), None).await
    }

    async fn outcome(&self, attempt: &Attempt, expected: &str) -> Value {
        timeout(DEADLINE, async {
            loop {
                let value = self.status(attempt).await;
                if value["status"] != "pending" || expected == "pending" {
                    assert_eq!(value["status"], expected, "authorization outcome: {value}");
                    return value;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("authorization reaches a final state")
    }

    async fn relay(&self, attempt: &Attempt, query: &str) -> Response {
        self.request(
            Method::POST,
            &format!("{}/callback", attempt.route()),
            Some(json!({"query": query})),
        )
        .await
    }
}

struct Attempt {
    id: String,
    url: Url,
}

impl Attempt {
    fn route(&self) -> String {
        format!("/authorization/{}", self.id)
    }
}

async fn callback(issuer: &Issuer, url: Url) -> StatusCode {
    let authority = url.authority().to_owned();
    callback_host(issuer, url, &authority).await
}

async fn callback_host(issuer: &Issuer, url: Url, authority: &str) -> StatusCode {
    let response = browser()
        .get(url)
        .header(HOST, authority)
        .send()
        .await
        .unwrap();
    let status = response.status();
    issuer.assert_redacted(&response.bytes().await.unwrap());
    status
}

fn connection(app: &Value) -> &Value {
    let connections = app["connections"].as_array().expect("app connections");
    assert_eq!(connections.len(), 1);
    assert_eq!(connections[0]["identity"]["accountId"], OWNER.account);
    assert_eq!(connections[0]["identity"]["workspaceId"], OWNER.workspace);
    &connections[0]
}

async fn launch(db: &Path, provider: &Provider) -> Daemon {
    let mut command = settings_command(db, provider);
    command
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", FULL_CONTEXT_MODEL);
    Daemon::launch(command).await
}

async fn new_message(settings: &Settings<'_>, bot: &str) -> ReplyStream {
    let response = settings
        .client
        .post(format!("{}/bots/{bot}/messages", settings.daemon.url))
        .bearer_auth(settings.token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&json!({"text":"How many bolts are in Warehouse A?"}))
        .send()
        .await
        .unwrap();
    ReplyStream::new(response)
}

#[tokio::test]
async fn loopback_grant_survives_restart_and_drives_a_conversation() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let fixture = OAuthFixture::start(Protocol::Modern).await;
    fixture.config(&db, None);
    let mut provider = Provider::start().await;
    let daemon = launch(&db, &provider).await;
    let client = unauthenticated_client();
    let desktop = pair(&daemon, &client, "Fixture desktop").await;
    let settings = Settings {
        daemon: &daemon,
        token: &desktop,
        client: &client,
        issuer: &fixture.issuer,
    };
    let initial = settings.app().await;
    let app = initial["id"].as_str().unwrap();
    let detail = format!("/{app}");
    assert_eq!(initial["connectionCount"], 0);
    assert_eq!(fixture.issuer.state().discoveries, 0);
    let operator = Settings {
        token: SETTINGS_TOKEN,
        ..settings
    };
    let response = operator
        .request(
            Method::POST,
            &format!("{detail}/authorization"),
            Some(json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    fixture
        .issuer
        .assert_redacted(&response.bytes().await.unwrap());

    let catalog = settings.json(Method::GET, "", None).await;
    for (service_id, status, code) in [
        (
            "notion",
            StatusCode::SERVICE_UNAVAILABLE,
            "mcp_oauth_unconfigured",
        ),
        (
            "asana",
            StatusCode::NOT_IMPLEMENTED,
            "mcp_oauth_unsupported",
        ),
    ] {
        let app = catalog
            .as_array()
            .unwrap()
            .iter()
            .find(|app| app["official"]["serviceId"] == service_id)
            .unwrap();
        let id = app["id"].as_str().unwrap();
        let response = settings
            .request(
                Method::POST,
                &format!("/{id}/authorization"),
                Some(json!({})),
            )
            .await;
        assert_eq!(response.status(), status);
        assert_eq!(response.json::<Value>().await.unwrap()["code"], code);
        assert_eq!(app["official"]["setupProblem"]["code"], code);
    }

    let attempt = settings.authorize(app, json!({})).await;
    settings.outcome(&attempt, "pending").await;
    let duplicate = settings
        .request(
            Method::POST,
            &format!("{detail}/authorization"),
            Some(json!({})),
        )
        .await;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
    assert_eq!(
        duplicate.json::<Value>().await.unwrap()["code"],
        "mcp_authorization_in_progress"
    );
    let redirect = fixture.browser_redirect(&attempt).await;
    assert_eq!(
        redirect.as_str().split('?').next().unwrap(),
        format!("{}{CALLBACK}", daemon.url)
    );
    assert!(callback(&fixture.issuer, redirect).await.is_success());
    settings.outcome(&attempt, "connected").await;
    let connected = settings.app().await;
    let saved = connection(&connected)["id"].clone();
    settings
        .json(
            Method::PATCH,
            &detail,
            Some(json!({"permission":"requires_approval"})),
        )
        .await;
    let bot = daemon.create(&client).await;
    fixture.stop_daemon(daemon).await;
    let database = std::fs::read(&db).unwrap();
    {
        let state = fixture.issuer.state();
        let grant = state.grants.first().expect("a saved OAuth grant");
        let database = String::from_utf8_lossy(&database);
        assert!(database.contains(&grant.access));
        assert!(database.contains(&grant.refresh));
    }

    let daemon = launch(&db, &provider).await;
    let settings = Settings {
        daemon: &daemon,
        token: &desktop,
        client: &client,
        issuer: &fixture.issuer,
    };
    let discovery_count = fixture.issuer.state().discoveries;
    assert_eq!(connection(&settings.app().await)["id"], saved);
    assert_eq!(fixture.issuer.state().discoveries, discovery_count);
    let details = settings.json(Method::GET, &detail, None).await;
    assert_eq!(connection(&details)["status"], "connected");
    assert_eq!(connection(&details)["tools"][0]["name"], TOOL);
    assert_eq!(connection(&details)["tools"][0]["readOnly"], true);
    let bot = bot_id(&bot);
    let mut events = daemon.events(&client, bot, 0).await;
    let mut reply = new_message(&settings, bot).await;
    let call = provider.next().await;
    fixture
        .issuer
        .assert_redacted(call.body.to_string().as_bytes());
    let listings = fixture.issuer.state().discoveries;
    let (call, choices) = super::scheduled_tasks::discovery::search(
        &mut provider,
        call,
        "alias",
        json!({"query":SERVICE, "source":"mcp", "summaries_only":true}),
    )
    .await;
    assert_eq!(choices["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(choices["candidates"][0]["app"], app);
    assert_eq!(choices["candidates"][0]["target"], saved);
    assert_eq!(fixture.issuer.state().discoveries, listings);
    fixture
        .issuer
        .assert_redacted(call.body.to_string().as_bytes());
    tool(call, 1, "mcp_list", json!({"app":app})).await;
    let discovered = provider.next().await;
    assert!(latest_result(&discovered).contains(TOOL));
    fixture
        .issuer
        .assert_redacted(discovered.body.to_string().as_bytes());
    tool(
        discovered,
        2,
        "mcp_call",
        json!({"app":app,"tool":TOOL,"arguments":{}}),
    )
    .await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    fixture
        .issuer
        .assert_redacted(pending.to_string().as_bytes());
    assert_eq!(fixture.issuer.state().calls, 0);
    let answer = client
        .post(format!(
            "{}/bots/{bot}/approvals/{}",
            daemon.url,
            pending["id"].as_str().unwrap()
        ))
        .bearer_auth(&desktop)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::ACCEPTED);
    let result = provider.next().await;
    assert!(latest_result(&result).contains(TOOL_RESULT));
    fixture
        .issuer
        .assert_redacted(result.body.to_string().as_bytes());
    chat_reply(result, &mut reply, TOOL_RESULT).await;
    assert_eq!(fixture.issuer.state().calls, 1);
    let transcript = daemon.read(&client, bot).await;
    fixture
        .issuer
        .assert_redacted(transcript.to_string().as_bytes());
    assert_eq!(fixture.issuer.state().exchanges, 1);
    assert_eq!(fixture.issuer.state().refreshes, 0);

    fixture.issuer.state().insufficient_scope = true;
    let unavailable = settings.json(Method::GET, &detail, None).await;
    assert!(matches!(
        connection(&unavailable)["status"].as_str(),
        Some("unavailable" | "authorization_required")
    ));
    assert_eq!(fixture.issuer.state().calls, 1);
    fixture.stop_daemon(daemon).await;
}

#[tokio::test]
async fn relay_accepts_only_the_originating_device_and_rejects_replay() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let fixture = OAuthFixture::start(Protocol::Legacy).await;
    fixture.config(&db, None);
    let provider = Provider::start().await;
    let daemon = launch(&db, &provider).await;
    let client = unauthenticated_client();
    let desktop = pair(&daemon, &client, "Originating desktop").await;
    let peer = pair(&daemon, &client, "Other desktop").await;
    let settings = Settings {
        daemon: &daemon,
        token: &desktop,
        client: &client,
        issuer: &fixture.issuer,
    };
    let other = Settings {
        token: &peer,
        ..settings
    };
    let app = settings.app().await;
    let id = app["id"].as_str().unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect_uri = format!("http://{}{CALLBACK}", listener.local_addr().unwrap());
    let (captured, mut query) = mpsc::channel(1);
    let relay = Router::new().route(
        CALLBACK,
        get(move |uri: Uri| async move {
            captured
                .send(
                    uri.query()
                        .expect("Desktop received callback query")
                        .to_owned(),
                )
                .await
                .unwrap();
            StatusCode::NO_CONTENT
        }),
    );
    let receiver = tokio::spawn(async move { axum::serve(listener, relay).await.unwrap() });
    let attempt = settings
        .authorize(id, json!({"redirectUri":redirect_uri}))
        .await;
    let redirect = fixture.browser_redirect(&attempt).await;
    assert_eq!(redirect.as_str().split('?').next().unwrap(), redirect_uri);
    assert_eq!(
        callback(&fixture.issuer, redirect).await,
        StatusCode::NO_CONTENT
    );
    let query = timeout(DEADLINE, query.recv()).await.unwrap().unwrap();
    receiver.abort();

    let rejected = other.relay(&attempt, &query).await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    fixture
        .issuer
        .assert_redacted(&rejected.bytes().await.unwrap());
    settings.outcome(&attempt, "pending").await;
    assert_eq!(fixture.issuer.state().exchanges, 0);
    settings
        .checked_body(settings.relay(&attempt, &query).await)
        .await;
    settings.outcome(&attempt, "connected").await;
    let replay = settings.relay(&attempt, &query).await;
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
    fixture
        .issuer
        .assert_redacted(&replay.bytes().await.unwrap());
    settings.outcome(&attempt, "connected").await;
    assert_eq!(fixture.issuer.state().exchanges, 1);
    assert_eq!(
        connection(&other.app().await)["identity"]["accountId"],
        OWNER.account
    );
    let detail = settings.json(Method::GET, &format!("/{id}"), None).await;
    assert_eq!(connection(&detail)["tools"][0]["name"], TOOL);
    fixture.stop_daemon(daemon).await;
}

#[tokio::test]
async fn https_callback_checks_issuer_and_preserves_the_original_identity() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let fixture = OAuthFixture::start(Protocol::Modern).await;
    fixture.config(&db, Some(HTTPS_CALLBACK));
    let provider = Provider::start().await;
    let daemon = launch(&db, &provider).await;
    let client = unauthenticated_client();
    let desktop = pair(&daemon, &client, "Remote desktop").await;
    let settings = Settings {
        daemon: &daemon,
        token: &desktop,
        client: &client,
        issuer: &fixture.issuer,
    };
    let app = settings.app().await;
    let id = app["id"].as_str().unwrap();
    // Isolate authority validation using the fixture's configured DNS name.
    let forward = |redirect: &Url| {
        assert_eq!(redirect.as_str().split('?').next().unwrap(), HTTPS_CALLBACK);
        let mut internal = Url::parse(&format!("{}{CALLBACK}", daemon.url)).unwrap();
        internal.set_query(redirect.query());
        internal
    };

    let authority = Url::parse(HTTPS_CALLBACK).unwrap().authority().to_owned();
    let denied = settings.authorize(id, json!({})).await;
    let mut redirect = fixture.browser_redirect(&denied).await;
    let params = fields(redirect.query().unwrap());
    redirect.query_pairs_mut().clear().extend_pairs([
        ("state", params["state"].as_str()),
        ("iss", fixture.issuer.identity()),
        ("error", "access_denied"),
        ("error_description", "oauth-private-fixture-denied"),
    ]);
    assert_eq!(
        callback(&fixture.issuer, forward(&redirect)).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        callback_host(&fixture.issuer, forward(&redirect), &authority).await,
        StatusCode::OK
    );
    let denied = settings.outcome(&denied, "denied").await;
    assert_eq!(denied["problem"]["code"], "mcp_authorization_denied");
    assert!(denied["problem"].get("output").is_none());

    let wrong_issuer = settings.authorize(id, json!({})).await;
    let mut redirect = fixture.browser_redirect(&wrong_issuer).await;
    let params = fields(redirect.query().unwrap());
    redirect.query_pairs_mut().clear().extend_pairs([
        ("state", params["state"].as_str()),
        ("code", params["code"].as_str()),
        ("iss", "https://wrong-issuer.example.test"),
    ]);
    assert_eq!(
        callback_host(&fixture.issuer, forward(&redirect), &authority).await,
        StatusCode::BAD_REQUEST
    );
    settings.outcome(&wrong_issuer, "pending").await;
    settings
        .checked_body(
            settings
                .request(Method::DELETE, &wrong_issuer.route(), None)
                .await,
        )
        .await;

    let canceled = settings.authorize(id, json!({})).await;
    let redirect = fixture.browser_redirect(&canceled).await;
    settings
        .checked_body(
            settings
                .request(Method::DELETE, &canceled.route(), None)
                .await,
        )
        .await;
    assert_eq!(
        callback_host(&fixture.issuer, forward(&redirect), &authority).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(fixture.issuer.state().exchanges, 0);
    assert_eq!(settings.app().await["connectionCount"], 0);

    let accepted = settings.authorize(id, json!({})).await;
    let redirect = fixture.browser_redirect(&accepted).await;
    assert!(
        callback_host(&fixture.issuer, forward(&redirect), &authority)
            .await
            .is_success()
    );
    settings.outcome(&accepted, "connected").await;
    let connected = settings.json(Method::GET, &format!("/{id}"), None).await;
    let saved = connection(&connected)["id"].clone();
    fixture.issuer.state().reject_next_access = true;
    let rejected = settings.authorize(id, json!({"connection":saved})).await;
    let redirect = fixture.browser_redirect(&rejected).await;
    assert_eq!(
        callback_host(&fixture.issuer, forward(&redirect), &authority).await,
        StatusCode::OK
    );
    let rejected = settings.outcome(&rejected, "failed").await;
    assert_eq!(
        rejected["problem"]["code"],
        "mcp_authorized_endpoint_unavailable"
    );
    let connected = settings.json(Method::GET, &format!("/{id}"), None).await;
    assert_eq!(connection(&connected)["id"], saved);
    assert_eq!(connection(&connected)["status"], "connected");
    for wrong in [
        Identity {
            account: "other-user",
            ..OWNER
        },
        Identity {
            workspace: "warehouse-b",
            ..OWNER
        },
    ] {
        fixture.issuer.state().identity = wrong;
        let reconnect = settings.authorize(id, json!({"connection":saved})).await;
        let redirect = fixture.browser_redirect(&reconnect).await;
        callback_host(&fixture.issuer, forward(&redirect), &authority).await;
        settings.outcome(&reconnect, "failed").await;
        let detail = settings.json(Method::GET, &format!("/{id}"), None).await;
        assert_eq!(connection(&detail)["id"], saved);
        assert_eq!(connection(&detail)["status"], "connected");
        assert_eq!(fixture.issuer.state().last_discovery_identity, Some(OWNER));
    }
    assert_eq!(fixture.issuer.state().exchanges, 4);
    fixture.stop_daemon(daemon).await;
}

#[tokio::test]
async fn targeted_discovery_requires_authored_account_selection_before_peer_access() {
    use super::scheduled_tasks::discovery::search;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let fixture = OAuthFixture::start(Protocol::Modern).await;
    fixture.config(&db, None);
    let mut provider = Provider::start().await;
    let daemon = launch(&db, &provider).await;
    let client = unauthenticated_client();
    let desktop = pair(&daemon, &client, "Selecting desktop").await;
    let settings = Settings {
        daemon: &daemon,
        token: &desktop,
        client: &client,
        issuer: &fixture.issuer,
    };
    let app = settings.app().await;
    let id = app["id"].as_str().unwrap();
    let attempt = settings.authorize(id, json!({})).await;
    let redirect = fixture.browser_redirect(&attempt).await;
    assert!(callback(&fixture.issuer, redirect).await.is_success());
    settings.outcome(&attempt, "connected").await;
    let selected = connection(&settings.app().await)["id"].clone();
    fixture.stop_daemon(daemon).await;
    // The current enrollment flow reconnects one account. Seed the second,
    // disconnected account of an existing multi-account installation offline.
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        let other = Uuid::new_v4();
        let saved: Uuid = serde_json::from_value(selected.clone()).unwrap();
        conn.execute("INSERT INTO mcp_connections (id, revision, connection_revision, configuration, metadata)
            SELECT ?1, 1, 1, json_set(configuration, '$.account', 'warehouse-b',
            '$.identity.workspaceId', 'warehouse-b', '$.identity.workspaceName', 'warehouse-b',
            '$.identity.accountId', 'second-user', '$.identity.accountName', 'second-user'),
            '{\"status\":\"authorization_required\",\"tools\":[]}' FROM mcp_connections WHERE id = ?2",
            rusqlite::params![other.as_bytes(), saved.as_bytes()]).unwrap();
        conn.execute(
            "INSERT INTO mcp_directory (id,summary,has_credential)
            VALUES (?1,'{\"status\":\"authorization_required\",\"oauth_grant\":false}',0)",
            [other.as_bytes()],
        )
        .unwrap();
    }
    let daemon = launch(&db, &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let before = fixture.issuer.state().discoveries;
    for (label, message, target, account, status, calls) in [
        (
            "id_alone",
            "Find inventory tools.",
            &selected,
            None,
            "ambiguous",
            0,
        ),
        (
            "guessed",
            "Check inventory.",
            &selected,
            Some("warehouse-a"),
            "ambiguous",
            0,
        ),
        (
            "missing",
            "Inspect warehouse-b.",
            &app["id"],
            None,
            "unavailable",
            0,
        ),
        (
            "named",
            "Inspect warehouse-a.",
            &selected,
            None,
            "summaries",
            1,
        ),
        (
            "load_named",
            "Inspect warehouse-a.",
            &selected,
            None,
            "loaded",
            1,
        ),
        (
            "load_missing",
            "Inspect warehouse-b.",
            &app["id"],
            None,
            "unavailable",
            1,
        ),
        (
            "load_guessed",
            "Find inventory.",
            &selected,
            Some("warehouse-a"),
            "ambiguous",
            1,
        ),
        ("history", "Search again.", &selected, None, "ambiguous", 1),
    ] {
        let requests = fixture.issuer.state().requests;
        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), message).await);
        let call = provider.next().await;
        let intent = if label.starts_with("load_") {
            "load"
        } else {
            "discover"
        };
        let mut args = json!({"intent":intent, "query":TOOL, "target":target});
        if let Some(account) = account {
            args["account"] = json!(account);
        }
        let (next, result) = search(&mut provider, call, label, args).await;
        assert_eq!(result["status"], status, "{label} {result}");
        assert_eq!(result.get("inputSchema").is_some(), label == "load_named");
        if label != "named" {
            assert_eq!(fixture.issuer.state().requests, requests, "{label}");
        }
        assert_eq!(
            fixture.issuer.state().discoveries,
            before + calls,
            "{label}"
        );
        fixture
            .issuer
            .assert_redacted(next.body.to_string().as_bytes());
        chat_reply(next, &mut stream, "Checked.").await;
    }

    // Legacy detail must still check the live definition. A rejected token
    // invalidates the fresh listing, even when rotation retains the revision.
    fixture.issuer.state().grants[0].rejected = true;
    let settings = Settings {
        daemon: &daemon,
        token: &desktop,
        client: &client,
        issuer: &fixture.issuer,
    };
    settings.json(Method::GET, &format!("/{id}"), None).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Inspect warehouse-a again.")
            .await,
    );
    let call = provider.next().await;
    let (next, result) = search(
        &mut provider,
        call,
        "rotate",
        json!({"query":TOOL, "intent":"discover", "target":selected}),
    )
    .await;
    assert_eq!(result["status"], "summaries", "{result}");
    assert_eq!(fixture.issuer.state().refreshes, 1);
    assert_eq!(fixture.issuer.state().discoveries, before + 2);
    fixture
        .issuer
        .assert_redacted(next.body.to_string().as_bytes());
    chat_reply(next, &mut stream, "Checked again.").await;
    fixture.stop_daemon(daemon).await;
}

#[tokio::test]
async fn concurrent_discovery_rotates_the_refresh_token_once_and_persists_it() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let fixture = OAuthFixture::start(Protocol::Modern).await;
    fixture.config(&db, None);
    fixture.issuer.state().lifetime = Duration::from_secs(5);
    let provider = Provider::start().await;
    let daemon = launch(&db, &provider).await;
    let client = unauthenticated_client();
    let desktop = pair(&daemon, &client, "Refreshing desktop").await;
    let peer = pair(&daemon, &client, "Second desktop").await;
    let settings = Settings {
        daemon: &daemon,
        token: &desktop,
        client: &client,
        issuer: &fixture.issuer,
    };
    let app = settings.app().await;
    let id = app["id"].as_str().unwrap();
    let detail = format!("/{id}");
    let attempt = settings.authorize(id, json!({})).await;
    let redirect = fixture.browser_redirect(&attempt).await;
    assert!(callback(&fixture.issuer, redirect).await.is_success());
    settings.outcome(&attempt, "connected").await;
    assert_eq!(fixture.issuer.state().refreshes, 0);
    let expires = fixture.issuer.state().grants[0].expires;
    tokio::time::sleep_until((expires + Duration::from_millis(100)).into()).await;

    let other = Settings {
        token: &peer,
        ..settings
    };
    let (first, second) = tokio::join!(
        settings.json(Method::GET, &detail, None),
        other.json(Method::GET, &detail, None),
    );
    for result in [first, second] {
        assert_eq!(connection(&result)["status"], "connected");
        assert_eq!(connection(&result)["tools"][0]["name"], TOOL);
    }
    assert_eq!(fixture.issuer.state().refreshes, 1);
    fixture.stop_daemon(daemon).await;

    let expires = fixture.issuer.state().grants[0].expires;
    fixture.issuer.state().lifetime = Duration::from_secs(3600);
    tokio::time::sleep_until((expires + Duration::from_millis(100)).into()).await;
    let daemon = launch(&db, &provider).await;
    let settings = Settings {
        daemon: &daemon,
        token: &desktop,
        client: &client,
        issuer: &fixture.issuer,
    };
    let restored = settings.json(Method::GET, &detail, None).await;
    assert_eq!(connection(&restored)["status"], "connected");
    assert_eq!(connection(&restored)["tools"][0]["name"], TOOL);
    assert_eq!(fixture.issuer.state().exchanges, 1);
    assert_eq!(fixture.issuer.state().refreshes, 2);

    fixture.issuer.state().grants[0].rejected = true;
    let rejected = settings.json(Method::GET, &detail, None).await;
    assert_eq!(connection(&rejected)["status"], "authorization_required");
    let recovered = settings.json(Method::GET, &detail, None).await;
    assert_eq!(connection(&recovered)["status"], "connected");
    assert_eq!(fixture.issuer.state().refreshes, 3);
    fixture.stop_daemon(daemon).await;
}
