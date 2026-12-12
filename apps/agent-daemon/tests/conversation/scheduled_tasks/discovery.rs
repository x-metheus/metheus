use super::*;

pub(super) async fn search(
    provider: &mut Provider,
    call: ProviderCall,
    id: &str,
    args: Value,
) -> (ProviderCall, Value) {
    assert!(tool_definition(&call, "tool_search").is_some());
    call.tools(&[(id, "tool_search", args)]).await;
    let next = provider.next().await;
    let result = tool_json(&next);
    (next, result)
}

#[tokio::test]
async fn tool_discovery_browses_eligible_summaries_then_loads_once() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = directory.path().join("search/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Can you set reminders?").await);
    let mut call = provider.next().await;
    let initial = call.body["tools"].clone();
    let mut broad = None;
    for (id, args, expected) in [
        (
            "browse",
            json!({"query":TOOL,"source":"builtin","target":TOOL,"summaries_only":true}),
            "summaries",
        ),
        (
            "wrongSource",
            json!({"query":TOOL,"source":"mcp"}),
            "no_match",
        ),
        (
            "wrongTarget",
            json!({"query":TOOL,"target":"web_fetch"}),
            "no_match",
        ),
        ("device", json!({"query":"desktop_read"}), "no_match"),
        ("unconfigured", json!({"query":"mcp_list"}), "no_match"),
        (
            "unknown",
            json!({"query":"private-search-marker"}),
            "no_match",
        ),
        ("broad", json!({"query":"a"}), "ambiguous"),
        ("again", json!({"query":"a"}), "ambiguous"),
    ] {
        let (next, result) = search(&mut provider, call, id, args).await;
        assert_eq!(result["status"], expected, "{id}: {result}");
        assert_eq!(next.body["tools"], initial);
        assert!(!result.to_string().contains("list_mcp_resources"));
        match id {
            "browse" => {
                assert_eq!(result["candidates"][0]["target"], TOOL);
                assert_eq!(result["candidates"][0]["source"], "builtin");
            }
            "broad" => {
                assert_eq!(result["candidates"].as_array().unwrap().len(), 5);
                assert_eq!(result["more"], true);
                broad = Some(result);
            }
            "again" => assert_eq!(Some(result), broad),
            _ => {}
        }
        call = next;
    }
    let (call, result) = search(
        &mut provider,
        call,
        "capability",
        json!({"query":"reminders"}),
    )
    .await;
    assert_eq!(result["status"], "loaded");
    assert_eq!(result["target"], TOOL);
    assert!(tool_definition(&call, TOOL).is_some());
    let loaded = call.body["tools"].clone();
    let (call, result) = search(&mut provider, call, "repeat", json!({"query":TOOL})).await;
    assert_eq!(result["status"], "already_loaded");
    assert_eq!(call.body["tools"], loaded);
    assert!(plans(&daemon, &client, id).await.is_empty());
    chat_reply(call, &mut stream, "Yes.").await;
    let timeline = daemon.snapshot(&client, id).await;
    assert!(!timeline.to_string().contains("private-search-marker"));
    assert_eq!(
        transcript(&daemon.read(&client, id).await),
        [("user", "Can you set reminders?"), ("assistant", "Yes.")]
    );
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Hello.").await);
    let call = provider.next().await;
    assert_eq!(call.body["tools"], initial);
    call.tools(&[("memory", "inspect_user_memory", json!({}))])
        .await;
    let call = provider.next().await;
    assert!(
        !call
            .last_message()
            .to_string()
            .contains("private-search-marker")
    );
    chat_reply(call, &mut stream, "Hello.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn tool_discovery_keeps_direct_dispatch_and_discards_an_interrupted_lookup() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = directory.path().join("restart/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let _stream = ReplyStream::new(daemon.send(&client, id, "Check plans.").await);
    let first = provider.next().await;
    assert_discovery_offer(&first);
    first
        .tools(&[(
            "direct",
            TOOL,
            json!({"action":"list","timeZone":"Europe/Paris"}),
        )])
        .await;
    let direct = provider.next().await;
    assert_eq!(tool_json(&direct)["plans"], json!([]));
    let loaded = discover_in_chat(&mut provider, direct).await;
    assert_eq!(
        loaded.last_message()["content"],
        "scheduled_tasks is available for this Turn."
    );
    let (pending, result) = search(&mut provider, loaded, "repeat", json!({"query":TOOL})).await;
    assert_eq!(result["status"], "already_loaded");
    pending
        .chunk(
            json!({"role":"assistant","tool_calls":[{"index":0,"id":"late","type":"function",
        "function":{"name":"tool_search","arguments":"{\"query\":\"scheduled_tasks\"}"}}]}),
            None,
        )
        .await;
    daemon.stop().await;
    let daemon = Daemon::start(&db, &provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Hello again.").await);
    let next = provider.next().await;
    timeout(DEADLINE, pending.frames.closed())
        .await
        .expect("old model stream closed");
    assert_discovery_offer(&next);
    let (next, result) = search(&mut provider, next, "fresh", json!({"query":TOOL})).await;
    assert_eq!(result["status"], "loaded");
    chat_reply(next, &mut stream, "Hello.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn tool_discovery_subagent_cannot_inherit_or_search_for_root_reply_tools() {
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = directory.path().join("child/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Delegate research.")
            .await,
    );
    let first = provider.next().await;
    let root = discover_in_chat(&mut provider, first).await;
    let prompt = "Check service availability";
    root.tools(&[(
        "delegate",
        "task",
        json!({"description":"Research", "prompt":prompt}),
    )])
    .await;
    let (root, mut child) = provider.delegated_calls(prompt).await;
    assert!(tool_definition(&root, TOOL).is_some());
    assert!(tool_definition(&child, TOOL).is_none());
    for name in [
        TOOL,
        DISCOVER_TOOL,
        "ask_question",
        "show_card",
        "set_status",
        "web_fetch",
    ] {
        let (next, result) = search(&mut provider, child, name, json!({"query":name})).await;
        if name == "web_fetch" {
            assert_eq!(result["status"], "loaded");
        } else {
            assert_eq!(result["status"], "no_match", "{name}: {result}");
            assert!(tool_definition(&next, name).is_none());
        }
        child = next;
    }
    chat_reply(root, &mut stream, "Research started.").await;
    let mut events = daemon
        .events(&client, bot_id(&bot), stream.cursor.unwrap())
        .await;
    reply(child, "Service is available.").await;
    // The report starts another root turn without an incoming Bot message.
    let report = provider.next().await;
    assert_discovery_offer(&report);
    let (report, result) = search(
        &mut provider,
        report,
        "find",
        json!({"query":"scheduled tasks"}),
    )
    .await;
    assert_eq!(result["status"], "loaded", "{result}");
    assert!(tool_definition(&report, TOOL).is_some());
    reply(report, "Available.").await;
    assert_eq!(events.until("committed").await["text"], "Available.");
    daemon.stop().await;
}
