//! Hold a real peer response until after a scope or authorization transition.

use super::*;

async fn hold(call: ProviderCall, peer: &Mcp, saved: &Value) {
    call.tools(&[(
        "discover",
        "tool_search",
        json!({"query":"", "target":saved["id"], "intent":"discover"}),
    )])
    .await;
    timeout(DEADLINE, peer.state.listed.notified())
        .await
        .expect("selected tools/list started");
}

#[tokio::test]
async fn notifications_invalidate_fresh_pages_without_reopening_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages("old_tool", ToolPages::Listening).await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let call = provider.next().await;
    let args = json!({"query":"", "target":saved["id"], "intent":"discover"});
    let (mut call, result) = search(&mut provider, call, "discover", args.clone()).await;
    assert_eq!(result["candidates"][0]["name"], "old_tool", "{result}");
    let target = &result["candidates"][0]["target"];
    peer.state.release.notify_one();
    timeout(DEADLINE, peer.state.listed.notified())
        .await
        .expect("subscription received");
    // The server can observe sending, not receipt. Wait for receipt by
    // querying the offline index, which must not initiate a refresh.
    for i in 0..8 {
        let (next, local) = search(
            &mut provider,
            call,
            &format!("local_{i}"),
            json!({"query":"old_tool", "target":saved["id"], "summaries_only":true}),
        )
        .await;
        call = next;
        if local["status"] == "unindexed" {
            break;
        }
        assert!(i < 7, "{local}");
    }
    for (id, selector, status) in [
        ("previous", target.clone(), "unindexed"),
        (
            "invalid",
            json!(format!("{}:bad", saved["id"].as_str().unwrap())),
            "no_match",
        ),
    ] {
        let (next, local) = search(
            &mut provider,
            call,
            id,
            json!({"query":"", "target":selector, "summaries_only":true}),
        )
        .await;
        assert_eq!(local["status"], status, "{local}");
        call = next;
    }
    assert_eq!(traffic(&peer), [1, 1, 0]);
    let (call, result) = search(&mut provider, call, "refresh", args).await;
    assert_eq!(result["candidates"][0]["name"], "change_item", "{result}");
    let (call, local) = search(
        &mut provider,
        call,
        "missing",
        json!({"query":"", "target":target, "summaries_only":true}),
    )
    .await;
    assert_eq!(local["status"], "no_match", "{local}");
    assert_eq!(traffic(&peer), [1, 2, 0]);
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn late_listings_cannot_follow_revocation_rotation_removal_or_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let unrelated = Mcp::start("another_tool").await;
    let (daemon, _) = start(dir.path(), &provider, &unrelated).await;
    let bot = daemon.create(&http_client()).await;
    for change in ["revoke", "rotate", "remove", "replace"] {
        let peer = Mcp::with_pages("old_private_tool", ToolPages::Slow).await;
        let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
        let route = format!("/{}", saved["id"].as_str().unwrap());
        let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
        hold(provider.next().await, &peer, &saved).await;
        if change == "remove" {
            settings(&daemon, Method::DELETE, &route, None)
                .await
                .error_for_status()
                .unwrap();
        } else {
            let mut draft = peer.draft();
            draft.as_object_mut().unwrap().remove("credential");
            match change {
                "revoke" => draft["permission"] = json!("blocked"),
                "rotate" => draft["credential"] = json!(REFRESHED),
                "replace" => draft = unrelated.draft(),
                _ => unreachable!(),
            }
            app(&daemon, Method::PUT, &route, Some(draft)).await;
        }
        peer.state.release.notify_one();
        let call = provider.next().await;
        assert!(!call.body.to_string().contains("old_private_tool"));
        assert!(!call.body.to_string().contains(REFRESHED));
        let result: Value =
            serde_json::from_str(call.last_message()["content"].as_str().unwrap()).unwrap();
        assert_eq!(result["status"], "changed", "{change} {result}");
        let (call, result) = search(
            &mut provider,
            call,
            "offline",
            json!({"query":"old_private_tool", "target":saved["id"], "summaries_only":true}),
        )
        .await;
        assert!(result.get("candidates").is_none());
        assert_eq!(traffic(&peer), [1, 1, 0]);
        assert_eq!(traffic(&unrelated), [0; 3]);
        chat_reply(call, &mut stream, "Changed.").await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn cancelling_a_delegated_discovery_cannot_publish_into_a_later_turn() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages("cancelled_private_tool", ToolPages::Slow).await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut stream = send_text(
        &daemon,
        bot,
        SETTINGS_TOKEN,
        "Delegate the inventory lookup.",
    )
    .await;
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description":"Inventory lookup", "prompt":"Find inventory tools."}),
        )])
        .await;
    let (one, two) = (provider.next().await, provider.next().await);
    let (root, child) = if one.last_message()["role"] == "tool" {
        (one, two)
    } else {
        (two, one)
    };
    let child_id = root.started_agent().to_owned();
    hold(child, &peer, &saved).await;
    chat_reply(root, &mut stream, "Looking up inventory.").await;
    let stop = "Stop the inventory lookup.";
    let mut stream = send_text(&daemon, bot, SETTINGS_TOKEN, stop).await;
    provider
        .next()
        .await
        .tools(&[(
            "stop",
            "stop_work",
            json!({"agent":child_id,"evidence":stop}),
        )])
        .await;
    let root = provider.next().await;
    assert!(
        root.body["messages"].to_string().contains("Stop requested"),
        "{}",
        root.last_message()
    );
    chat_reply(root, &mut stream, "Stopped.").await;
    let mut stream = send_text(&daemon, bot, SETTINGS_TOKEN, "Check inventory again.").await;
    let call = provider.next().await;
    peer.state.release.notify_one();
    let (call, result) = search(
        &mut provider,
        call,
        "later",
        json!({"query":"", "target":saved["id"], "intent":"discover"}),
    )
    .await;
    assert_eq!(result["candidates"][0]["name"], "change_item", "{result}");
    assert!(!call.body.to_string().contains("cancelled_private_tool"));
    assert_eq!(peer.discoveries(), 2);
    chat_reply(call, &mut stream, "Checked.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn disposing_an_agent_and_restarting_cannot_adopt_a_late_listing() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages("disposed_private_tool", ToolPages::Slow).await;
    let (daemon, db) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    hold(provider.next().await, &peer, &saved).await;
    client
        .delete(format!("{}/bots/{}", daemon.url, bot_id(&bot)))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(stream.next().await.is_none());
    peer.state.release.notify_one();
    let other = daemon.create(&client).await;
    let mut stream = send(&daemon, bot_id(&other), SETTINGS_TOKEN).await;
    let call = provider.next().await;
    let args = json!({"query":"", "target":saved["id"], "intent":"discover"});
    let (call, result) = search(&mut provider, call, "other", args.clone()).await;
    assert_eq!(result["candidates"][0]["name"], "change_item", "{result}");
    assert!(!call.body.to_string().contains("disposed_private_tool"));
    chat_reply(call, &mut stream, "Checked.").await;
    daemon.stop().await;
    let daemon = Daemon::start_with_model(&db, &provider, crate::FULL_CONTEXT_MODEL).await;
    let mut stream = send(&daemon, bot_id(&other), SETTINGS_TOKEN).await;
    let call = provider.next().await;
    let (call, result) = search(&mut provider, call, "restart", args).await;
    assert_eq!(result["candidates"][0]["name"], "change_item");
    assert_eq!(peer.discoveries(), 3);
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}
