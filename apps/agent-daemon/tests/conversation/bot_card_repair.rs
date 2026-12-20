use super::bot_cards::expect_tool_result;
use super::scheduled_tasks::tool_definition;
use super::tool_discovery_search::load_native;
use super::{Daemon, FULL_CONTEXT_MODEL, Provider, ReplyStream, bot_id, http_client};
use serde_json::{Value, json};

fn card(text: Value) -> Value {
    json!({"summary":"Build status", "data":{}, "components":[
        {"id":"root", "component":"Text", "properties":{"text":text}}
    ]})
}

#[tokio::test]
async fn anthropic_card_repair_exhaustion_disables_tools_and_commits_the_fallback() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    super::provision_settings(&db);
    let daemon = Daemon::launch(super::settings_command(&db, &provider)).await;
    let client = http_client();
    super::put_settings(
        &client,
        &daemon,
        json!({
            "provider":"anthropic", "model":"claude-haiku-4-5", "apiKey":super::ANTHROPIC_KEY
        }),
        axum::http::StatusCode::OK,
    )
    .await;
    let bot = daemon.create(&client).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Show the build status.")
            .await,
    );
    for id in ["initial", "repair_one", "repair_two"] {
        let call = provider.next().await;
        call.assert_request(
            super::MESSAGES_PATH,
            "claude-haiku-4-5",
            super::ANTHROPIC_KEY,
        );
        call.tools(&[(id, "show_card", card(json!("<b>Unsafe</b>")))])
            .await;
    }
    let fallback = provider.next().await;
    assert_eq!(fallback.body["tool_choice"], json!({"type":"none"}));
    assert_eq!(fallback.body["tools"].as_array().unwrap().len(), 1);
    assert!(tool_definition(&fallback, "tool_search").is_some());
    fallback.messages_reply("Build **passed**.").await;
    let committed = reply.expect("committed").await;
    assert_eq!(committed["text"], "Build **passed**.");
    assert!(committed.get("cards").is_none());
    assert!(reply.next().await.is_none());
    daemon.stop().await;
}

#[tokio::test]
async fn exhaustion_keeps_the_result_and_sibling_without_repeating_work() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let (daemon, workspace) =
        super::host_tools::start_for_model(directory.path(), &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Record the build. Ask where to deploy it.")
            .await,
    );
    #[cfg(unix)]
    let append = json!({"target":"bot_computer", "command":"printf x >> builds.txt"});
    #[cfg(windows)]
    let append = json!({"target":"bot_computer", "command":"Add-Content -LiteralPath builds.txt -Value x -NoNewline"});
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "shell").await;
    call.tools(&[("write", "shell", append.clone())]).await;
    let call = provider.next().await;
    let initial = load_native(&mut provider, call, "show_card").await;
    let log = workspace.join("builds.txt");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "x");
    let mut invalid = card(json!({"@path":"/status"}));
    invalid["data"] = json!({"status":"<b>Passed</b>"});
    initial
        .tools(&[
            ("sibling", "show_card", card(json!("Recorded"))),
            ("bad", "show_card", invalid.clone()),
        ])
        .await;
    let first = provider.next().await;
    expect_tool_result(&first, "sibling", "staged");
    expect_tool_result(&first, "bad", "raw HTML");
    expect_tool_result(&first, "bad", "DynamicString");
    expect_tool_result(&first, "bad", "2 corrections");
    assert_eq!(first.body["tools"].as_array().unwrap().len(), 2);
    assert!(tool_definition(&first, "tool_search").is_some());
    let show = tool_definition(&first, "show_card").unwrap();
    assert_eq!(
        show["parameters"]["properties"]["repair_id"]["enum"],
        json!([super::card_recall::result(&first, "bad")["repair_id"]])
    );
    let first = load_native(&mut provider, first, "card_components").await;
    first.tools(&[
        ("reference", "card_components", json!({"components":["Badge"]})),
        ("blocked", "tool_search", json!({"query":"shell"})),
        ("external", "tool_search", json!({"query":"inventory", "source":"mcp", "intent":"discover", "target":"inventory"})),
    ]).await;
    let first = provider.next().await;
    expect_tool_result(&first, "reference", "Badge");
    expect_tool_result(&first, "blocked", "no_match");
    expect_tool_result(&first, "external", "Do not repeat work");
    assert!(tool_definition(&first, "shell").is_none());
    first
        .tools(&[
            ("repeat", "shell", append.clone()),
            (
                "malformed",
                "show_card",
                json!({"components":[], "summary":"Missing data"}),
            ),
        ])
        .await;
    let second = provider.next().await;
    expect_tool_result(&second, "malformed", "data");
    expect_tool_result(&second, "malformed", "1 correction");
    second.tools(&[("last", "show_card", invalid)]).await;
    let fallback = provider.next().await;
    expect_tool_result(&fallback, "last", "Markdown");
    expect_tool_result(&fallback, "last", "question");
    assert_eq!(fallback.body["tool_choice"], "none");
    assert_eq!(fallback.body["tools"].as_array().unwrap().len(), 1);
    assert!(tool_definition(&fallback, "tool_search").is_some());
    // Ignore the tool list deliberately. No fourth generation or repeated work may run.
    fallback
        .tools(&[
            ("late", "show_card", card(json!("Too late"))),
            ("repeat_again", "shell", append),
            ("reload", "tool_search", json!({"query":"show_card"})),
        ])
        .await;
    let done = provider.next().await;
    expect_tool_result(&done, "late", "Markdown");
    expect_tool_result(&done, "reload", "Markdown");
    assert_eq!(done.body["tool_choice"], "none");
    let text = "Build **passed** and was recorded. Where should I deploy it?";
    done.text(text).await;
    let reply = stream.until("committed").await;
    assert_eq!(reply["text"], text);
    assert_eq!(reply["cards"].as_array().unwrap().len(), 1);
    assert_eq!(
        reply["cards"][0]["messages"][0]["createSurface"]["components"][0]["text"],
        "Recorded"
    );
    assert_eq!(std::fs::read_to_string(log).unwrap(), "x");
    let snapshot = daemon.snapshot(&client, id).await;
    let timeline = super::timeline_items(&snapshot);
    // The completed operation retains its approval. Presentation attempts have no entries.
    assert_eq!(
        timeline
            .iter()
            .map(|item| item["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["message", "approval", "message"]
    );
    assert_eq!(timeline[1]["approval"]["tool"], "shell");
    assert!(!snapshot.to_string().contains("DynamicString"));
    assert!(provider.calls.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn exhausting_one_parallel_presentation_cannot_spend_its_siblings_corrections() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("repairs/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Show two builds.").await);
    let bad = card(json!("<b>Unsafe</b>"));
    provider
        .next()
        .await
        .tools(&[
            ("a", "show_card", bad.clone()),
            ("b", "show_card", bad.clone()),
        ])
        .await;
    let first = provider.next().await;
    let repair = |id| super::card_recall::result(&first, id)["repair_id"].clone();
    let (a, b) = (repair("a"), repair("b"));
    assert!(a.is_string() && b.is_string() && a != b);
    let fix = |id: &Value, text: &str| {
        let mut input = card(json!(text));
        input["repair_id"] = id.clone();
        input
    };
    first
        .tools(&[
            ("a1", "show_card", fix(&a, "<b>Unsafe</b>")),
            ("duplicate", "show_card", fix(&a, "Duplicate")),
        ])
        .await;
    let second = provider.next().await;
    expect_tool_result(&second, "a1", "1 correction");
    expect_tool_result(&second, "duplicate", "repair_id");
    second
        .tools(&[("a2", "show_card", fix(&a, "<b>Unsafe</b>"))])
        .await;
    let fallback = provider.next().await;
    expect_tool_result(&fallback, "a2", "Markdown");
    fallback
        .tools(&[
            ("late", "show_card", fix(&a, "Late")),
            ("b1", "show_card", fix(&b, "<b>Unsafe</b>")),
        ])
        .await;
    let remaining = provider.next().await;
    expect_tool_result(&remaining, "late", "repair_id");
    expect_tool_result(&remaining, "b1", "1 correction");
    remaining
        .tools(&[("b2", "show_card", fix(&b, "Build B"))])
        .await;
    let done = provider.next().await;
    expect_tool_result(&done, "b2", "staged");
    done.text("Build A passed.").await;
    let reply = stream.until("committed").await;
    assert_eq!(reply["cards"].as_array().unwrap().len(), 1);
    assert_eq!(
        reply["cards"][0]["messages"][0]["createSurface"]["components"][0]["text"],
        "Build B"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn an_unsent_draft_and_retry_preserve_staged_cards_and_pending_repairs() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Compare builds.").await);
    let list = json!({"summary":"Builds", "data":{"items":[{"id":"a", "picked":false}]}, "components":[
        {"id":"root", "component":"List", "properties":{"rowKey":"id", "children":{"componentId":"choice","path":"/items"}}},
        {"id":"choice", "component":"CheckBox", "properties":{"label":"Pick", "value":{"@path":"picked"}}}
    ]});
    let mut missing = list.clone();
    missing["data"] = json!({});
    provider
        .next()
        .await
        .tools(&[
            ("initial", "show_card", card(json!("Build A"))),
            ("list", "show_card", missing),
            ("field", "show_card", list),
        ])
        .await;
    let first = provider.next().await;
    expect_tool_result(&first, "initial", "staged");
    expect_tool_result(&first, "list", "template path");
    expect_tool_result(&first, "list", "\"List\"");
    expect_tool_result(&first, "field", "frozen List");
    expect_tool_result(&first, "field", "\"CheckBox\"");
    let mut follow_up =
        ReplyStream::new(daemon.send(&client, bot_id(&bot), "Include build C.").await);
    let original = first.body.clone();
    first.text("Only build A is ready.").await;
    let continued = provider.next().await;
    assert_eq!(continued.body["tools"], original["tools"]);
    let prior = original["messages"].as_array().unwrap();
    let messages = continued.body["messages"].as_array().unwrap();
    assert_eq!(&messages[..prior.len()], prior);
    assert_eq!(
        messages[prior.len()]["content"],
        "[Unsent draft. The user never saw this reply.]\nOnly build A is ready."
    );
    assert_eq!(continued.last_message()["content"], "Include build C.");
    let before = continued.body.clone();
    continued.server_error().await;
    let retry = provider.next().await;
    assert_eq!(retry.body["messages"], before["messages"]);
    assert_eq!(retry.body["tools"], before["tools"]);
    retry
        .tools(&[
            ("list_fixed", "show_card", card(json!("Build B"))),
            ("field_fixed", "show_card", card(json!("Build C"))),
        ])
        .await;
    let done = provider.next().await;
    expect_tool_result(&done, "list_fixed", "staged");
    expect_tool_result(&done, "field_fixed", "staged");
    done.finish().await;
    let reply = stream.expect("committed").await;
    assert_eq!(reply["cards"].as_array().unwrap().len(), 3);
    assert_eq!(follow_up.expect("committed").await, reply);
    assert!(provider.calls.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn correction_gets_only_the_failing_component_and_function_schemas_once() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Show build status.")
            .await,
    );
    let broken = card(json!({"@call":"formatString", "args":{}}));
    provider
        .next()
        .await
        .tools(&[("broken", "show_card", broken.clone())])
        .await;
    let correction = provider.next().await;
    let feedback = correction.last_message()["content"].as_str().unwrap();
    for expected in [
        "Text 'root'",
        "Invalid arguments for 'formatString'",
        "\"functionArguments\"",
        "\"DynamicString\"",
        "\"AccessibilityAttributes\"",
    ] {
        assert!(
            feedback.contains(expected),
            "missing {expected} in {feedback}"
        );
    }
    for unrelated in ["\"Action\"", "\"ChildList\"", "\"numeric\"", "\"Button\""] {
        assert!(!feedback.contains(unrelated), "unexpected {unrelated}");
    }
    correction.tools(&[("again", "show_card", broken)]).await;
    let correction = provider.next().await;
    expect_tool_result(&correction, "again", "Invalid arguments for 'formatString'");
    assert_eq!(
        correction
            .chat_messages()
            .iter()
            .filter(|m| m["content"]
                .as_str()
                .is_some_and(|s| s.contains("\"functionArguments\"")))
            .count(),
        1
    );
    correction
        .tools(&[("fixed", "show_card", card(json!("Passed")))])
        .await;
    let done = provider.next().await;
    expect_tool_result(&done, "fixed", "staged");
    done.finish().await;
    let reply = stream.expect("committed").await;
    assert_eq!(reply["cards"].as_array().unwrap().len(), 1);
    assert_eq!(
        reply["cards"][0]["messages"][0]["createSurface"]["components"][0]["text"],
        "Passed"
    );
    assert!(provider.calls.is_empty());
    daemon.stop().await;
}
