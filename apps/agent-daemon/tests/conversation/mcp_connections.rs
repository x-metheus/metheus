use std::collections::HashMap;
use std::sync::Mutex;

use super::*;

#[derive(Clone, Copy)]
enum Pair {
    Workspaces,
    Users,
}

impl Pair {
    fn account(self, slot: usize) -> &'static str {
        if matches!(self, Self::Users) && slot == 1 {
            "user-b"
        } else {
            "user-a"
        }
    }

    fn email(self, slot: usize) -> &'static str {
        if self.account(slot) == "user-a" {
            "alex@example.test"
        } else {
            "bailey@example.test"
        }
    }

    fn workspace(self, slot: usize) -> &'static str {
        if matches!(self, Self::Workspaces) && slot == 1 {
            "South workspace"
        } else {
            "North workspace"
        }
    }

    fn name(self, slot: usize) -> &'static str {
        match self {
            Self::Workspaces => self.workspace(slot),
            Self::Users => self.email(slot),
        }
    }

    fn shared_name(self) -> &'static str {
        match self {
            Self::Workspaces => self.email(0),
            Self::Users => self.workspace(0),
        }
    }
}

#[derive(Default)]
struct Ledger {
    selected: usize,
    grants: Vec<usize>,
    expired: [bool; 2],
    revoked: [bool; 2],
    unavailable: [bool; 2],
    crossed_refresh: Option<usize>,
    sessions: HashMap<String, usize>,
    crossed_sessions: usize,
    discoveries: [usize; 2],
    refreshes: [usize; 2],
    calls: Vec<(usize, usize)>,
    lose_write: bool,
}

type StateHandle = (Pair, Arc<Mutex<Ledger>>);

fn access(grant: usize) -> String {
    format!("fixture-access-token-{grant}")
}
fn refresh(grant: usize) -> String {
    format!("fixture-refresh-token-{grant}")
}
fn private(slot: usize) -> &'static str {
    ["private record one", "private record two"][slot]
}
fn exclusive_tool(slot: usize) -> &'static str {
    ["north_only", "south_only"][slot]
}

async fn begin(State((_, ledger)): State<StateHandle>, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(body["providerId"], "linear");
    let slot = ledger.lock().unwrap().selected;
    let mut callback = reqwest::Url::parse(body["callbackUrl"].as_str().unwrap()).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("state", body["localState"].as_str().unwrap())
        .append_pair("brokerState", body["challenge"].as_str().unwrap())
        .append_pair("code", &slot.to_string());
    Json(json!({"url":callback.as_str()}))
}

async fn grant(State((_, ledger)): State<StateHandle>, Json(body): Json<Value>) -> Response {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut ledger = ledger.lock().unwrap();
    let slot = match body["grantType"].as_str() {
        Some("authorization_code") => {
            let challenge = ring::digest::digest(
                &ring::digest::SHA256,
                body["verifier"].as_str().unwrap().as_bytes(),
            );
            assert_eq!(body["state"], URL_SAFE_NO_PAD.encode(challenge.as_ref()));
            body["code"].as_str().unwrap().parse::<usize>().unwrap()
        }
        Some("refresh_token") => {
            assert_eq!(body["providerId"], "linear");
            let id = ledger
                .grants
                .iter()
                .enumerate()
                .position(|(id, _)| body["refreshToken"] == refresh(id))
                .unwrap();
            let slot = ledger.grants[id];
            ledger.refreshes[slot] += 1;
            if ledger.revoked[slot] {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            if ledger.crossed_refresh == Some(slot) {
                let sibling = ledger
                    .grants
                    .iter()
                    .position(|grant| *grant != slot)
                    .unwrap();
                return Json(json!({"access_token":access(sibling),"refresh_token":refresh(sibling),"expires_in":3600,"token_type":"Bearer"})).into_response();
            }
            slot
        }
        _ => panic!("unexpected fixture grant request"),
    };
    let id = ledger.grants.len();
    ledger.grants.push(slot);
    ledger.expired[slot] = false;
    ledger.revoked[slot] = false;
    Json(json!({"access_token":access(id),"refresh_token":refresh(id),"expires_in":3600,"token_type":"Bearer"})).into_response()
}

fn authorized(ledger: &Ledger, headers: &HeaderMap) -> Option<(usize, usize)> {
    let key = headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?;
    ledger
        .grants
        .iter()
        .copied()
        .enumerate()
        .find(|(id, slot)| !ledger.revoked[*slot] && !ledger.expired[*slot] && key == access(*id))
}

async fn identity(State((pair, ledger)): State<StateHandle>, headers: HeaderMap) -> Response {
    let ledger = ledger.lock().unwrap();
    let Some((_, slot)) = authorized(&ledger, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let name = if pair.account(slot) == "user-b" {
        "Bailey"
    } else {
        "Alex"
    };
    let workspace = if pair.workspace(slot) == "North workspace" {
        "workspace-a"
    } else {
        "workspace-b"
    };
    Json(json!({"data":{
        "viewer":{"id":pair.account(slot),"name":name,"email":pair.email(slot)},
        "organization":{"id":workspace,"name":pair.workspace(slot)}
    }}))
    .into_response()
}

async fn mcp(
    State((_, ledger)): State<StateHandle>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut ledger = ledger.lock().unwrap();
    let Some((grant, slot)) = authorized(&ledger, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let method = body["method"].as_str().unwrap();
    if method == "initialize" {
        let session = format!("fixture-session-{}", ledger.sessions.len());
        ledger.sessions.insert(session.clone(), grant);
        let result = json!({"protocolVersion":body["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"Fixture","version":"1"}});
        return (
            [("mcp-session-id", session)],
            Json(json!({"jsonrpc":"2.0","id":body["id"],"result":result})),
        )
            .into_response();
    }
    let session = headers
        .get("mcp-session-id")
        .and_then(|header| header.to_str().ok());
    if session.and_then(|session| ledger.sessions.get(session)) != Some(&grant) {
        ledger.crossed_sessions += 1;
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let result = match method {
        "notifications/initialized" => return StatusCode::ACCEPTED.into_response(),
        "tools/list" if ledger.unavailable[slot] => {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        "tools/list" => {
            ledger.discoveries[slot] += 1;
            let schema: Value = serde_json::from_str(SCHEMA).unwrap();
            let tools = ["find_item", exclusive_tool(slot)]
                .map(|name| json!({"name":name,"inputSchema":schema}));
            json!({"tools":tools})
        }
        "tools/call" => {
            assert!(
                ["find_item", exclusive_tool(slot)]
                    .contains(&body["params"]["name"].as_str().unwrap())
            );
            ledger.calls.push((slot, grant));
            if std::mem::take(&mut ledger.lose_write) {
                return Response::builder()
                    .header("content-type", "application/json")
                    .body(Body::from_stream(futures::stream::once(async {
                        Err::<String, _>(io::Error::other("fixture lost response"))
                    })))
                    .unwrap();
            }
            json!({"content":[{"type":"text","text":format!("{} {}", private(slot), access(grant))}]})
        }
        _ => panic!("unexpected fixture MCP request {method}"),
    };
    Json(json!({"jsonrpc":"2.0","id":body["id"],"result":result})).into_response()
}

async fn flow(
    daemon: &Daemon,
    route: &str,
    ledger: &Mutex<Ledger>,
    slot: usize,
    target: Option<&Value>,
) -> Value {
    ledger.lock().unwrap().selected = slot;
    app(daemon, Method::POST, &format!("{route}/oauth"), Some(json!({"callbackUrl":format!("{}/api/plugins/oauth/callback", daemon.url),"connectionId":target}))).await
}

async fn finish(flow: &Value, expected: StatusCode) -> String {
    let result = unauthenticated_client()
        .get(flow["url"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), expected);
    result.text().await.unwrap()
}

async fn converse(
    daemon: &Daemon,
    provider: &mut Provider,
    bot: &str,
    text: &str,
    name: &str,
    args: Value,
    reply: &str,
) -> String {
    let response = http_client()
        .post(format!("{}/bots/{bot}/messages", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"text":text}))
        .send()
        .await
        .unwrap();
    let mut events = ReplyStream::new(response);
    tool(provider.next().await, 1, name, args).await;
    let result = provider.next().await;
    let output = latest_result(&result).to_owned();
    chat_reply(result, &mut events, reply).await;
    output
}

fn assert_private(result: &str, slot: usize, connection: &Value) {
    assert!(result.contains(private(slot)), "{result}");
    assert!(result.contains(connection.as_str().unwrap()), "{result}");
    assert!(!result.contains(private(1 - slot)), "{result}");
    assert!(!result.contains("fixture-access-token"), "{result}");
}

async fn isolated_pair(pair: Pair) {
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let router = Router::new()
        .route("/api/plugins/oauth/start", post(begin))
        .route("/api/plugins/oauth/token", post(grant))
        .route("/graphql", post(identity))
        .route("/mcp", post(mcp))
        .with_state((pair, ledger.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let fixture = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("conversation/data/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = start_oauth_fixture(&db, &provider, &endpoint).await;
    let catalog = app(&daemon, Method::GET, "", None).await;
    let linear = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["official"]["serviceId"] == "linear")
        .unwrap();
    let route = format!("/{}", linear["id"].as_str().unwrap());
    let client = http_client();
    let peer = super::pair(&daemon, &client, "Approver").await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let permissions = |write| json!({"readPermission":"blocked","writePermission":write});
    app(
        &daemon,
        Method::PATCH,
        &route,
        Some(permissions("always_allow")),
    )
    .await;
    let first = flow(&daemon, &route, &ledger, 0, None).await;
    let second = flow(&daemon, &route, &ledger, 1, None).await;
    finish(&first, StatusCode::OK).await;
    let current = app(&daemon, Method::GET, &route, None).await;
    let a = &current["connections"][0]["id"];
    let call = |account: Option<&str>, connection: Option<&Value>, name, item| json!({"app":linear["id"],"account":account,"connection":connection,"tool":name,"arguments":{"item":item}});
    let result = converse(
        &daemon,
        &mut provider,
        bot,
        "Find the fixture item in Linear.",
        "mcp_call",
        call(None, None, "find_item", "sole"),
        "Found the item.",
    )
    .await;
    assert_private(&result, 0, a);
    finish(&second, StatusCode::OK).await;
    let counts = ledger.lock().unwrap().discoveries;
    let both = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(both["connectionCount"], 2);
    let b = &both["connections"][1]["id"];
    assert_ne!(a, b);
    for (slot, id) in [a, b].into_iter().enumerate() {
        let connection = &both["connections"][slot];
        assert_ne!(id, &linear["id"]);
        assert_eq!(connection["identity"]["accountId"], pair.account(slot));
        assert_eq!(
            connection["identity"]["workspaceName"],
            pair.workspace(slot)
        );
        assert!(
            connection["tools"]
                .to_string()
                .contains(exclusive_tool(slot))
        );
        assert!(
            !connection["tools"]
                .to_string()
                .contains(exclusive_tool(1 - slot))
        );
    }
    assert_eq!(ledger.lock().unwrap().discoveries, counts);
    let listed = converse(
        &daemon,
        &mut provider,
        bot,
        "Which Linear connections do I have?",
        "mcp_list",
        json!({}),
        "There are two connections.",
    )
    .await;
    for id in [&linear["id"], a, b] {
        assert!(listed.contains(id.as_str().unwrap()));
    }
    assert_eq!(ledger.lock().unwrap().discoveries, counts);
    for (text, account, selected, expected) in [
        ("Find the item in Linear.", None, None, "More than one"),
        ("Find the item in Linear.", None, Some(a), "More than one"),
        (
            "Find the item in Linear.",
            Some(pair.name(0)),
            Some(a),
            "More than one",
        ),
        (
            "Find the item in the shared account.",
            Some(pair.shared_name()),
            None,
            "More than one",
        ),
        (
            "Find the item in the North account.",
            Some("North"),
            None,
            "No MCP connection matches",
        ),
        (
            "Use the other account for the same item.",
            Some(pair.name(1)),
            Some(a),
            "No MCP connection matches",
        ),
    ] {
        let result = converse(
            &daemon,
            &mut provider,
            bot,
            text,
            "mcp_call",
            call(account, selected, "find_item", "refused"),
            "Which account or workspace should I use?",
        )
        .await;
        assert!(result.contains(expected), "{result}");
    }
    assert_eq!(ledger.lock().unwrap().discoveries, counts);
    assert_eq!(ledger.lock().unwrap().calls.len(), 1);
    let b_tools = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("List the tools in {}.", pair.name(1)),
        "mcp_list",
        json!({"app":linear["id"],"account":pair.name(1)}),
        "I found its tools.",
    )
    .await;
    assert!(b_tools.contains(exclusive_tool(1)) && !b_tools.contains(exclusive_tool(0)));
    let denied = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Check whether this tool is available in {}.", pair.name(1)),
        "mcp_call",
        call(Some(pair.name(1)), None, exclusive_tool(0), "wrong tool"),
        "That tool is unavailable there.",
    )
    .await;
    assert!(denied.contains("tool is unavailable"));
    let a_route = format!("{route}/connections/{}", a.as_str().unwrap());
    let b_route = format!("{route}/connections/{}", b.as_str().unwrap());
    for (slot, id, path) in [(0, a, &a_route), (1, b, &b_route)] {
        let result = converse(
            &daemon,
            &mut provider,
            bot,
            &format!(
                "Find the item in the {} Linear connection.",
                pair.name(slot)
            ),
            "mcp_call",
            call(Some(pair.name(slot)), None, "find_item", "exact"),
            "Found it in the requested connection.",
        )
        .await;
        assert_private(&result, slot, id);
        let before = ledger.lock().unwrap().discoveries;
        ledger.lock().unwrap().expired[slot] = true;
        let refreshed = app(&daemon, Method::POST, &format!("{path}/refresh"), None).await;
        assert_eq!(&refreshed["connections"][slot]["id"], id);
        assert_eq!(refreshed["connections"][slot]["status"], "connected");
        assert_eq!(
            ledger.lock().unwrap().discoveries[1 - slot],
            before[1 - slot]
        );
        let continued = converse(
            &daemon,
            &mut provider,
            bot,
            &format!("Use {} again.", pair.name(slot)),
            "mcp_call",
            call(
                Some(pair.name(slot)),
                Some(id),
                "find_item",
                "after refresh",
            ),
            "Found it using the same connection.",
        )
        .await;
        assert_private(&continued, slot, id);
    }
    assert_eq!(ledger.lock().unwrap().refreshes, [1, 1]);
    assert_eq!(
        ledger.lock().unwrap().calls,
        [(0, 0), (0, 0), (0, 2), (1, 1), (1, 3)]
    );
    let mismatch = flow(&daemon, &route, &ledger, 1, Some(a)).await;
    assert!(
        finish(&mismatch, StatusCode::BAD_REQUEST)
            .await
            .contains("different account or workspace")
    );
    let duplicate = flow(&daemon, &route, &ledger, 1, None).await;
    assert!(
        finish(&duplicate, StatusCode::BAD_REQUEST)
            .await
            .contains("already connected")
    );
    let saved = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(&saved["connections"], &both["connections"]);

    ledger.lock().unwrap().unavailable[0] = true;
    let unavailable = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Use {} again.", pair.name(0)),
        "mcp_call",
        call(Some(pair.name(0)), Some(a), "find_item", "unavailable"),
        "Reconnect the requested connection.",
    )
    .await;
    assert!(unavailable.contains("reconnect"));
    ledger.lock().unwrap().unavailable[0] = false;
    ledger.lock().unwrap().expired[0] = true;
    ledger.lock().unwrap().crossed_refresh = Some(0);
    let wrong = app(&daemon, Method::POST, &format!("{a_route}/refresh"), None).await;
    assert_eq!(wrong["connections"][0]["status"], "authorization_required");
    assert_eq!(wrong["connections"][1]["status"], "connected");
    assert_eq!(ledger.lock().unwrap().calls.len(), 5);
    ledger.lock().unwrap().crossed_refresh = None;
    finish(
        &flow(&daemon, &route, &ledger, 0, Some(a)).await,
        StatusCode::OK,
    )
    .await;
    let saved = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(&saved["connections"][0]["id"], a);
    let after = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Find the item in {} again.", pair.name(0)),
        "mcp_call",
        call(Some(pair.name(0)), Some(a), "find_item", "reconnected"),
        "Found the first connection’s item.",
    )
    .await;
    assert_private(&after, 0, a);
    let sibling = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Find the item in {} again.", pair.name(1)),
        "mcp_call",
        call(Some(pair.name(1)), Some(b), "find_item", "sibling"),
        "Found the second connection’s item.",
    )
    .await;
    assert_private(&sibling, 1, b);

    app(
        &daemon,
        Method::PATCH,
        &route,
        Some(permissions("requires_approval")),
    )
    .await;
    let mut events = daemon.events(&client, bot, 0).await;
    let mut reply = send_text(
        &daemon,
        bot,
        SETTINGS_TOKEN,
        &format!("Use {}.", pair.name(0)),
    )
    .await;
    tool(
        provider.next().await,
        1,
        "mcp_call",
        call(Some(pair.name(0)), None, "find_item", "sibling reconnect"),
    )
    .await;
    let pending = approval(&mut events).await;
    assert!(pending["target"].as_str().unwrap().contains(pair.name(0)));
    finish(
        &flow(&daemon, &route, &ledger, 1, Some(b)).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        answer(&daemon, bot, &pending, &peer).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(approval(&mut events).await["status"], "allowed");
    let approved = provider.next().await;
    assert_private(latest_result(&approved), 0, a);
    chat_reply(
        approved,
        &mut reply,
        "Found the item in the first connection.",
    )
    .await;

    let mut reply = send_text(
        &daemon,
        bot,
        SETTINGS_TOKEN,
        &format!("Use {}.", pair.name(1)),
    )
    .await;
    tool(
        provider.next().await,
        1,
        "mcp_call",
        call(Some(pair.name(1)), None, "find_item", "pending"),
    )
    .await;
    let pending = approval(&mut events).await;
    assert!(pending["target"].as_str().unwrap().contains(pair.name(1)));
    ledger.lock().unwrap().revoked[1] = true;
    let revoked = app(&daemon, Method::POST, &format!("{b_route}/refresh"), None).await;
    assert_eq!(
        revoked["connections"][1]["status"],
        "authorization_required"
    );
    assert_eq!(approval(&mut events).await["status"], "stale");
    assert_eq!(
        answer(&daemon, bot, &pending, &peer).await,
        StatusCode::CONFLICT
    );
    chat_reply(
        provider.next().await,
        &mut reply,
        "Reconnect the second connection.",
    )
    .await;
    app(
        &daemon,
        Method::PATCH,
        &route,
        Some(permissions("always_allow")),
    )
    .await;
    let result = converse(
        &daemon,
        &mut provider,
        bot,
        "Find the item in the second connection.",
        "mcp_call",
        call(None, Some(b), "find_item", "revoked"),
        "Reconnect the second connection.",
    )
    .await;
    assert!(
        result.contains("authorization") || result.contains("reconnect"),
        "{result}"
    );
    let omitted_selector = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Find the item in {}.", pair.name(1)),
        "mcp_call",
        call(None, None, "find_item", "named but revoked"),
        "Reconnect the requested account.",
    )
    .await;
    assert!(omitted_selector.contains("reconnect"), "{omitted_selector}");
    assert_eq!(ledger.lock().unwrap().calls.len(), 8);
    let unknown_args = call(None, None, "find_item", "unknown");
    ledger.lock().unwrap().lose_write = true;
    let result = converse(
        &daemon,
        &mut provider,
        bot,
        "Find the item in the available connection.",
        "mcp_call",
        unknown_args.clone(),
        "Retry the operation from Conversation activity.",
    )
    .await;
    assert!(result.contains("outcome is unknown"));
    let interrupted = tool_event(&mut events, "interrupted", None).await;
    let id = interrupted["id"].as_str().unwrap();
    assert!(interrupted["name"].as_str().unwrap().contains(pair.name(0)));
    finish(
        &flow(&daemon, &route, &ledger, 1, Some(b)).await,
        StatusCode::OK,
    )
    .await;
    finish(
        &flow(&daemon, &route, &ledger, 0, Some(a)).await,
        StatusCode::OK,
    )
    .await;
    daemon.stop().await;
    {
        let sqlite = rusqlite::Connection::open(&db).unwrap();
        let a_id = uuid::Uuid::parse_str(a.as_str().unwrap()).unwrap();
        let b_id = uuid::Uuid::parse_str(b.as_str().unwrap()).unwrap();
        assert_eq!(sqlite.execute(
            "UPDATE mcp_connections SET sealed = (SELECT sealed FROM mcp_connections WHERE id = ?2) WHERE id = ?1",
            rusqlite::params![a_id.as_bytes(), b_id.as_bytes()],
        ).unwrap(), 1);
    }
    let daemon = start_oauth_fixture(&db, &provider, &endpoint).await;
    let count = ledger.lock().unwrap().calls.len();
    let crossed = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Find the item in {}.", pair.name(0)),
        "mcp_call",
        call(Some(pair.name(0)), Some(a), "find_item", "crossed storage"),
        "The first connection could not be used.",
    )
    .await;
    assert!(crossed.contains("could not complete"), "{crossed}");
    assert_eq!(ledger.lock().unwrap().calls.len(), count);
    finish(
        &flow(&daemon, &route, &ledger, 0, Some(a)).await,
        StatusCode::OK,
    )
    .await;
    let mut events = daemon.events(&client, bot, 0).await;
    let blocked = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Repeat that operation in {}.", pair.name(0)),
        "mcp_call",
        call(Some(pair.name(0)), Some(a), "find_item", "unknown"),
        "Use the existing retry in Conversation activity.",
    )
    .await;
    assert!(blocked.contains("requires explicit retry"));
    let other = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Run the operation in {}.", pair.name(1)),
        "mcp_call",
        call(Some(pair.name(1)), Some(b), "find_item", "unknown"),
        "Completed in the second connection.",
    )
    .await;
    assert_private(&other, 1, b);
    let response = client
        .post(format!("{}/bots/{bot}/tools/{id}/retry", daemon.url))
        .bearer_auth(&peer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let completed = tool_event(&mut events, "completed", Some(id)).await;
    assert!(completed["name"].as_str().unwrap().contains(pair.name(0)));
    let calls = ledger.lock().unwrap().calls.clone();
    assert_eq!(
        calls
            .iter()
            .rev()
            .take(3)
            .map(|call| call.0)
            .collect::<Vec<_>>(),
        [0, 1, 0]
    );
    assert_ne!(calls[calls.len() - 1].1, calls[calls.len() - 3].1);
    ledger.lock().unwrap().lose_write = true;
    let result = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Run a new operation in {}.", pair.name(0)),
        "mcp_call",
        call(
            Some(pair.name(0)),
            Some(a),
            "find_item",
            "remove before retry",
        ),
        "The outcome is unknown.",
    )
    .await;
    assert!(result.contains("outcome is unknown"));
    let interrupted = tool_event(&mut events, "interrupted", None).await;
    let id = interrupted["id"].as_str().unwrap();
    assert_eq!(
        settings(&daemon, Method::DELETE, &a_route, None)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let response = client
        .post(format!("{}/bots/{bot}/tools/{id}/retry", daemon.url))
        .bearer_auth(&peer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let refused = tool_event(&mut events, "failed", Some(id)).await;
    assert!(refused["reason"].as_str().unwrap().contains("reconnect"));
    assert!(refused.get("retry").is_none());
    let removed = converse(
        &daemon,
        &mut provider,
        bot,
        "Use the removed connection.",
        "mcp_call",
        call(None, Some(a), "find_item", "removed"),
        "Reconnect the first connection.",
    )
    .await;
    assert!(removed.contains("reconnect"));
    daemon.stop().await;
    let daemon = start_oauth_fixture(&db, &provider, &endpoint).await;
    let remaining = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(remaining["connectionCount"], 1);
    assert_eq!(&remaining["connections"][0]["id"], b);
    assert!(!remaining.to_string().contains(pair.name(0)));
    let listed = converse(
        &daemon,
        &mut provider,
        bot,
        "Which Linear connections do I have?",
        "mcp_list",
        json!({}),
        "There is one connection.",
    )
    .await;
    assert!(listed.contains(b.as_str().unwrap()));
    assert!(!listed.contains(pair.name(0)));
    for (name, account) in [
        (pair.name(0), None),
        (pair.name(0), Some(pair.name(1))),
        (pair.shared_name(), None),
    ] {
        let result = converse(
            &daemon,
            &mut provider,
            bot,
            &format!("Find the item in {name}."),
            "mcp_call",
            call(account, None, "find_item", "named after removal"),
            "Clarify or reconnect the requested account or workspace.",
        )
        .await;
        assert!(result.contains("reconnect"), "{result}");
    }
    let conflicting = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Use {} to find the item in {}.", pair.name(1), pair.name(0)),
        "mcp_call",
        call(
            Some(pair.name(1)),
            Some(b),
            "find_item",
            "conflicting scope",
        ),
        "Clarify or reconnect the requested account or workspace.",
    )
    .await;
    assert!(conflicting.contains("reconnect"), "{conflicting}");
    assert_eq!(ledger.lock().unwrap().calls.len(), calls.len() + 1);
    let sole = converse(
        &daemon,
        &mut provider,
        bot,
        "Find a new item in Linear.",
        "mcp_call",
        call(None, None, "find_item", "sole after removal"),
        "Found it in the remaining connection.",
    )
    .await;
    assert_private(&sole, 1, b);
    finish(
        &flow(&daemon, &route, &ledger, 0, None).await,
        StatusCode::OK,
    )
    .await;
    let restored = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(restored["connectionCount"], 2);
    let reconnected = &restored["connections"][1]["id"];
    assert_ne!(reconnected, a);
    let result = converse(
        &daemon,
        &mut provider,
        bot,
        &format!("Find the item in {}.", pair.name(0)),
        "mcp_call",
        call(None, None, "find_item", "named after reconnecting"),
        "Found it in the reconnected account.",
    )
    .await;
    assert_private(&result, 0, reconnected);
    assert_eq!(ledger.lock().unwrap().crossed_sessions, 0);
    daemon.stop().await;
    if matches!(pair, Pair::Workspaces) {
        let mut command = Daemon::command(&db, &provider);
        command.env(
            "METHEUS_MCP_LINEAR_BROKER_ORIGIN",
            endpoint.strip_suffix("/mcp").unwrap(),
        );
        let daemon = Daemon::launch(command).await;
        let disabled = app(&daemon, Method::GET, &route, None).await;
        assert!(disabled["official"]["setupReason"].is_string());
        assert_eq!(
            disabled["connections"][0]["status"],
            "authorization_required"
        );
        let restart = settings(
            &daemon,
            Method::POST,
            &format!("{route}/oauth"),
            Some(json!({"callbackUrl":format!("{}/api/plugins/oauth/callback", daemon.url)})),
        )
        .await;
        assert_eq!(restart.status(), StatusCode::SERVICE_UNAVAILABLE);
        daemon.stop().await;

        // Emulate metadata from an earlier staging authorization without contacting Linear.
        let configured_broker = "https://previous-broker.invalid/";
        let sqlite = rusqlite::Connection::open(&db).unwrap();
        let connection = uuid::Uuid::parse_str(b.as_str().unwrap()).unwrap();
        assert_eq!(
            sqlite.execute(
                "UPDATE mcp_connections SET
                    configuration = json_set(configuration, '$.endpoint', 'https://mcp.linear.app/mcp'),
                    metadata = json_set(metadata, '$.oauth_broker', ?2)
                 WHERE id = ?1",
                rusqlite::params![connection.as_bytes(), configured_broker],
            ).unwrap(),
            1,
        );
        drop(sqlite);
        for (origin, status) in [
            (configured_broker, "connected"),
            (
                "https://replacement-broker.invalid/",
                "authorization_required",
            ),
        ] {
            std::fs::write(
                instance_root(&db).join("config.toml"),
                format!("listen_port = 0\nlinear_staging_broker_origin = {origin:?}\n"),
            )
            .unwrap();
            let daemon = Daemon::start(&db, &provider).await;
            let configured = app(&daemon, Method::GET, &route, None).await;
            assert_eq!(configured["connections"][0]["status"], status);
            assert!(!configured.to_string().contains(configured_broker));
            daemon.stop().await;
        }
    }
    fixture.abort();
}

#[tokio::test]
async fn mcp_isolates_two_workspace_grants() {
    isolated_pair(Pair::Workspaces).await;
}

#[tokio::test]
async fn mcp_isolates_two_distinct_user_accounts() {
    isolated_pair(Pair::Users).await;
}
