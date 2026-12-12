//! Explicit discovery against one selected MCP connection through the Conversation.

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

fn page(name: &str) -> Value {
    json!({"resultType":"complete", "ttlMs":60000, "cacheScope":"private",
        "tools":[{"name":name, "inputSchema":{"type":"object", "description":"schema-marker"}}]})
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
            pages: vec![catalog, page("replacement"), Value::Null, Value::Null],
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
    let (call, result) = search(&mut provider, call, "failed", args).await;
    assert_eq!(result["status"], "unavailable");
    assert!(result.get("candidates").is_none());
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
            "discover",
            json!({"query":"", "target":saved["id"], "intent":"discover"}),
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
        assert_eq!(traffic(&unrelated), [0; 3]);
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
