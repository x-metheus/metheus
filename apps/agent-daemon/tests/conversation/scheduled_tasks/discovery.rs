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
async fn scheduled_device_files_use_the_saved_request_and_keep_transfer_consent() {
    use crate::{
        desktop_tools::pair,
        host_tools::{approval, latest_result, review, tool},
        tool_discovery_search::load_native,
    };
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = crate::host_tools::start_automatic(dir.path(), &provider, MODEL).await;
    let token = pair(&daemon, &client, "Laptop").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let mut desktop = ReplyStream::new(client.get(&url).bearer_auth(&token).send().await.unwrap());
    let session = desktop.expect("ready").await["session"]
        .as_str()
        .unwrap()
        .to_owned();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let text = "On each webhook, read Documents/build.txt on Laptop and update the report there.";
    for mode in ["read_only", "normal"] {
        let (mut stream, call, saved) = chat_tool(&daemon, &client, id, &mut provider, text,
            json!({"action":"create", "name":format!("Build {mode}"), "instructions":text, "evidence":text,
                "trigger":{"kind":"webhook"}, "permissionMode":mode})).await;
        chat_reply(call, &mut stream, "Build webhook saved.").await;
        let webhook = webhooks::Webhook::from_plan(&daemon, &client, id, &saved["plan"]).await;
        let mut events = daemon.events(&client, id, stream.cursor.unwrap()).await;
        webhook.accept(&daemon, &client, &json!({"build":1})).await;
        let first = provider.next().await;
        let mut run = load_native(&mut provider, first, "read").await;
        let directory = run.body["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(
            directory.contains(r#""name":"Laptop""#),
            mode == "normal",
            "{directory}"
        );
        if mode == "read_only" {
            tool(
                run,
                1,
                "read",
                json!({"target":"Laptop","path":"Documents/build.txt"}),
            )
            .await;
            run = provider.next().await;
            assert!(latest_result(&run).contains("read-only"));
        } else {
            assert!(directory.contains(r#""sending_device":false"#));
            for (index, (name, args)) in [
                ("read", json!({"target":"Laptop","path":"Documents/build.txt"})),
                ("edit", json!({"target":"Laptop","path":"Documents/build.txt","edits":[{"old_text":"old","new_text":"new"}]})),
                ("write", json!({"target":"Laptop","path":"Documents/report.txt","content":"new"})),
            ].into_iter().enumerate() {
                if name != "read" { run = load_native(&mut provider, run, name).await; }
                tool(run, index, name, args).await;
                let input = review(&mut provider, r#"{"always_ask":"no_match","allow_without_asking":"no_match","request_authorization":"authorized"}"#).await;
                assert_eq!(input["request"], text);
                let request = desktop.expect("request").await;
                assert_eq!(request["name"], name);
                let path = format!("{url}/{session}/{}", request["id"].as_str().unwrap());
                assert_eq!(client.post(format!("{path}/authorize")).bearer_auth(&token).send().await.unwrap().status(), StatusCode::NO_CONTENT);
                assert_eq!(client.post(path).bearer_auth(&token).json(&json!({"status":"completed","output":[{"type":"text","text":"old"}]})).send().await.unwrap().status(), StatusCode::NO_CONTENT);
                run = provider.next().await;
                assert!(latest_result(&run).contains("Executed on Laptop"));
            }
            tool(
                run,
                4,
                "write",
                json!({"target":"host","path":"copy.txt","content":"old"}),
            )
            .await;
            loop {
                let pending = approval(&mut events).await;
                if pending["status"] != "pending" {
                    continue;
                }
                assert_eq!(pending["display"]["kind"], "transfer");
                assert_eq!(
                    client
                        .post(format!(
                            "{}/bots/{id}/approvals/{}",
                            daemon.url,
                            pending["id"].as_str().unwrap()
                        ))
                        .bearer_auth(SETTINGS_TOKEN)
                        .json(&json!({"decision":"deny"}))
                        .send()
                        .await
                        .unwrap()
                        .status(),
                    StatusCode::ACCEPTED
                );
                break;
            }
            run = provider.next().await;
        }
        reply(run, "Checked the build.").await;
        assert_eq!(
            scheduled_result(&mut events).await["text"],
            "Checked the build."
        );
    }
    daemon.stop().await;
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
        let snapshot = daemon.snapshot(&client, id).await;
        assert!(snapshot["activityStatus"].is_null());
        assert!(snapshot.get("activityStep").is_none());
        let (run, result) = search(
            &mut provider,
            run,
            "contact",
            json!({"source":"builtin", "query":"ask_bot", "intent":"load"}),
        )
        .await;
        assert_ne!(result["status"], "loaded", "{result}");
        assert!(tool_definition(&run, "ask_bot").is_none());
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
    daemon.stop().await;
    let daemon = Daemon::start(&db, &provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Hello again.").await);
    let next = provider.next().await;
    timeout(DEADLINE, pending.response.closed())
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
        "contact",
        json!({"source":"builtin", "query":"ask_bot", "intent":"load"}),
    )
    .await;
    assert_ne!(result["status"], "loaded", "{result}");
    assert!(tool_definition(&report, "ask_bot").is_none());
    report
        .tools(&[(
            "guess",
            "ask_bot",
            json!({"recipient":"Other Bot", "task":"Answer me", "output":"answer"}),
        )])
        .await;
    let report = provider.next().await;
    assert!(
        report.last_message()["content"]
            .to_string()
            .contains("active authored Bot conversation")
    );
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
