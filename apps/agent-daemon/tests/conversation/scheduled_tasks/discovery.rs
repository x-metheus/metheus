use super::*;

pub(crate) async fn search(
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

pub(crate) async fn web_choices(
    provider: &mut Provider,
    call: ProviderCall,
    id: &str,
    first: &str,
) -> ProviderCall {
    let (next, result) = search(
        provider,
        call,
        id,
        json!({"query":"web","source":"builtin"}),
    )
    .await;
    assert_eq!(result["status"], "ambiguous");
    assert_eq!(result["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(result["candidates"][0]["target"], first, "{id}");
    next
}

#[tokio::test]
async fn tool_discovery_history_is_local_to_each_scheduled_run() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("runs/.metheus/metheus.sqlite3");
    let daemon = crate::web_search::configured(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = webhooks::Webhook::create(&daemon, &client, id, &mut provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Find web search.").await);
    let call = provider.next().await;
    let (call, _) = search(&mut provider, call, "root", json!({"query":"web_search"})).await;
    let call = web_choices(&mut provider, call, "root_rank", "web_search").await;
    chat_reply(call, &mut stream, "Found it.").await;
    let mut events = daemon.events(&client, id, stream.cursor.unwrap()).await;
    for build in [1, 2] {
        webhook
            .accept(&daemon, &client, &json!({"build":build}))
            .await;
        let run = provider.next().await;
        let run = web_choices(&mut provider, run, "new_run", "web_fetch").await;
        let (run, _) = search(&mut provider, run, "load", json!({"query":"web_search"})).await;
        let run = web_choices(&mut provider, run, "run_rank", "web_search").await;
        reply(run, "Build checked.").await;
        assert_eq!(
            scheduled_result(&mut events).await["text"],
            "Build checked."
        );
    }
    daemon.stop().await;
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
    assert!(tool_definition(&call, DISCOVER_TOOL).is_none());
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
    let (call, result) = search(
        &mut provider,
        call,
        "legacy",
        json!({"query":DISCOVER_TOOL}),
    )
    .await;
    assert_eq!(result["status"], "loaded");
    assert!(tool_definition(&call, DISCOVER_TOOL).is_some());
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
    let daemon = crate::web_search::configured(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Delegate research.")
            .await,
    );
    let first = provider.next().await;
    let root = discover_in_chat(&mut provider, first).await;
    let (root, _) = search(
        &mut provider,
        root,
        "root_web",
        json!({"query":"web_search"}),
    )
    .await;
    let prompt = "Check service availability";
    root.tools(&[(
        "delegate",
        "task",
        json!({"description":"Research", "prompt":prompt}),
    )])
    .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    let mut child = web_choices(&mut provider, child, "child_rank", "web_fetch").await;
    assert!(tool_definition(&root, TOOL).is_some());
    assert!(tool_definition(&child, TOOL).is_none());
    for name in ["task", "message", "wait", "tool_search"] {
        assert!(tool_definition(&child, name).is_some(), "{name}");
    }
    for name in [
        TOOL,
        DISCOVER_TOOL,
        "ask_question",
        "show_card",
        "card_components",
        "attach_images",
        "set_status",
        "set_bot_duties",
        "recall",
        "inspect_user_memory",
        "remember_user_memory",
        "forget_user_memory",
        "stop_work",
        "work_status",
        "redirect_work",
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
    let root = web_choices(&mut provider, root, "root_rank", "web_search").await;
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
