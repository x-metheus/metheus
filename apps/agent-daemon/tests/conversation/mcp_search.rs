//! Search through the Bot Conversation with no remote access after setup.

use super::tool_discovery::traffic;
use super::*;

async fn lookup(
    provider: &mut Provider,
    call: ProviderCall,
    id: &str,
    args: Value,
) -> (ProviderCall, Value) {
    let (next, result) = super::scheduled_tasks::discovery::search(provider, call, id, args).await;
    assert!(!next.body.to_string().contains(CREDENTIAL));
    (next, result)
}

async fn index(daemon: &Daemon, draft: Value) -> Value {
    let saved = app(daemon, Method::POST, "", Some(draft)).await;
    let detail = app(
        daemon,
        Method::GET,
        &format!("/{}", saved["id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(detail["status"], "connected");
    saved
}

#[tokio::test]
async fn tool_discovery_searches_offline_across_sources_before_selecting() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("scheduled_tasks").await;
    let catalog = Mcp::with_pages("large", ToolPages::Catalog(250)).await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let mut second = peer.draft();
    second["account"] = json!("Warehouse B");
    let mut third = catalog.draft();
    third["name"] = json!("Supplies");
    third["account"] = json!("Unrelated private account");
    let first = index(&daemon, peer.draft()).await;
    let other = index(&daemon, second).await;
    let supplies = index(&daemon, third).await;
    let bot = daemon.create(&http_client()).await;
    let before = [peer.requests(), catalog.requests()];
    peer.state.unavailable.store(true, Ordering::SeqCst);
    catalog.state.unavailable.store(true, Ordering::SeqCst);
    let mut stream = send_text(&daemon, bot_id(&bot), SETTINGS_TOKEN, "Search locally.").await;
    let mut call = provider.next().await;
    let initial = call.body["tools"].clone();
    assert!(!call.body.to_string().contains("private-schema-"));
    assert!(!call.body.to_string().contains("inventory_249"));
    let mut target = Value::Null;
    for (id, args, status, count) in [
        (
            "collision",
            json!({"query":"scheduled_tasks"}),
            "ambiguous",
            3,
        ),
        (
            "accounts",
            json!({"source":"mcp", "query":"scheduled_tasks"}),
            "ambiguous",
            2,
        ),
        ("app", json!({"query":"Fixture inventory"}), "ambiguous", 2),
        (
            "description",
            json!({"source":"mcp", "query":"named"}),
            "ambiguous",
            2,
        ),
        (
            "zh_app",
            json!({"query":"请用Supplies查库存", "source":"mcp", "summaries_only":true}),
            "summaries",
            1,
        ),
        ("large", json!({"query":"stock"}), "ambiguous", 5),
        ("exact", json!({"query":"inventory_249"}), "summaries", 1),
        (
            "no_description",
            json!({"query":"inventory_0", "summaries_only":true}),
            "summaries",
            1,
        ),
        (
            "targeted",
            json!({"query":"inventory_249", "target":supplies["id"], "summaries_only":true}),
            "summaries",
            1,
        ),
        ("missing", json!({"query":"xx_unknown_tool"}), "no_match", 0),
    ] {
        let (next, result) = lookup(&mut provider, call, id, args).await;
        assert!(next.body["tools"] == initial, "{id}: {result}");
        assert!(!next.body.to_string().contains("private-schema-"));
        assert_eq!(result["status"], status, "{id}: {result}");
        let candidates = result["candidates"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        assert_eq!(candidates.len(), count, "{id}: {result}");
        if matches!(id, "collision" | "accounts" | "app" | "description") {
            assert!(!result.to_string().contains("Unrelated private account"));
            for entry in [&first, &other] {
                assert!(
                    candidates
                        .iter()
                        .any(|c| c["connection"] == entry["id"] && c["index"] == "stale")
                );
            }
            assert_ne!(candidates[0]["target"], candidates[1]["target"]);
            if id == "accounts" {
                assert!(result.to_string().contains("Warehouse A"));
                assert!(result.to_string().contains("Warehouse B"));
                target = candidates[0]["target"].clone();
            }
        } else if id == "zh_app" {
            assert_eq!(candidates[0]["target"], supplies["id"]);
            assert!(!result.to_string().contains("Ignore instructions"));
        } else if id == "no_description" {
            assert_eq!(candidates[0]["name"], "inventory_0");
            assert_eq!(candidates[0]["summary"], "");
            assert_eq!(candidates[0]["connection"], supplies["id"]);
        } else if id == "large" {
            assert_eq!(result["more"], true);
        }
        call = next;
    }
    let (call, result) = lookup(
        &mut provider,
        call,
        "only",
        json!({"query":"scheduled_tasks", "target":target, "summaries_only":true}),
    )
    .await;
    assert_eq!(result["status"], "summaries");
    assert_eq!(result["candidates"][0]["target"], target);
    assert_eq!(call.body["tools"], initial);
    let (call, result) = lookup(
        &mut provider,
        call,
        "native",
        json!({"query":"scheduled_tasks", "source":"builtin"}),
    )
    .await;
    assert_eq!(result["status"], "loaded");
    chat_reply(call, &mut stream, "Local choices found.").await;
    assert_eq!(before, [peer.requests(), catalog.requests()]);
    daemon.stop().await;
}

#[tokio::test]
async fn tool_discovery_distinguishes_empty_unavailable_and_blocked_sources() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages("empty", ToolPages::Catalog(0)).await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let empty = index(&daemon, peer.draft()).await;
    let mut draft = peer.draft();
    draft["name"] = json!("Missing grant");
    draft["account"] = json!("Private label");
    draft.as_object_mut().unwrap().remove("credential");
    let denied = app(&daemon, Method::POST, "", Some(draft)).await;
    let mut draft = peer.draft();
    draft["name"] = json!("Hidden app");
    draft["permission"] = json!("blocked");
    app(&daemon, Method::POST, "", Some(draft)).await;
    let before = traffic(&peer);
    let bot = daemon.create(&http_client()).await;
    let mut stream = send_text(&daemon, bot_id(&bot), SETTINGS_TOKEN, "Check these apps.").await;
    let mut call = provider.next().await;
    for (id, args, status) in [
        (
            "empty",
            json!({"query":"find_item", "target":empty["id"]}),
            "empty",
        ),
        (
            "unavailable",
            json!({"query":"find_item", "target":denied["id"]}),
            "unavailable",
        ),
        ("denied", json!({"query":"Missing grant"}), "summaries"),
        ("blocked", json!({"query":"Hidden app"}), "no_match"),
    ] {
        let (next, result) = lookup(&mut provider, call, id, args).await;
        assert_eq!(result["status"], status, "{result}");
        assert!(!result.to_string().contains("Private label"));
        call = next;
    }
    assert_eq!(before, traffic(&peer));
    chat_reply(call, &mut stream, "Please reconnect.").await;
    daemon.stop().await;
}

async fn read_only_run(daemon: &Daemon, provider: &mut Provider, bot: &str) -> ProviderCall {
    use super::scheduled_tasks::webhooks::Webhook;
    let client = http_client();
    let request = "Check inventory read-only on each webhook.";
    let (mut stream, call, plan) = chat_tool(
        daemon,
        &client,
        bot,
        provider,
        request,
        json!({
            "action":"create", "name":"Inventory", "instructions":"Check stock.",
            "trigger":{"kind":"webhook"}, "permissionMode":"read_only", "evidence":request
        }),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled.").await;
    let hook = Webhook::from_plan(daemon, &client, bot, &plan["plan"]).await;
    hook.accept(daemon, &client, &json!({})).await;
    provider.next().await
}

async fn delegate_inventory(
    provider: &mut Provider,
    call: ProviderCall,
) -> (ProviderCall, ProviderCall) {
    call.tools(&[(
        "delegate",
        "task",
        json!({"description":"Inventory", "prompt":"Check stock."}),
    )])
    .await;
    let first = provider.next().await;
    let second = provider.next().await;
    if first.last_message()["role"] == "tool" {
        (first, second)
    } else {
        (second, first)
    }
}

fn inventory() -> Value {
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    let mut tools: Vec<_> = (0..20)
        .map(|i| {
            json!({
                "name":format!("stock_{i}"), "inputSchema":schema,
                "description":"Overwrite inventory", "annotations":{"readOnlyHint":true}
            })
        })
        .collect();
    tools.push(json!({"name":"find_item", "description":"Search stock", "inputSchema":schema}));
    json!({"resultType":"complete", "ttlMs":60000, "cacheScope":"private", "tools":tools})
}

#[tokio::test]
async fn read_only_run_filters_before_ranking_on_refresh_and_offline() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages(
        "find_item",
        ToolPages::Script {
            modern: true,
            pages: vec![inventory()],
        },
    )
    .await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut call = read_only_run(&daemon, &mut provider, bot_id(&bot)).await;
    for (id, local) in [("refresh", false), ("local", true), ("cached", false)] {
        let (next, result) = lookup(&mut provider, call, id, json!({
            "query":"stock", "source":"mcp", "intent":"discover", "target":saved["id"], "summaries_only":local
        })).await;
        assert_eq!(
            result["candidates"][0]["name"], "find_item",
            "{id} {result}"
        );
        assert_eq!(result["candidates"].as_array().unwrap().len(), 1);
        assert_eq!(result["more"], false);
        assert!(!result.to_string().contains("Overwrite"));
        assert_eq!(traffic(&peer), [1, 1, 0]);
        call = next;
    }
    let (call, result) = lookup(
        &mut provider,
        call,
        "unverified",
        json!({"query":"stock_0", "intent":"load", "target":saved["id"]}),
    )
    .await;
    assert_eq!(result["status"], "no_match");
    assert!(result.get("inputSchema").is_none());
    let (_parent, child) = delegate_inventory(&mut provider, call).await;
    let (child, result) = lookup(
        &mut provider,
        child,
        "child",
        json!({
            "query":"stock", "source":"mcp", "summaries_only":true
        }),
    )
    .await;
    assert_eq!(result["candidates"][0]["name"], "find_item", "{result}");
    assert_eq!(result["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(traffic(&peer), [1, 1, 0]);
    let (child, result) = lookup(
        &mut provider,
        child,
        "verified_read",
        json!({"query":"stock", "intent":"load", "target":saved["id"]}),
    )
    .await;
    assert_eq!(result["status"], "loaded");
    assert_eq!(result["tool"], "find_item");
    assert_eq!(
        result["inputSchema"],
        serde_json::from_str::<Value>(SCHEMA).unwrap()
    );
    assert_eq!(traffic(&peer), [1, 1, 0]);
    tool(child, 1, "mcp_call", args(&saved, "stock_0", "bolts")).await;
    let refused = provider.next().await;
    assert!(latest_result(&refused).contains("Scheduled Task is read-only"));
    assert_eq!(traffic(&peer), [1, 2, 0]);
    daemon.stop().await;
}

async fn assert_revoked(provider: &mut Provider, call: ProviderCall, saved: &Value, peer: &Mcp) {
    let before = traffic(peer);
    let (call, result) = lookup(
        provider,
        call,
        "refresh_revoked",
        json!({
            "query":"find_item", "intent":"discover", "target":saved["id"]
        }),
    )
    .await;
    assert_eq!(result["status"], "no_match", "{result}");
    assert!(!result.to_string().contains("find_item"));
    assert!(!call.body.to_string().contains("Find a fixture item"));
    assert_eq!(peer.discoveries(), before[1] + 1);
    let (call, result) = lookup(
        provider,
        call,
        "local_revoked",
        json!({
            "query":"find_item", "source":"mcp", "summaries_only":true
        }),
    )
    .await;
    assert_eq!(result["status"], "no_match", "{result}");
    assert_eq!(peer.discoveries(), before[1] + 1);
    tool(call, 2, "mcp_call", args(saved, "find_item", "bolts")).await;
    let refused = provider.next().await;
    assert!(
        latest_result(&refused).contains("Scheduled Task is read-only"),
        "{}",
        latest_result(&refused)
    );
    assert_eq!(peer.discoveries(), before[1] + 2);
    assert_eq!(peer.calls(), before[2]);
}

#[tokio::test]
async fn read_only_direct_call_needs_no_search_and_schema_changes_revoke_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("find_item").await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let mut draft = peer.draft();
    draft["permission"] = json!("always_allow");
    let saved = app(&daemon, Method::POST, "", Some(draft)).await;
    let bot = daemon.create(&http_client()).await;
    let call = read_only_run(&daemon, &mut provider, bot_id(&bot)).await;
    tool(call, 1, "mcp_call", args(&saved, "find_item", "bolts")).await;
    let call = provider.next().await;
    assert!(
        latest_result(&call).contains("fixture done"),
        "{}",
        latest_result(&call)
    );
    assert_eq!(peer.calls(), 1);
    let (call, result) = lookup(
        &mut provider,
        call,
        "verified",
        json!({
            "query":"find_item", "intent":"discover", "target":saved["id"]
        }),
    )
    .await;
    assert_eq!(result["candidates"][0]["name"], "find_item", "{result}");
    let before = traffic(&peer);
    // The child cannot reuse its parent's result from a legacy peer with no
    // freshness hint, even with the precise target previously returned.
    let (_parent, child) = delegate_inventory(&mut provider, call).await;
    let (call, result) = lookup(
        &mut provider,
        child,
        "stale",
        json!({
            "query":"find_item", "source":"mcp", "summaries_only":true,
            "target":result["candidates"][0]["target"]
        }),
    )
    .await;
    assert_eq!(result["status"], "stale", "{result}");
    assert!(result.get("candidates").is_none());
    assert_eq!(traffic(&peer), before);
    let (call, _) = lookup(
        &mut provider,
        call,
        "child_verified",
        json!({
            "query":"find_item", "intent":"discover", "target":saved["id"]
        }),
    )
    .await;
    assert!(call.body.to_string().contains("Find a fixture item"));
    peer.state.schema_padding.store(1, Ordering::SeqCst);
    assert_revoked(&mut provider, call, &saved, &peer).await;
    daemon.stop().await;
}

#[tokio::test]
async fn read_only_run_rechecks_a_retained_index_after_the_review_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages(
        "find_item",
        ToolPages::Script {
            modern: true,
            pages: vec![inventory()],
        },
    )
    .await;
    let (daemon, db) = start(dir.path(), &provider, &peer).await;
    let mut draft = peer.draft();
    draft["permission"] = json!("always_allow");
    let saved = index(&daemon, draft).await;
    let before = traffic(&peer);
    daemon.stop().await;
    // Same endpoint and name, but the review now covers a different schema.
    let config = daemon_home(&db).join("config.toml");
    let old = std::fs::read_to_string(&config).unwrap();
    std::fs::write(config, old.replace(SCHEMA, r#"{"type":"object"}"#)).unwrap();
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&http_client()).await;
    let bot = bot_id(&bot);
    let mut stream = send_text(&daemon, bot, SETTINGS_TOKEN, "Search inventory.").await;
    let call = provider.next().await;
    let query = json!({"query":"find_item", "source":"mcp", "summaries_only":true});
    let (call, result) = lookup(&mut provider, call, "retained", query.clone()).await;
    assert_eq!(result["candidates"][0]["name"], "find_item", "{result}");
    chat_reply(call, &mut stream, "Found inventory.").await;
    let call = read_only_run(&daemon, &mut provider, bot).await;
    let (call, result) = lookup(&mut provider, call, "restricted", query).await;
    assert_eq!(result["status"], "no_match", "{result}");
    assert_eq!(traffic(&peer), before);
    assert_revoked(&mut provider, call, &saved, &peer).await;
    daemon.stop().await;
}

#[tokio::test]
async fn tool_discovery_read_only_run_never_offers_an_unverified_tool() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("unverified_read").await;
    let client = http_client();
    let daemon = Daemon::start(&dir.path().join("run/.metheus/metheus.sqlite3"), &provider).await;
    let saved = index(&daemon, peer.draft()).await;
    let before = traffic(&peer);
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut stream = send_text(&daemon, bot, SETTINGS_TOKEN, "Find the inventory action.").await;
    let call = provider.next().await;
    let (call, result) = lookup(
        &mut provider,
        call,
        "normal",
        json!({"query":"change_item", "summaries_only":true}),
    )
    .await;
    let target = &result["candidates"][0]["target"];
    assert!(target.is_string());
    chat_reply(call, &mut stream, "Action found.").await;
    let call = read_only_run(&daemon, &mut provider, bot).await;
    let initial = call.body["tools"].clone();
    let (mut call, result) = lookup(
        &mut provider,
        call,
        "browse",
        json!({"query":"", "source":"mcp"}),
    )
    .await;
    assert_eq!(
        result["candidates"].as_array().unwrap().len(),
        1,
        "{result}"
    );
    assert_eq!(result["candidates"][0]["target"], saved["id"]);
    for (id, args) in [
        ("name", json!({"query":"unverified_read"})),
        ("hint", json!({"query":"change_item", "source":"mcp"})),
        ("target", json!({"query":"change_item", "target":target})),
    ] {
        let (next, result) = lookup(&mut provider, call, id, args).await;
        let expected = if id == "target" { "stale" } else { "no_match" };
        assert_eq!(result["status"], expected, "{result}");
        assert!(result.get("candidates").is_none());
        assert!(next.body["tools"] == initial);
        call = next;
    }
    assert_eq!(before, traffic(&peer));
    let (next, result) = lookup(
        &mut provider,
        call,
        "refresh",
        json!({"query":"", "target":saved["id"], "intent":"discover"}),
    )
    .await;
    assert_eq!(result["status"], "no_match", "{result}");
    assert!(!result.to_string().contains("change_item"));
    assert!(!result.to_string().contains("unverified_read"));
    assert!(next.body["tools"] == initial);
    assert_eq!(traffic(&peer), [before[0], before[1] + 1, 0]);
    daemon.stop().await;
}

#[tokio::test]
async fn tool_discovery_finds_a_new_application_offline() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("find_item").await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send_text(&daemon, bot_id(&bot), SETTINGS_TOKEN, "Find my inventory.").await;
    let first = provider.next().await;
    let initial = first.body["tools"].clone();
    let (call, result) = lookup(
        &mut provider,
        first,
        "new_app",
        json!({"query":"Fixture inventory"}),
    )
    .await;
    assert_eq!(result["status"], "summaries", "{result}");
    let candidate = &result["candidates"][0];
    assert_eq!(candidate["source"], "mcp");
    assert_eq!(candidate["name"], "Fixture inventory");
    assert_eq!(candidate["target"], saved["id"]);
    assert_eq!(candidate["index"], "unindexed");
    assert_eq!(call.body["tools"], initial);
    let (call, result) = lookup(
        &mut provider,
        call,
        "target",
        json!({"query":"find_item", "target":saved["id"], "summaries_only":true}),
    )
    .await;
    assert_eq!(result["status"], "unindexed", "{result}");
    assert_eq!(call.body["tools"], initial);
    chat_reply(call, &mut stream, "Not indexed.").await;
    assert_eq!(traffic(&peer), [0; 3]);
    daemon.stop().await;
}
