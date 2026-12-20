//! Explicit discovery against one selected MCP connection through the Conversation.

#[path = "mcp_discovery_context.rs"]
mod context;
#[path = "mcp_discovery_lifetime.rs"]
mod lifetime;

use super::tool_discovery::traffic;
use super::*;
use crate::scheduled_tasks::discovery::search;

#[tokio::test]
async fn a_list_change_during_discovery_rejects_the_response_and_clears_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages("obsolete_name", ToolPages::Changing).await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let mut call = provider.next().await;
    for (id, local, status, count) in [
        ("raced", false, "changed", 1),
        ("local", true, "unindexed", 1),
        ("retry", false, "summaries", 2),
    ] {
        let (next, result) = search(&mut provider, call, id, json!({"query":"item", "intent":"discover", "target":saved["id"], "summaries_only":local})).await;
        assert_eq!(result["status"], status, "{id} {result}");
        assert!(!next.body.to_string().contains("obsolete_name"));
        assert_eq!(traffic(&peer), [1, count, 0]);
        call = next;
    }
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn loads_only_one_of_fifty_schemas_then_calls_with_live_checks() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages("inventory_27", ToolPages::Catalog(50)).await;
    let unrelated = Mcp::start("unrelated").await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let mut draft = peer.draft();
    draft["permission"] = json!("always_allow");
    let saved = app(&daemon, Method::POST, "", Some(draft)).await;
    let mut other = unrelated.draft();
    other["name"] = json!("Unrelated");
    app(&daemon, Method::POST, "", Some(other)).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send_text(
        &daemon,
        bot_id(&bot),
        SETTINGS_TOKEN,
        "Find bolts in Warehouse A.",
    )
    .await;
    let first = provider.next().await;
    let initial = first.body["tools"].clone();
    let check = |call: &ProviderCall, schemas| {
        let body = call.body.to_string();
        assert!(!body.contains(CREDENTIAL));
        assert!(!body.contains(SESSION_PREFIX));
        assert_eq!(body.matches("private-schema-").count(), schemas);
        assert_eq!(body.matches("private-schema-27").count(), schemas);
        assert_eq!(call.body["tools"], initial);
        assert!(!initial.to_string().contains("inventory_"));
        assert_eq!(unrelated.requests(), 0);
    };
    check(&first, 0);
    let (next, result) = search(
        &mut provider,
        first,
        "load",
        json!({"intent":"load", "target":saved["id"], "query":"inventory_27"}),
    )
    .await;
    assert_eq!(result["status"], "loaded", "{result}");
    assert_eq!(
        result["inputSchema"],
        json!({"type":"object", "description":"private-schema-27"})
    );
    assert_eq!(result["tool"], "inventory_27");
    assert_eq!(result["app"], saved["id"]);
    assert!(result["hint"].as_str().unwrap().contains("mcp_call"));
    assert_eq!(traffic(&peer), [1, 1, 0]);
    check(&next, 1);
    next.tools(&[(
        "invoke",
        "mcp_call",
        json!({"app":result["app"], "connection":result["connection"], "tool":result["tool"],
            "account":"Warehouse A", "arguments":{"item":"bolts"}}),
    )])
    .await;
    let done = provider.next().await;
    check(&done, 1);
    assert!(latest_result(&done).contains("fixture done"));
    assert_eq!(traffic(&peer), [1, 3, 1]);
    chat_reply(done, &mut stream, "Found bolts.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_loaded_action_cannot_use_approval_for_an_obsolete_definition() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("find_item").await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let mut draft = peer.draft();
    draft["permission"] = json!("requires_approval");
    let saved = app(&daemon, Method::POST, "", Some(draft)).await;
    let client = http_client();
    let responder = pair(&daemon, &client, "Approver").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = send(&daemon, id, SETTINGS_TOKEN).await;
    let first = provider.next().await;
    let (next, result) = search(
        &mut provider,
        first,
        "select",
        json!({"query":"change_item", "intent":"load", "target":saved["id"]}),
    )
    .await;
    assert_eq!(result["status"], "loaded");
    tool(next, 1, "mcp_call", args(&saved, "change_item", "bolts")).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(traffic(&peer), [1, 2, 0]);
    peer.state.schema_padding.store(100, Ordering::SeqCst);
    assert_eq!(
        answer(&daemon, id, &pending, &responder).await,
        StatusCode::ACCEPTED
    );
    let refused = provider.next().await;
    assert!(latest_result(&refused).contains("changed"));
    assert_eq!(traffic(&peer), [1, 3, 0]);
    chat_reply(refused, &mut stream, "Definition changed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn the_first_schema_survives_pressure_from_a_parallel_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("find_item").await;
    peer.state.schema_padding.store(2400, Ordering::SeqCst);
    let (daemon, workspace) = host_tools::start_for_model(dir.path(), &provider, "gpt-4-32k").await;
    let dense = format!("{}\n", "🫠".repeat(500));
    std::fs::write(workspace.join("dense.txt"), dense.repeat(16)).unwrap();
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let load = json!({"query":"find_item", "intent":"load", "target":saved["id"]});
    provider
        .next()
        .await
        .tools(&[
            ("schema", "tool_search", load),
            (
                "dense",
                "read",
                json!({"target":"bot_computer", "path":"dense.txt"}),
            ),
        ])
        .await;
    let next = provider.next().await;
    let result = |id: &str| {
        next.chat_messages()
            .iter()
            .find(|m| m["tool_call_id"] == id)
            .unwrap()["content"]
            .as_str()
            .unwrap()
    };
    assert!(result("dense").contains("Tool result truncated"));
    let loaded: Value = serde_json::from_str(result("schema")).unwrap();
    assert_eq!(loaded["inputSchema"]["description"], "x".repeat(2400));
    chat_reply(next, &mut stream, "Done.").await;
    daemon.stop().await;
}

fn page(name: &str) -> Value {
    json!({"resultType":"complete", "ttlMs":60000, "cacheScope":"private",
        "tools":[{"name":name, "inputSchema":{"type":"object", "description":"schema-marker"}}]})
}

#[tokio::test]
async fn explicit_load_reuses_a_fresh_selection_and_charges_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let mut catalog = page("find_item");
    let mut other = page("change_item")["tools"][0].take();
    other["inputSchema"]["description"] = json!("z".repeat(8000));
    catalog["tools"].as_array_mut().unwrap().push(other);
    let peer = Mcp::with_pages(
        "find_item",
        ToolPages::Script {
            modern: true,
            pages: vec![catalog],
        },
    )
    .await;
    let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, "gpt-4-32k").await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let mut call = provider.next().await;
    let target = &saved["id"];
    let mut selected = Value::Null;
    for (id, query, status, schema_count) in [
        ("browse", "find_item", "summaries", 0),
        ("oversized", "change_item", "budget_exhausted", 0),
        ("load", "", "loaded", 1),
        ("again", "find_item", "already_loaded", 1),
    ] {
        let intent = if id == "browse" { "discover" } else { "load" };
        let target = if id == "load" { &selected } else { target };
        let (next, result) = search(
            &mut provider,
            call,
            id,
            json!({"query":query,"intent":intent,"target":target}),
        )
        .await;
        assert_eq!(result["status"], status, "{id} {result}");
        if id == "browse" {
            selected = result["candidates"][0]["target"].clone();
            peer.state.unavailable.store(true, Ordering::SeqCst);
        }
        let body = next.body.to_string();
        assert_eq!(body.matches("schema-marker").count(), schema_count);
        assert!(!body.contains("zzzzzzzz"));
        assert_eq!(traffic(&peer), [1, 1, 0]);
        call = next;
    }
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn load_rechecks_ambiguity_and_refuses_failed_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let mut stale = page("old_stock");
    stale["ttlMs"] = json!(0);
    let mut ambiguous = stale.clone();
    ambiguous["tools"]
        .as_array_mut()
        .unwrap()
        .push(page("new_stock")["tools"][0].take());
    let mut partial = stale.clone();
    partial["nextCursor"] = json!("more");
    let peer = Mcp::with_pages(
        "old_stock",
        ToolPages::Script {
            modern: true,
            pages: vec![stale, ambiguous, partial, Value::Null],
        },
    )
    .await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let mut call = provider.next().await;
    for (id, intent, query, status, pages) in [
        ("index", "discover", "stock", "summaries", 1),
        ("collision", "load", "stock", "ambiguous", 2),
        ("failed", "load", "old_stock", "unavailable", 4),
    ] {
        let (next, result) = search(
            &mut provider,
            call,
            id,
            json!({"query":query, "target":saved["id"], "intent":intent}),
        )
        .await;
        assert_eq!(result["status"], status, "{id} {result}");
        assert!(!next.body.to_string().contains("schema-marker"));
        assert_eq!(traffic(&peer), [1, pages, 0]);
        call = next;
    }
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn only_complete_modern_pages_with_valid_hints_are_reused() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let baseline = Mcp::start("unused").await;
    let (daemon, _) = start(dir.path(), &provider, &baseline).await;
    let bot = daemon.create(&http_client()).await;
    for (case, modern, ttl, scope, pages) in [
        ("fresh", true, json!(60000), json!("public"), 2),
        ("legacy", false, json!(60000), json!("public"), 4),
        ("expired", true, json!(0), json!("private"), 4),
        ("missing", true, Value::Null, json!("private"), 4),
        ("scope", true, json!(60000), Value::Null, 4),
    ] {
        let mut first = page("stock");
        first["nextCursor"] = json!("next");
        first["ttlMs"] = ttl;
        let mut last = page("late");
        last["cacheScope"] = scope;
        let peer = Mcp::with_pages(
            "stock",
            ToolPages::Script {
                modern,
                pages: vec![first, last],
            },
        )
        .await;
        let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
        let mut stream = send_text(&daemon, bot_id(&bot), SETTINGS_TOKEN, case).await;
        let mut call = provider.next().await;
        for (id, count) in [("cold", 2), ("offline", 2), ("warm", pages)] {
            let (next, result) = search(
                &mut provider,
                call,
                id,
                json!({"query":"late", "intent":"discover", "target":saved["id"], "summaries_only":id == "offline"}),
            )
            .await;
            assert_eq!(result["candidates"][0]["name"], "late", "{case} {result}");
            let index = if id == "offline" && case != "fresh" {
                "stale"
            } else {
                "current"
            };
            assert_eq!(result["candidates"][0]["index"], index, "{case} {id}");
            assert_eq!(traffic(&peer), [1, count, 0], "{case}");
            assert!(!next.body.to_string().contains("schema-marker"));
            call = next;
        }
        chat_reply(call, &mut stream, "Done.").await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn targeted_choices_are_bounded_and_follow_live_definition_changes_and_failures() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let mut catalog = page("inventory");
    catalog["tools"] = Value::Array(
        (0..50)
            .map(|i| page(&format!("inventory_{i}"))["tools"][0].take())
            .collect(),
    );
    let peer = Mcp::with_pages(
        "inventory",
        ToolPages::Script {
            modern: true,
            pages: vec![catalog, page("replacement"), Value::Null, page("recovered")],
        },
    )
    .await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let route = format!("/{}", saved["id"].as_str().unwrap());
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let call = provider.next().await;
    let args = json!({"query":"", "target":saved["id"], "intent":"discover"});
    let (call, result) = search(&mut provider, call, "bounded", args.clone()).await;
    assert_eq!(result["status"], "summaries");
    assert_eq!(result["candidates"].as_array().unwrap().len(), 5);
    assert_eq!(result["more"], true);
    assert!(!call.body.to_string().contains("schema-marker"));
    assert_eq!(traffic(&peer), [1, 1, 0]);
    // Explicit Settings detail is a live operation even during a fresh TTL.
    let detail = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(detail["tools"][0]["name"], "replacement");
    let (call, result) = search(&mut provider, call, "updated", args.clone()).await;
    assert_eq!(result["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(result["candidates"][0]["name"], "replacement");
    assert_eq!(traffic(&peer), [1, 2, 0]);
    let detail = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(detail["status"], "unavailable");
    assert_eq!(traffic(&peer), [1, 3, 0]);
    let before = peer.requests();
    let mut call = call;
    for intent in ["discover", "load"] {
        let (next, result) = search(
            &mut provider,
            call,
            intent,
            json!({
                "query":"replacement", "target":saved["id"], "intent":intent
            }),
        )
        .await;
        assert_eq!(result["status"], "unavailable");
        assert!(result.get("candidates").is_none());
        assert_eq!(
            peer.requests(),
            before,
            "{intent} contacted an unavailable peer"
        );
        call = next;
    }
    let detail = app(&daemon, Method::GET, &route, None).await;
    assert_eq!(detail["tools"][0]["name"], "recovered");
    assert_eq!(traffic(&peer), [1, 4, 0]);
    chat_reply(call, &mut stream, "Unavailable.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn invalid_pages_never_publish_partial_tools_and_empty_is_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let baseline = Mcp::start("unused").await;
    let (daemon, _) = start(dir.path(), &provider, &baseline).await;
    let bot = daemon.create(&http_client()).await;
    let mut first = page("partial_stock");
    first["nextCursor"] = json!("next");
    let mut repeated = page("other");
    repeated["nextCursor"] = json!("next");
    let mut blank = first.clone();
    blank["nextCursor"] = json!(" ");
    let mut invalid = first.clone();
    invalid["nextCursor"] = json!(42);
    for (case, pages) in [
        ("duplicate", vec![first.clone(), page("partial_stock")]),
        ("repeat", vec![first.clone(), repeated]),
        ("later_failure", vec![first, Value::Null]),
        ("invalid", vec![invalid]),
        ("blank", vec![blank]),
        ("empty", vec![json!({"tools":[]})]),
    ] {
        let expected = pages.len();
        let peer = Mcp::with_pages(
            "stock",
            ToolPages::Script {
                modern: true,
                pages,
            },
        )
        .await;
        let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
        let mut stream = send_text(&daemon, bot_id(&bot), SETTINGS_TOKEN, case).await;
        let mut call = provider.next().await;
        for (id, local) in [("remote", false), ("local", true)] {
            let (next, result) = search(&mut provider, call, id, json!({"query":"partial_stock", "intent":"discover", "target":saved["id"], "summaries_only":local})).await;
            let status = if case == "empty" {
                "empty"
            } else {
                "unavailable"
            };
            assert_eq!(result["status"], status, "{case} {result}");
            assert!(result.get("candidates").is_none());
            assert_eq!(traffic(&peer), [1, expected, 0], "{case}");
            call = next;
        }
        chat_reply(call, &mut stream, "Done.").await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn discovers_only_the_selected_connection_and_reuses_its_legacy_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages("find_item", ToolPages::Split).await;
    let unrelated = Mcp::start("unrelated").await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let mut other = unrelated.draft();
    other["name"] = json!("Unrelated");
    app(&daemon, Method::POST, "", Some(other)).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send_text(
        &daemon,
        bot_id(&bot),
        SETTINGS_TOKEN,
        "Inspect Warehouse A.",
    )
    .await;
    let mut call = provider.next().await;
    let initial = call.body["tools"].clone();
    for (id, args, status, pages) in [
        (
            "ordinary",
            json!({"query":"find_item", "target":saved["id"]}),
            "unindexed",
            0,
        ),
        (
            "local",
            json!({"query":"find_item", "target":saved["id"], "intent":"discover", "summaries_only":true}),
            "unindexed",
            0,
        ),
        (
            "missing",
            json!({"query":"", "target":saved["id"], "intent":"discover", "account":"Warehouse B"}),
            "unavailable",
            0,
        ),
        (
            "local_load",
            json!({"query":"find_item", "target":saved["id"], "intent":"load", "summaries_only":true}),
            "unindexed",
            0,
        ),
        (
            "unavailable_load",
            json!({"query":"find_item", "target":saved["id"], "intent":"load", "account":"Warehouse B"}),
            "unavailable",
            0,
        ),
        (
            "discover",
            json!({"query":"", "target":saved["id"], "intent":"discover"}),
            "summaries",
            2,
        ),
        (
            "untargeted_load",
            json!({"query":"find_item", "intent":"load"}),
            "summaries",
            2,
        ),
        (
            "again",
            json!({"query":"change_item", "target":saved["id"], "intent":"discover"}),
            "summaries",
            4,
        ),
    ] {
        let (next, result) = search(&mut provider, call, id, args).await;
        assert_eq!(result["status"], status, "{id} {result}");
        assert_eq!(traffic(&peer), [usize::from(pages > 0), pages, 0]);
        if pages == 0 {
            assert_eq!(peer.requests(), 0, "{id} contacted the selected peer");
        }
        assert_eq!(unrelated.requests(), 0, "{id} contacted an unrelated peer");
        assert!(next.body["tools"] == initial);
        assert!(!next.body.to_string().contains(CREDENTIAL));
        assert!(!result.to_string().contains("inputSchema"));
        if id == "discover" {
            assert_eq!(result["candidates"].as_array().unwrap().len(), 2);
            assert!(result.to_string().contains("find_item"));
        } else if id == "again" {
            assert_eq!(result["candidates"][0]["name"], "change_item");
        }
        call = next;
    }
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}
