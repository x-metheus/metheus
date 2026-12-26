//! Tool Discovery measurements at the Conversation, provider and MCP boundaries.
//! `cargo test --locked -p metheus-agent-daemon --test conversation tool_discovery -- --nocapture`
//! reports migration deltas. The six ordinary-chat baselines use the same fresh Bot,
//! no paired devices and either no MCP Connection or one always-allowed inventory.

use super::scheduled_tasks::{TOOL, tool_definition};
use super::*;

const GREETING: &str = "What is 3 times 4?";
const CLAUDE: &str = "claude-haiku-4-5";

// Frozen #353 names without MCP. Inventory also offered mcp_call and mcp_list.
const BASELINE_TOOLS: &[&str] = &[
    "ask_question",
    "card_components",
    "discover_scheduled_tasks",
    "forget_user_memory",
    "http_request",
    "inspect_user_memory",
    "mcp_register",
    "message",
    "recall",
    "redirect_work",
    "remember_user_memory",
    "request_credential",
    "set_bot_duties",
    "set_status",
    "show_card",
    "stop_work",
    "task",
    "vault_list",
    "wait",
    "web_fetch",
    "web_search",
    "work_status",
];

// Additions need usage and serialized cost evidence in progressive-tool-inventory.md.
const CORE: &[&str] = &[
    "message",
    "redirect_work",
    "stop_work",
    "task",
    "tool_search",
    "wait",
    "work_status",
];
const CORE_WITH_INVENTORY: &[&str] = &[
    "mcp_call",
    "mcp_list",
    "message",
    "redirect_work",
    "stop_work",
    "task",
    "tool_search",
    "wait",
    "work_status",
];

#[derive(Debug, Clone, Copy)]
enum Api {
    Chat,
    Responses,
    Messages,
}

#[derive(Debug, Clone, Copy)]
enum Connection {
    Absent,
    Inventory,
}

fn native_names(call: &ProviderCall) -> Vec<&str> {
    call.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            tool.get("function").unwrap_or(tool)["name"]
                .as_str()
                .unwrap()
        })
        .collect()
}

fn model_input(call: &ProviderCall) -> &[Value] {
    call.body
        .get("input")
        .unwrap_or(&call.body["messages"])
        .as_array()
        .unwrap()
}

fn system_input(call: &ProviderCall) -> Vec<String> {
    let body = &call.body;
    [body.get("instructions"), body.get("system")]
        .into_iter()
        .flatten()
        .chain(
            model_input(call)
                .iter()
                .filter(|item| item["role"] == "system" || item["role"] == "developer"),
        )
        .map(Value::to_string)
        .collect()
}

fn measure(call: &ProviderCall, api: Api, connection: Connection) {
    let body = &call.body;
    let input = model_input(call);
    assert_eq!(input.last().unwrap()["role"], "user");
    assert!(
        input.last().unwrap()["content"]
            .to_string()
            .contains(GREETING)
    );
    // Compact JSON values, including every system/developer message and the entire
    // native tools array (descriptions, schemas and guidance). Exclude user history.
    let tools = body["tools"].to_string().len();
    let instructions = system_input(call);
    let system: usize = instructions.iter().map(String::len).sum();
    assert!(system > 0);
    // Immutable ordinary-chat baseline at e943d7a5, captured in #353.
    let baseline: [usize; 3] = match (api, connection) {
        (Api::Chat, Connection::Absent) => [15941, 2291, 18232],
        (Api::Chat, Connection::Inventory) => [17875, 2291, 20166],
        (Api::Responses, Connection::Absent) => [15985, 2238, 18223],
        (Api::Responses, Connection::Inventory) => [17923, 2238, 20161],
        (Api::Messages, Connection::Absent) => [15941, 2263, 18204],
        (Api::Messages, Connection::Inventory) => [17875, 2263, 20138],
    };
    let current = [tools, system, tools + system];
    let delta: [isize; 3] =
        std::array::from_fn(|i| current[i].cast_signed() - baseline[i].cast_signed());
    eprintln!(
        "{api:?} {connection:?} bytes [tools, system, combined] {current:?}, delta {delta:+?}"
    );
    assert!(
        current[2] <= baseline[2],
        "{api:?} {connection:?} {current:?} exceeds {baseline:?}"
    );
    let expected = match connection {
        Connection::Absent => CORE,
        Connection::Inventory => CORE_WITH_INVENTORY,
    };
    assert_eq!(native_names(call), expected, "{api:?} {connection:?}");
    assert!(!instructions.join(" ").contains("set_status"));
    for tool in body["tools"].as_array().unwrap() {
        let tool = tool.get("function").unwrap_or(tool);
        let schema = tool.get("parameters").unwrap_or(&tool["input_schema"]);
        assert_eq!(
            schema["properties"]["purpose"].is_object(),
            matches!(tool["name"].as_str(), Some("task" | "mcp_call")),
            "{tool}"
        );
    }
    // Guidance can mention a deferred name in prose. No system message may carry
    // a schema, including a definition serialized inside a text block.
    let system_text = instructions.concat().replace("\\\"", "\"");
    assert!(system_text.contains("tool_search"));
    assert!(!system_text.contains("discover_scheduled_tasks"));
    for key in [
        "properties",
        "parameters",
        "inputSchema",
        "input_schema",
        "$schema",
    ] {
        assert!(
            !system_text.contains(&format!("\"{key}\"")),
            "schema in {api:?} system input: {key}"
        );
    }
    for name in BASELINE_TOOLS
        .iter()
        .copied()
        .chain([TOOL])
        .filter(|name| !expected.contains(name))
    {
        assert!(
            !system_text.contains(&format!("\"{name}\"")),
            "embedded definition for {name}"
        );
    }
    if matches!(connection, Connection::Inventory) {
        for name in ["mcp_call", "mcp_list"] {
            let definition = tool_definition(call, name).unwrap();
            assert!(
                definition["description"]
                    .as_str()
                    .unwrap()
                    .contains("tool_search")
            );
            eprintln!(
                "{api:?} {name} definition bytes {}",
                definition.to_string().len()
            );
        }
    }
    if matches!(connection, Connection::Absent) {
        for tool in body["tools"].as_array().unwrap() {
            let name = tool.get("function").unwrap_or(tool)["name"]
                .as_str()
                .unwrap();
            eprintln!("{api:?} {name} definition bytes {}", tool.to_string().len());
        }
    }
}

struct Script {
    api: Api,
    provider: Provider,
    requests: usize,
    discoveries: usize,
    searches: usize,
}

impl Script {
    async fn next(&mut self) -> ProviderCall {
        let call = self.provider.next().await;
        self.requests += 1;
        match self.api {
            Api::Chat => call.assert_request(CHAT_PATH, MODEL, BOOTSTRAP_KEY),
            Api::Messages => call.assert_request(MESSAGES_PATH, CLAUDE, ANTHROPIC_KEY),
            Api::Responses => {
                assert_eq!(call.uri.path(), "/schedule/responses");
                assert_eq!(call.body["model"], MODEL);
                assert_eq!(call.body["stream"], true);
            }
        }
        assert!(!call.body.to_string().contains(CREDENTIAL));
        call
    }

    async fn invoke(
        &mut self,
        call: ProviderCall,
        id: &str,
        name: &str,
        args: Value,
    ) -> (ProviderCall, String) {
        assert!(tool_definition(&call, name).is_some(), "{name}");
        let offered = call.serialized_tools.clone();
        match self.api {
            Api::Chat => call.tools(&[(id, name, args)]).await,
            Api::Responses => {
                provider_settings::send_responses_tool(call, &format!("fc_{id}"), id, name, args)
                    .await
            }
            Api::Messages => scheduled_tasks::messages_tool(call, id, name, args).await,
        }
        let next = self.next().await;
        // Count the newly completed pair once, even when subsequent requests replay it.
        let [.., assistant, output] = model_input(&next) else {
            panic!("missing {name} call/result pair")
        };
        let (observed, result) = match self.api {
            Api::Chat => {
                let tool = &assistant["tool_calls"][0];
                assert_eq!(tool["id"], id);
                assert_eq!(output["role"], "tool");
                assert_eq!(output["tool_call_id"], id);
                (&tool["function"]["name"], &output["content"])
            }
            Api::Responses => {
                assert_eq!(assistant["call_id"], id);
                assert_eq!(output["type"], "function_call_output");
                assert_eq!(output["call_id"], id);
                (&assistant["name"], &output["output"])
            }
            Api::Messages => {
                let tool = &assistant["content"][0];
                assert_eq!(tool["id"], id);
                let block = &output["content"][0];
                assert_eq!(block["type"], "tool_result");
                assert_eq!(block["tool_use_id"], id);
                (&tool["name"], &block["content"])
            }
        };
        assert_eq!(observed, name);
        let text = result
            .as_str()
            .or_else(|| result[0]["text"].as_str())
            .expect("text tool result")
            .to_owned();
        if matches!(name, "mcp_list" | "tool_search") {
            self.discoveries += 1;
        }
        if name == "tool_search" {
            self.searches += 1;
        } else {
            assert_eq!(
                next.serialized_tools, offered,
                "visibility changed after {name}"
            );
        }
        (next, text)
    }

    async fn reply(&self, call: ProviderCall, stream: &mut ReplyStream, text: &str) {
        match self.api {
            Api::Chat => {
                call.text(text).await;
            }
            Api::Responses => provider_settings::send_responses_reply(call, text).await,
            Api::Messages => call.messages_reply(text).await,
        }

        assert_eq!(stream.expect("committed").await["text"], text);
        assert!(stream.next().await.is_none());
    }
}

async fn start_script(
    api: Api,
    connection: Connection,
    db: &std::path::Path,
    peer: &Mcp,
) -> (Daemon, Script, Option<Value>) {
    let client = http_client();
    let (daemon, provider) = match api {
        Api::Responses => {
            let (daemon, upstream) = provider_settings::start_responses(db).await;
            (daemon, upstream.provider)
        }
        Api::Chat | Api::Messages => {
            let provider = Provider::start_with_observers(ObserverReplies::Scripted).await;
            let daemon = Daemon::start(db, &provider).await;
            if matches!(api, Api::Messages) {
                put_settings(
                    &client,
                    &daemon,
                    json!({"provider":"anthropic", "model":CLAUDE, "apiKey":ANTHROPIC_KEY}),
                    StatusCode::OK,
                )
                .await;
            }
            (daemon, provider)
        }
    };
    let inventory = match connection {
        Connection::Absent => None,
        Connection::Inventory => {
            let mut draft = peer.draft();
            draft["permission"] = json!("always_allow");
            Some(app(&daemon, Method::POST, "", Some(draft)).await)
        }
    };
    (
        daemon,
        Script {
            api,
            provider,
            requests: 0,
            discoveries: 0,
            searches: 0,
        },
        inventory,
    )
}

async fn scenario(api: Api, connection: Connection) {
    let dir = tempfile::tempdir().unwrap();
    let peer = Mcp::with_pages("find_item", ToolPages::Split).await;
    let client = http_client();
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let (daemon, mut script, inventory) = start_script(api, connection, &db, &peer).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), GREETING).await);
    let call = script.next().await;
    measure(&call, api, connection);
    let instructions = system_input(&call);
    let initial = call.serialized_tools.clone();
    script.reply(call, &mut stream, "12").await;
    assert_eq!((script.requests, script.discoveries), (1, 0));
    assert_eq!(traffic(&peer), [0, 0, 0]);

    let mut stream = send_text(
        &daemon,
        bot_id(&bot),
        SETTINGS_TOKEN,
        "List my tasks in Paris, then in Tokyo.",
    )
    .await;
    let first = script.next().await;
    assert_eq!(first.serialized_tools, initial);
    assert!(tool_definition(&first, TOOL).is_none());
    let (mut call, result) = script
        .invoke(
            first,
            "discover",
            "tool_search",
            json!({"query":"load plan management", "source":"builtin"}),
        )
        .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["status"], "loaded");
    assert_eq!(result["target"], TOOL);
    let native = tool_definition(&call, TOOL).unwrap();
    let schema = native.get("parameters").unwrap_or(&native["input_schema"]);
    assert!(
        schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("action"))
    );
    let loaded = call.serialized_tools.clone();
    for (id, zone) in [("paris", "Europe/Paris"), ("tokyo", "Asia/Tokyo")] {
        let (next, result) = script
            .invoke(call, id, TOOL, json!({"action":"list", "timeZone":zone}))
            .await;
        call = next;
        assert_eq!(call.serialized_tools, loaded);
        let listed: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(listed["timeZone"], zone);
        assert_eq!(listed["plans"], json!([]));
    }
    script.reply(call, &mut stream, "No tasks.").await;
    assert_eq!((script.requests, script.discoveries), (5, 1));
    let other = daemon.create(&client).await;
    for id in [bot_id(&bot), bot_id(&other)] {
        let mut stream = ReplyStream::new(daemon.send(&client, id, GREETING).await);
        let call = script.next().await;
        assert_eq!(call.serialized_tools, initial);
        script.reply(call, &mut stream, "12").await;
    }
    assert_eq!((script.requests, script.discoveries), (7, 1));
    assert_eq!(traffic(&peer), [0, 0, 0]);
    if let Some(app) = &inventory {
        exercise_mcp(&mut script, &daemon, bot_id(&bot), app, &peer).await;
    }
    let request = "Schedule a parcel check at noon on 2099-02-03 in Europe/Paris.";
    let mut stream = send_text(&daemon, bot_id(&bot), SETTINGS_TOKEN, request).await;
    let first = script.next().await;
    assert_eq!(first.serialized_tools, initial);
    let (call, result) = script
        .invoke(
            first,
            "lookup",
            "tool_search",
            json!({"query":"scheduled_tasks"}),
        )
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap()["status"],
        "loaded"
    );
    assert_eq!(call.serialized_tools, loaded);
    let (call, result) = script
        .invoke(
            call,
            "again",
            "tool_search",
            json!({"query":"scheduled_tasks"}),
        )
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap()["status"],
        "already_loaded"
    );
    assert_eq!(call.serialized_tools, loaded);
    let (call, result) = script
        .invoke(
            call,
            "repeat",
            "tool_search",
            json!({"query":"加载计划管理", "source":"builtin"}),
        )
        .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["status"], "already_loaded");
    assert_eq!(result["target"], TOOL);
    assert_eq!(call.serialized_tools, loaded);
    assert!(
        scheduled_tasks::plans(&daemon, &client, bot_id(&bot))
            .await
            .is_empty()
    );
    let (call, result) = script
        .invoke(
            call,
            "save",
            TOOL,
            json!({
                "action":"create", "name":"Parcel check", "localTime":"2099-02-03T12:00:00",
                "timeZone":"Europe/Paris", "instructions":"Check the parcel.", "evidence":request
            }),
        )
        .await;
    let saved: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(saved["plan"]["name"], "Parcel check", "{result}");
    assert_eq!(
        scheduled_tasks::plans(&daemon, &client, bot_id(&bot)).await,
        [saved["plan"].clone()]
    );
    script.reply(call, &mut stream, "Scheduled.").await;
    let counts = match connection {
        Connection::Absent => (12, 4, 4),
        Connection::Inventory => (18, 6, 4),
    };
    assert_eq!(
        (script.requests, script.discoveries, script.searches),
        counts
    );
    eprintln!(
        "{api:?} {connection:?} model requests {}, discovery calls {} ({} tool_search), MCP [starts, list pages, call attempts] {:?}",
        script.requests,
        script.discoveries,
        script.searches,
        traffic(&peer)
    );
    // Follow-up checks are separate from the fixed task counts above.
    for (id, first) in [(bot_id(&bot), TOOL), (bot_id(&other), "ask_bot")] {
        let mut stream = send_text(&daemon, id, SETTINGS_TOKEN, "Which tools are available?").await;
        let call = script.next().await;
        assert_eq!(call.serialized_tools, initial);
        let (next, result) = script
            .invoke(
                call,
                "recent",
                "tool_search",
                json!({"source":"builtin", "query":"", "summaries_only":true}),
            )
            .await;
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["candidates"][0]["target"], first, "{result}");
        if id == bot_id(&other) {
            assert_eq!(
                result["candidates"][1]["target"], "ask_question",
                "{result}"
            );
        }
        assert_eq!(next.serialized_tools, initial);
        script.reply(next, &mut stream, "Checked.").await;
    }
    if let Some(app) = inventory {
        bilingual_mcp(&mut script, &daemon, bot_id(&bot), &app, &peer).await;
    } else {
        let id = bot_id(&bot);
        let mut stream = ReplyStream::new(daemon.send(&client, id, "What do you remember?").await);
        let first = script.next().await;
        assert_eq!(first.serialized_tools, initial);
        let (next, result) = script
            .invoke(
                first,
                "find_memory",
                "tool_search",
                json!({"query":"查看记忆", "source":"builtin"}),
            )
            .await;
        let found: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(found["target"], "inspect_user_memory");
        let loaded = next.serialized_tools.clone();
        let (next, result) = script
            .invoke(next, "inspect", "inspect_user_memory", json!({}))
            .await;
        assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), json!([]));
        assert_eq!(next.serialized_tools, loaded);
        script
            .reply(next, &mut stream, "No saved preferences.")
            .await;
        let timeline = daemon.snapshot(&client, id).await.to_string();
        assert!(timeline.contains("No saved preferences."));
        assert!(!timeline.contains("查看记忆"));
        assert!(!timeline.contains("inspect_user_memory"));
    }
    check_http_registration(&daemon, &mut script, bot_id(&bot), "loaded").await;
    assert!(script.provider.calls.try_recv().is_err());
    daemon.stop().await;

    // Toggle one real registration, keeping the model, configuration and greeting fixed.
    let db = dir.path().join("without-http/.metheus/metheus.sqlite3");
    provision_settings(&db);
    std::fs::write(
        daemon_home(&db).join("config.toml"),
        format!(
            "listen_port = 0\nhost_tools_enabled = false\nhttp_request_enabled = false\n{VAULT_FIXTURE_CONFIG}"
        ),
    )
    .unwrap();
    let (daemon, mut script, _) = start_script(api, connection, &db, &peer).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), GREETING).await);
    let call = script.next().await;
    assert_eq!(call.serialized_tools, initial);
    assert_eq!(system_input(&call), instructions);
    script.reply(call, &mut stream, "12").await;
    check_http_registration(&daemon, &mut script, bot_id(&bot), "no_match").await;
    daemon.stop().await;
}

async fn check_http_registration(daemon: &Daemon, script: &mut Script, id: &str, expected: &str) {
    let mut stream = send_text(daemon, id, SETTINGS_TOKEN, "Find the HTTP tool.").await;
    let call = script.next().await;
    let (call, result) = script
        .invoke(
            call,
            "http",
            "tool_search",
            json!({"source":"builtin", "query":"http_request"}),
        )
        .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["status"], expected, "{result}");
    assert_eq!(
        tool_definition(&call, "http_request").is_some(),
        expected == "loaded"
    );
    script.reply(call, &mut stream, "Checked.").await;
}

/// Cumulative server/discover requests, tools/list pages and tools/call attempts.
pub(super) fn traffic(peer: &Mcp) -> [usize; 3] {
    [
        peer.state.starts.load(Ordering::SeqCst),
        peer.discoveries(),
        peer.calls(),
    ]
}

async fn exercise_mcp(script: &mut Script, daemon: &Daemon, id: &str, app: &Value, peer: &Mcp) {
    let mut stream = send_text(daemon, id, SETTINGS_TOKEN, "List my connected accounts.").await;
    let call = script.next().await;
    let (next, result) = script.invoke(call, "accounts", "mcp_list", json!({})).await;
    let accounts: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(accounts[0]["id"], app["id"]);
    assert_eq!(accounts[0]["account"], "Warehouse A");
    assert!(accounts[0].get("tools").is_none());
    script.reply(next, &mut stream, "Warehouse A.").await;
    assert_eq!((script.requests, script.discoveries), (9, 2));
    assert_eq!(traffic(peer), [0, 0, 0]);

    let mut stream = send_text(daemon, id, SETTINGS_TOKEN, "Find bolts in Warehouse A.").await;
    let call = script.next().await;
    let (next, result) = script
        .invoke(call, "direct", "mcp_call", args(app, "find_item", "bolts"))
        .await;
    assert!(result.contains("fixture done"));
    script.reply(next, &mut stream, "Found bolts.").await;
    assert_eq!((script.requests, script.discoveries), (11, 2));
    // A cold direct call currently traverses both pages twice, reusing one session.
    assert_eq!(traffic(peer), [1, 4, 1]);

    let mut stream = send_text(daemon, id, SETTINGS_TOKEN, "List tools for Warehouse A.").await;
    let call = script.next().await;
    let (next, result) = script
        .invoke(call, "detail", "mcp_list", json!({"app":app["id"]}))
        .await;
    let detail: Value = serde_json::from_str(&result).unwrap();
    let tools = detail[0]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    for (tool, name) in tools.iter().zip(["find_item", "change_item"]) {
        assert_eq!(tool["name"], name);
        assert_eq!(
            tool["inputSchema"],
            serde_json::from_str::<Value>(SCHEMA).unwrap()
        );
        assert!(tool_definition(&next, name).is_none());
    }
    script
        .reply(next, &mut stream, "Find and change inventory items.")
        .await;
    assert_eq!(traffic(peer), [1, 6, 1]);
    assert_eq!((script.requests, script.discoveries), (13, 3));
}

async fn bilingual_mcp(script: &mut Script, daemon: &Daemon, id: &str, app: &Value, peer: &Mcp) {
    let mut stream = send_text(
        daemon,
        id,
        SETTINGS_TOKEN,
        "请用Fixture inventory查一下 Warehouse A 的螺栓库存。",
    )
    .await;
    let mut call = script.next().await;
    let initial = call.serialized_tools.clone();
    let target = app["id"].as_str().unwrap();
    for (label, query, expected) in [
        ("en_register", "add connection", "mcp_register"),
        ("zh_register", "请添加连接", "mcp_register"),
        ("en_list", "show my connected apps", "mcp_list"),
        ("zh_list", "请列出账号", "mcp_list"),
        ("en_call", "call a connected MCP tool", "mcp_call"),
        ("zh_call", "帮我调用应用工具", "mcp_call"),
        ("en_app", "look in Fixture inventory", target),
        ("zh_app", "请用Fixture inventory查库存", target),
    ] {
        let (next, result) = script
            .invoke(
                call,
                label,
                "tool_search",
                json!({"query":query, "summaries_only":true}),
            )
            .await;
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["status"], "summaries", "{label}: {result}");
        assert!(
            result["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .take(5)
                .any(|c| c["target"] == expected),
            "{label}: {result}"
        );
        assert!(!result.to_string().contains("inputSchema"));
        assert_eq!(next.serialized_tools, initial);
        assert_eq!(traffic(peer), [1, 6, 1]);
        call = next;
    }
    let (call, result) = script
        .invoke(
            call,
            "select",
            "tool_search",
            json!({"intent":"load", "target":target, "query":"find_item", "account":"Warehouse A"}),
        )
        .await;
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["status"], "loaded", "{result}");
    assert_eq!(result["tool"], "find_item");
    assert_eq!(
        result["inputSchema"],
        serde_json::from_str::<Value>(SCHEMA).unwrap()
    );
    assert_eq!(call.serialized_tools, initial);
    assert_eq!(traffic(peer), [1, 8, 1]);
    let (next, result) = script
        .invoke(
            call,
            "selected",
            "mcp_call",
            args(app, "find_item", "bolts"),
        )
        .await;
    assert!(result.contains("fixture done"), "{result}");
    assert_eq!(traffic(peer), [1, 12, 2]);
    script.reply(next, &mut stream, "查到了。").await;
}

#[tokio::test]
async fn chat_completions() {
    for connection in [Connection::Absent, Connection::Inventory] {
        scenario(Api::Chat, connection).await;
    }
}

#[tokio::test]
async fn responses() {
    for connection in [Connection::Absent, Connection::Inventory] {
        scenario(Api::Responses, connection).await;
    }
}

#[tokio::test]
async fn anthropic_messages() {
    for connection in [Connection::Absent, Connection::Inventory] {
        scenario(Api::Messages, connection).await;
    }
}
