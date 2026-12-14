//! Inspect turn-local schema visibility on the provider wire.

use super::*;

fn result(call: &ProviderCall, id: &str) -> Value {
    let messages = call.chat_messages();
    let mut calls = messages
        .iter()
        .flat_map(|m| m["tool_calls"].as_array().into_iter().flatten())
        .filter(|c| c["id"] == id);
    assert_eq!(calls.next().unwrap()["function"]["name"], "tool_search");
    assert!(calls.next().is_none());
    let mut results = messages.iter().filter(|m| m["tool_call_id"] == id);
    let text = results.next().unwrap()["content"].as_str().unwrap();
    assert!(results.next().is_none());
    serde_json::from_str(text).unwrap()
}

fn load(saved: &Value, name: &str) -> Value {
    json!({"query":name, "intent":"load", "target":saved["id"]})
}

#[derive(Clone, Copy, Debug)]
enum Agent {
    Root,
    Subagent,
    Run,
}

impl Agent {
    async fn start(
        self,
        daemon: &Daemon,
        provider: &mut Provider,
        id: &str,
    ) -> (ProviderCall, ReplyStream) {
        let client = http_client();
        if matches!(self, Self::Run) {
            let hook =
                crate::scheduled_tasks::webhooks::Webhook::create(daemon, &client, id, provider)
                    .await;
            hook.accept(daemon, &client, &json!({"build":1})).await;
            return (provider.next().await, daemon.events(&client, id, 0).await);
        }
        let mut stream = send(daemon, id, SETTINGS_TOKEN).await;
        let call = provider.next().await;
        if matches!(self, Self::Root) {
            return (call, stream);
        }
        let prompt = "Check warehouse inventory";
        call.tools(&[(
            "delegate",
            "task",
            json!({"description":"Inventory", "prompt":prompt}),
        )])
        .await;
        let (root, child) = provider.delegated_calls(prompt).await;
        chat_reply(root, &mut stream, "Checking inventory.").await;
        (
            child,
            daemon.events(&client, id, stream.cursor.unwrap()).await,
        )
    }
}

#[tokio::test]
async fn a_follow_up_to_the_same_subagent_does_not_replay_a_previous_turn_schema() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("lookup").await;
    peer.state.schema_padding.store(1400, Ordering::SeqCst);
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let prompt = "Check inventory";
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description":"Inventory", "prompt":prompt}),
        )])
        .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    let id = root.started_agent().to_owned();
    chat_reply(root, &mut stream, "Checking.").await;
    let (child, schema) = search(&mut provider, child, "schema", load(&saved, "lookup")).await;
    assert_eq!(schema["status"], "loaded");
    child.text("Ready.").await;
    child.finish().await;
    let report = provider.next().await;
    let text = "Check once more.";
    report
        .tools(&[("more", "message", json!({"agent":id,"text":text}))])
        .await;
    let (root, child) = provider.delegated_calls(text).await;
    assert!(!child.body.to_string().contains(&"x".repeat(1400)));
    let (child, second) = search(&mut provider, child, "reload", load(&saved, "lookup")).await;
    assert_eq!(second["status"], "loaded");
    root.text("Checking again.").await;
    root.finish().await;
    child.text("Done.").await;
    child.finish().await;
    let report = provider.next().await;
    report.text("Checked.").await;
    report.finish().await;
    daemon.stop().await;
}

#[tokio::test]
async fn admission_can_excerpt_a_result_just_below_the_compaction_threshold() {
    // Loading this schema must tip even the shorter Subagent prompt over the
    // context limit, while the entire dense result still fits beforehand.
    const SCHEMA_CHARS: usize = 4_500;
    for agent in [Agent::Root, Agent::Subagent] {
        let dir = tempfile::tempdir().unwrap();
        let mut provider = Provider::start().await;
        let peer = Mcp::start("lookup").await;
        peer.state
            .schema_padding
            .store(SCHEMA_CHARS, Ordering::SeqCst);
        let (daemon, workspace) =
            host_tools::start_for_model(dir.path(), &provider, "gpt-4-32k").await;
        let dense = format!("{}\n", "🫠".repeat(500)).repeat(7);
        std::fs::write(workspace.join("dense.txt"), &dense).unwrap();
        let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
        let bot = daemon.create(&http_client()).await;
        let (first, mut stream) = agent.start(&daemon, &mut provider, bot_id(&bot)).await;
        first
            .tools(&[(
                "dense",
                "read",
                json!({"target":"host", "path":"dense.txt"}),
            )])
            .await;
        let call = provider.next().await;
        let full = latest_result(&call);
        assert_eq!(full.matches('🫠').count(), 3500);
        let (call, schema) = search(&mut provider, call, "schema", load(&saved, "lookup")).await;
        assert_eq!(schema["status"], "loaded", "{schema}");
        assert_eq!(
            result(&call, "schema")["inputSchema"]["description"],
            "x".repeat(SCHEMA_CHARS)
        );
        let wire = call.body.to_string();
        assert!(wire.contains("Tool result truncated"), "{agent:?}");
        assert!(wire.matches('🫠').count() < 3500, "{agent:?}");
        if matches!(agent, Agent::Root) {
            chat_reply(call, &mut stream, "Done.").await;
        } else {
            call.text("Done.").await;
            call.finish().await;
            let report = provider.next().await;
            report.text("Done.").await;
            report.finish().await;
            assert_eq!(stream.until("committed").await["text"], "Done.");
        }
        daemon.stop().await;
    }
}

#[tokio::test]
async fn later_pressure_preserves_complete_schemas_on_each_agent_and_model() {
    for model in ["gpt-4o", "gpt-4-32k"] {
        for agent in [Agent::Root, Agent::Subagent, Agent::Run] {
            let dir = tempfile::tempdir().unwrap();
            let mut provider = Provider::start().await;
            let peer = Mcp::start("lookup").await;
            peer.state.schema_padding.store(1400, Ordering::SeqCst);
            let (daemon, workspace) =
                host_tools::start_for_model(dir.path(), &provider, model).await;
            std::fs::write(
                workspace.join("dense.txt"),
                format!("{}\n", "🫠".repeat(500)).repeat(16),
            )
            .unwrap();
            let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
            let bot = daemon.create(&http_client()).await;
            let (first, mut stream) = agent.start(&daemon, &mut provider, bot_id(&bot)).await;
            let (call, schema) =
                search(&mut provider, first, "schema", load(&saved, "lookup")).await;
            assert_eq!(schema["status"], "loaded", "{model} {schema}");
            assert_eq!(schema["inputSchema"]["description"], "x".repeat(1400));
            let reads = ["dense1", "dense2", "dense3", "dense4", "dense5"]
                .map(|id| (id, "read", json!({"target":"host", "path":"dense.txt"})));
            call.tools(&reads).await;
            let call = provider.next().await;
            assert!(
                call.last_message()
                    .to_string()
                    .contains("Tool result truncated"),
                "expected pressure for {model}"
            );
            assert_eq!(result(&call, "schema"), schema);
            let (call, repeated) =
                search(&mut provider, call, "again", load(&saved, "lookup")).await;
            assert_eq!(repeated["status"], "already_loaded");
            assert_eq!(result(&call, "schema"), schema);
            let (call, second) =
                search(&mut provider, call, "second", load(&saved, "change_item")).await;
            assert_eq!(second["status"], "loaded", "{model} {second}");
            assert_eq!(result(&call, "schema"), schema);
            match agent {
                Agent::Root => chat_reply(call, &mut stream, "Done.").await,
                Agent::Subagent | Agent::Run => {
                    call.text("Done.").await;
                    call.finish().await;
                    if matches!(agent, Agent::Subagent) {
                        let report = provider.next().await;
                        assert!(!report.body.to_string().contains(&"x".repeat(1400)));
                        report.text("Done.").await;
                        report.finish().await;
                    }
                    loop {
                        let committed = stream.until("committed").await;
                        if committed["text"] == "Done." {
                            break;
                        }
                    }
                }
            }
            daemon.stop().await;
        }
    }
}

#[tokio::test]
async fn impossible_later_context_never_dispatches_a_partial_request_or_replays_a_write() {
    for (agent, unknown) in [
        (Agent::Root, false),
        (Agent::Root, true),
        (Agent::Subagent, false),
        (Agent::Run, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut provider = Provider::start().await;
        let peer = Mcp::start("lookup").await;
        peer.state.schema_padding.store(1400, Ordering::SeqCst);
        let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, "gpt-4-32k").await;
        let mut draft = peer.draft();
        draft["permission"] = json!("always_allow");
        let saved = app(&daemon, Method::POST, "", Some(draft)).await;
        // A lost write response may mark its connection unavailable. Keep the
        // second load independent of that notification and eligible for admission.
        let other = Mcp::start("lookup").await;
        let second = app(&daemon, Method::POST, "", Some(other.draft())).await;
        let client = http_client();
        let bot = daemon.create(&client).await;
        let id = bot_id(&bot);
        let (first, mut stream) = agent.start(&daemon, &mut provider, id).await;
        let (call, schema) =
            search(&mut provider, first, "schema", load(&saved, "change_item")).await;
        assert_eq!(schema["status"], "loaded", "{schema}");
        peer.state.drop_response.store(unknown, Ordering::SeqCst);
        call.tools(&[("write", "mcp_call", args(&saved, "change_item", "bolts"))])
            .await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains(if unknown {
                "outcome_unknown"
            } else {
                "fixture done"
            }),
            "{}",
            latest_result(&call)
        );
        assert_eq!(peer.calls(), 1);
        // The second definition fits the allowance, but the model supplied a
        // call too large to keep paired with it even after all excerpts go.
        call.tools(&[(
            "oversized",
            "tool_search",
            load(&second, &format!("lookup{}", " ".repeat(80000))),
        )])
        .await;
        match agent {
            Agent::Root => {
                let failure = tokio::select! {
                    _ = provider.next() => panic!("partial root request"),
                    failure = stream.expect("error") => failure,
                };
                assert_eq!(failure["code"], "turn_context_after_tools");
                assert!(stream.next().await.is_none());
                let snapshot = daemon.snapshot(&client, id).await;
                assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
                assert_eq!(
                    snapshot["items"][0]["work"]["problem"]["code"],
                    failure["code"]
                );
            }
            Agent::Subagent => {
                let report = provider.next().await;
                assert!(!report.body.to_string().contains(&"x".repeat(1400)));
                assert!(
                    report.body["messages"]
                        .to_string()
                        .contains("model context"),
                    "{}",
                    report.last_message()
                );
                report.text("Context exhausted.").await;
                report.finish().await;
                assert_eq!(
                    stream.until("committed").await["text"],
                    "Context exhausted."
                );
            }
            Agent::Run => tokio::select! {
                _ = provider.next() => panic!("partial run request"),
                failures = crate::scheduled_tasks::wait_for_failures(&daemon, &client, id, 1) => {
                    assert_eq!(failures[0]["problem"]["code"], "turn_context_after_tools", "{failures:?}");
                },
            },
        }
        daemon.stop().await;
        assert_eq!(peer.calls(), 1);
        assert_eq!(traffic(&other), [1, 1, 0]);
        assert!(provider.calls.is_empty());
    }
}

#[tokio::test]
async fn compacts_a_mixed_parallel_exchange_without_orphaning_the_schema() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("lookup").await;
    peer.state.schema_padding.store(1400, Ordering::SeqCst);
    let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, "gpt-4-32k").await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    provider
        .next()
        .await
        .tools(&[
            ("schema", "tool_search", load(&saved, "lookup")),
            (
                "noise",
                "tool_search",
                json!({"query":"z".repeat(64000), "source":"builtin"}),
            ),
        ])
        .await;
    let call = tokio::select! {
        call = provider.next() => call,
        error = stream.until("error") => panic!("removing an unrelated pair should suffice: {error}"),
    };
    assert_eq!(
        result(&call, "schema")["inputSchema"]["description"],
        "x".repeat(1400)
    );
    assert!(!call.body["messages"].to_string().contains("\"noise\""));
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn parallel_discovery_and_load_do_not_retry_a_failed_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::with_pages(
        "lookup",
        ToolPages::Script {
            modern: true,
            pages: vec![Value::Null, page("lookup")],
        },
    )
    .await;
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    provider
        .next()
        .await
        .tools(&[
            ("load", "tool_search", load(&saved, "lookup")),
            (
                "browse",
                "tool_search",
                json!({"query":"", "intent":"discover", "target":saved["id"]}),
            ),
        ])
        .await;
    let call = provider.next().await;
    assert_eq!(traffic(&peer), [1, 1, 0]);
    for id in ["load", "browse"] {
        assert_eq!(result(&call, id)["status"], "unavailable");
    }
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn concurrent_loads_spend_once_and_compete_for_the_remaining_budget() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, "gpt-4-32k").await;
    let one = Mcp::start("first").await;
    let two = Mcp::start("second").await;
    let three = Mcp::start("third").await;
    const SMALL: usize = 1200;
    const LARGE: usize = 2300;
    one.state.schema_padding.store(SMALL, Ordering::SeqCst);
    two.state.schema_padding.store(LARGE, Ordering::SeqCst);
    three.state.schema_padding.store(LARGE, Ordering::SeqCst);
    let first = app(&daemon, Method::POST, "", Some(one.draft())).await;
    let second = app(&daemon, Method::POST, "", Some(two.draft())).await;
    let third = app(&daemon, Method::POST, "", Some(three.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    provider
        .next()
        .await
        .tools(&[
            ("a", "tool_search", load(&first, "first")),
            ("b", "tool_search", load(&first, "first")),
        ])
        .await;
    let call = provider.next().await;
    let [a, b] = ["a", "b"].map(|id| result(&call, id));
    let loaded = if a["status"] == "loaded" {
        assert_eq!(b["status"], "already_loaded");
        "a"
    } else {
        assert_eq!(a["status"], "already_loaded");
        "b"
    };
    assert_eq!(call.body.to_string().matches(&"x".repeat(SMALL)).count(), 1);
    call.tools(&[
        ("c", "tool_search", load(&second, "second")),
        ("d", "tool_search", load(&third, "third")),
    ])
    .await;
    let call = provider.next().await;
    let [c, d] = ["c", "d"].map(|id| result(&call, id));
    let (winner, rejected, remove, retry) = if c["status"] == "loaded" {
        (c, d, second, load(&third, "third"))
    } else {
        (d, c, third, load(&second, "second"))
    };
    assert_eq!(winner["status"], "loaded", "{winner} {rejected}");
    assert_eq!(winner["inputSchema"]["description"], "x".repeat(LARGE));
    assert_eq!(rejected["status"], "budget_exhausted", "{rejected}");
    assert!(rejected["hint"].is_string());
    assert_eq!(
        result(&call, loaded)["inputSchema"]["description"],
        "x".repeat(SMALL)
    );
    settings(
        &daemon,
        Method::DELETE,
        &format!("/{}", remove["id"].as_str().unwrap()),
        None,
    )
    .await
    .error_for_status()
    .unwrap();
    let (call, reloaded) = search(&mut provider, call, "retry", retry).await;
    assert_eq!(reloaded["status"], "loaded", "{reloaded}");
    assert_eq!(call.body.to_string().matches(&"x".repeat(LARGE)).count(), 1);
    assert_eq!(
        result(&call, loaded)["inputSchema"]["description"],
        "x".repeat(SMALL)
    );
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_refresh_revokes_only_changed_definitions_on_the_same_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let catalog = |description: &str| {
        json!({"tools":[
            {"name":"lookup","inputSchema":{"type":"object","description":description}},
            {"name":"keep","inputSchema":{"type":"object","description":"still-eligible"}},
            {"name":"huge","inputSchema":{"type":"object","description":"q".repeat(9000)}}
        ]})
    };
    let old = catalog("obsolete-schema");
    let peer = Mcp::with_pages(
        "lookup",
        ToolPages::Script {
            modern: false,
            pages: vec![old.clone(), old.clone(), old, catalog("updated-schema")],
        },
    )
    .await;
    let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, "gpt-4-32k").await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let first = provider.next().await;
    let (call, refused) = search(&mut provider, first, "too_big", load(&saved, "huge")).await;
    assert_eq!(refused["status"], "budget_exhausted");
    assert!(refused["hint"].is_string());
    assert!(!call.body.to_string().contains(&"q".repeat(64)));
    let (call, _) = search(&mut provider, call, "old", load(&saved, "lookup")).await;
    let (call, retained) = search(&mut provider, call, "keep", load(&saved, "keep")).await;
    assert!(call.body.to_string().contains("obsolete-schema"));
    assert_eq!(retained["inputSchema"]["description"], "still-eligible");
    let (call, current) = search(&mut provider, call, "new", load(&saved, "lookup")).await;
    assert_eq!(current["inputSchema"]["description"], "updated-schema");
    assert_eq!(result(&call, "keep"), retained);
    assert_eq!(result(&call, "old")["status"], "changed");
    assert!(!call.body.to_string().contains("obsolete-schema"));
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn private_summaries_and_schema_stay_expired_after_revocation_or_rotation() {
    for change in ["revoke", "rotate"] {
        let dir = tempfile::tempdir().unwrap();
        let mut provider = Provider::start().await;
        let peer = Mcp::with_pages(
            "private_sku_lookup",
            ToolPages::Script {
                modern: true,
                pages: vec![page("private_sku_lookup")],
            },
        )
        .await;
        let (daemon, _) = start(dir.path(), &provider, &peer).await;
        let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
        let bot = daemon.create(&http_client()).await;
        let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
        let mut call = provider.next().await;
        for (id, local) in [("remote", false), ("offline", true)] {
            let (next, _) = search(
                &mut provider,
                call,
                id,
                json!({
                    "query":"sku", "target":saved["id"], "intent":"discover", "summaries_only":local
                }),
            )
            .await;
            assert_eq!(
                result(&next, id)["candidates"][0]["name"],
                "private_sku_lookup"
            );
            call = next;
        }
        // Select by opaque ID so the tool name occurs only in revocable results.
        let target = &result(&call, "offline")["candidates"][0]["target"];
        let (mut call, schema) = search(
            &mut provider,
            call,
            "schema",
            json!({"query":"", "target":target, "intent":"load"}),
        )
        .await;
        assert_eq!(schema["inputSchema"]["description"], "schema-marker");
        assert_eq!(traffic(&peer), [1, 1, 0]);
        let mut draft = peer.draft();
        if change == "revoke" {
            draft["permission"] = json!("blocked");
        } else {
            draft["credential"] = json!(REFRESHED);
        }
        app(
            &daemon,
            Method::PUT,
            &format!("/{}", saved["id"].as_str().unwrap()),
            Some(draft),
        )
        .await;
        let before = peer.requests();
        // Each request is projected from the original history, including later calls.
        for id in ["next", "later"] {
            let (next, _) = search(
                &mut provider,
                call,
                id,
                json!({"query":"read", "source":"builtin"}),
            )
            .await;
            let body = next.body.to_string();
            assert!(!body.contains("private_sku_lookup"), "{change} {id}");
            assert!(!body.contains("schema-marker"), "{change} {id}");
            for expired in ["remote", "offline", "schema"] {
                assert_eq!(result(&next, expired)["status"], "changed");
            }
            assert_eq!(peer.requests(), before);
            call = next;
        }
        chat_reply(call, &mut stream, "Done.").await;
        daemon.stop().await;
    }
}

#[tokio::test]
async fn revocation_removes_only_the_affected_schema_even_without_pressure() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let peer = Mcp::start("private_tool").await;
    let other = Mcp::start("other_tool").await;
    peer.state.schema_padding.store(1400, Ordering::SeqCst);
    other.state.schema_padding.store(1200, Ordering::SeqCst);
    let (daemon, _) = start(dir.path(), &provider, &peer).await;
    let saved = app(&daemon, Method::POST, "", Some(peer.draft())).await;
    let second = app(&daemon, Method::POST, "", Some(other.draft())).await;
    let bot = daemon.create(&http_client()).await;
    let mut stream = send(&daemon, bot_id(&bot), SETTINGS_TOKEN).await;
    let first = provider.next().await;
    let (call, _) = search(
        &mut provider,
        first,
        "private",
        load(&saved, "private_tool"),
    )
    .await;
    let (call, _) = search(&mut provider, call, "other", load(&second, "other_tool")).await;
    assert_eq!(
        result(&call, "private")["inputSchema"]["description"],
        "x".repeat(1400)
    );
    assert_eq!(
        result(&call, "other")["inputSchema"]["description"],
        "x".repeat(1200)
    );
    let mut draft = peer.draft();
    draft["permission"] = json!("blocked");
    app(
        &daemon,
        Method::PUT,
        &format!("/{}", saved["id"].as_str().unwrap()),
        Some(draft),
    )
    .await;
    let (next, repeated) = search(&mut provider, call, "again", load(&second, "other_tool")).await;
    assert!(!next.body.to_string().contains(&"x".repeat(1400)));
    assert_eq!(result(&next, "private")["status"], "changed");
    assert_eq!(
        result(&next, "other")["inputSchema"]["description"],
        "x".repeat(1200)
    );
    assert_eq!(repeated["status"], "already_loaded");
    chat_reply(next, &mut stream, "Done.").await;
    daemon.stop().await;
}
