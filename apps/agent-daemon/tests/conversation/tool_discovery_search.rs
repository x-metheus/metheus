//! Check recall, ordering and native visibility through the scripted Chat Completions provider.

#[path = "tool_discovery_search/external.rs"]
pub(crate) mod external;
#[path = "tool_discovery_search/fixtures.rs"]
mod fixtures;

use super::scheduled_tasks::{
    TOOL,
    discovery::{search, web_choices},
    tool_definition,
};
use super::*;

pub(super) async fn load_native(
    provider: &mut Provider,
    call: ProviderCall,
    name: &str,
) -> ProviderCall {
    assert!(
        tool_definition(&call, name).is_none(),
        "already visible: {name}"
    );
    let initial = call.body["tools"].clone();
    let (next, result) = search(
        provider,
        call,
        &format!("load_{name}"),
        json!({"query":name, "source":"builtin"}),
    )
    .await;
    assert_eq!(result["status"], "loaded", "{result}");
    assert_eq!(result["target"], name);
    assert!(tool_definition(&next, name).unwrap()["parameters"].is_object());
    let mut remaining = next.body["tools"].clone();
    remaining
        .as_array_mut()
        .unwrap()
        .retain(|tool| tool["function"]["name"] != name);
    assert_eq!(
        remaining, initial,
        "unexpected changes while loading {name}"
    );
    next
}

#[tokio::test]
async fn exact_choice_and_a2ui_aliases_load_the_corresponding_reply_tool() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("search/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    for (query, expected) in [("选择卡", "ask_question"), ("a2ui卡片", "show_card")] {
        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), query).await);
        let call = provider.next().await;
        assert!(tool_definition(&call, expected).is_none());
        let (next, result) = search(&mut provider, call, expected, json!({"query":query})).await;
        assert_eq!(result["status"], "loaded", "{query}");
        assert!(tool_definition(&next, expected).is_some());
        chat_reply(next, &mut stream, "OK").await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn explicit_discovery_and_load_of_reply_tools_work_without_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("search/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "内置选择卡呢？").await);
    let call = provider.next().await;
    let (mut call, result) = search(
        &mut provider,
        call,
        "browse",
        json!({"query":"ask_question","intent":"discover"}),
    )
    .await;
    assert_eq!(result["status"], "summaries");
    assert_eq!(result["candidates"][0]["target"], "ask_question");
    for (name, args) in [
        (
            "ask_question",
            json!({"query":"ask_question","source":"builtin","intent":"load"}),
        ),
        ("show_card", json!({"query":"show_card","intent":"load"})),
        (
            "card_components",
            json!({"query":"card_components","target":"card_components","intent":"load"}),
        ),
    ] {
        assert!(tool_definition(&call, name).is_none());
        let (next, result) = search(&mut provider, call, name, args).await;
        assert_eq!(result["status"], "loaded", "{name}");
        assert!(tool_definition(&next, name).is_some());
        call = next;
    }
    call.tools(&[(
        "choose",
        "ask_question",
        json!({"questions":[{
            "id":"color", "kind":"single", "prompt":"选一个颜色", "options":[
                {"id":"blue","label":"深蓝"}, {"id":"orange","label":"暖橙"}
            ]
        }]}),
    )])
    .await;
    provider.next().await.finish().await;
    let reply = stream.until("committed").await;
    let question = &reply["cards"][0]["question"];
    assert_eq!(question["id"], "color");
    assert_eq!(question["options"][0]["label"], "深蓝");
    daemon.stop().await;
}

#[tokio::test]
async fn labeled_queries_find_the_eligible_builtin_in_the_first_five() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = web_search::configured(
        &dir.path().join("search/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    for cases in [
        fixtures::SCHEDULED_TASKS,
        fixtures::CONVERSATION,
        fixtures::WORK,
        fixtures::WEB,
    ] {
        let mut stream =
            ReplyStream::new(daemon.send(&client, bot_id(&bot), "What can you do?").await);
        let call = provider.next().await;
        let call = check_recall(&mut provider, call, cases).await;
        chat_reply(call, &mut stream, "I can help.").await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn labeled_image_queries_require_an_eligible_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start(dir.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Send a chart.").await);
    let call = provider.next().await;
    let call = check_recall(&mut provider, call, fixtures::IMAGES).await;
    chat_reply(call, &mut stream, "Which chart?").await;
    daemon.stop().await;
}

// A configured workspace or device fixture can drive the same check in its own scope.
pub(super) async fn check_recall(
    provider: &mut Provider,
    mut call: ProviderCall,
    cases: &[fixtures::Case],
) -> ProviderCall {
    let initial = call.body["tools"].clone();
    for &(id, query, target) in cases {
        let (next, result) = search(
            provider,
            call,
            id,
            json!({"query":query,"source":"builtin","summaries_only":true}),
        )
        .await;
        assert_eq!(result["status"], "summaries", "{id}");
        assert!(
            result["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .take(5)
                .any(|c| c["source"] == "builtin" && c["target"] == target),
            "{id} should find {target}"
        );
        assert_eq!(next.body["tools"], initial);
        call = next;
    }
    call
}

#[tokio::test]
async fn a_more_specific_mention_outranks_history_but_cannot_settle_a_collision() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("collision/.metheus/metheus.sqlite3");
    let daemon = web_search::configured(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Find a page.").await);
    let call = provider.next().await;
    let (call, _) = search(&mut provider, call, "load", json!({"query":"web_fetch"})).await;
    let (call, result) = search(
        &mut provider,
        call,
        "specific",
        json!({"query":"请搜索网页上的资料"}),
    )
    .await;
    assert_eq!(result["status"], "ambiguous");
    assert_eq!(result["candidates"][0]["target"], "web_search");
    assert_eq!(result["candidates"][1]["target"], "web_fetch");
    let (call, result) = search(&mut provider, call, "collision", json!({"query":"网页"})).await;
    assert_eq!(result["status"], "ambiguous");
    assert_eq!(result["candidates"][0]["target"], "web_fetch");
    chat_reply(call, &mut stream, "I found two tools.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn the_ninth_distinct_load_evicts_the_oldest_preference() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("capacity/.metheus/metheus.sqlite3");
    let daemon = web_search::configured(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Explore these tools.")
            .await,
    );
    let mut call = provider.next().await;
    for (id, query) in [("removed", "set_status"), ("old_alias", "更新进度")] {
        let (next, result) = search(&mut provider, call, id, json!({"query":query})).await;
        assert!(!result.to_string().contains("set_status"));
        assert!(tool_definition(&next, "set_status").is_none());
        call = next;
    }
    for target in [
        "web_search",
        "recall",
        "message",
        "wait",
        "show_card",
        "ask_question",
        "work_status",
        "http_request",
    ] {
        let (next, result) = search(&mut provider, call, target, json!({"query":target})).await;
        assert_eq!(result["status"], "loaded", "{target}");
        call = next;
    }
    let call = web_choices(&mut provider, call, "full", "web_search").await;
    let (call, result) = search(&mut provider, call, "overflow", json!({"query":"task"})).await;
    assert_eq!(result["status"], "loaded");
    let call = web_choices(&mut provider, call, "evicted", "web_fetch").await;
    chat_reply(call, &mut stream, "Done.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn only_successful_loads_break_ties_without_selecting_or_restoring_visibility() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("history/.metheus/metheus.sqlite3");
    let daemon = web_search::configured(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Find the web tools.").await);
    let call = provider.next().await;
    let initial = call.body["tools"].clone();
    let mut call = web_choices(&mut provider, call, "cold", "web_fetch").await;
    for (label, args, status) in [
        ("search", json!({"query":"web_search"}), "loaded"),
        ("plans", json!({"query":"定时任务"}), "loaded"),
        ("repeat", json!({"query":"web_search"}), "already_loaded"),
        (
            "failed",
            json!({"query":REJECTED_API_KEY, "target":"web_fetch"}),
            "no_match",
        ),
        (
            "browse",
            json!({"query":"web_fetch","summaries_only":true}),
            "summaries",
        ),
    ] {
        let (next, result) = search(&mut provider, call, label, args).await;
        assert_eq!(result["status"], status, "{label}");
        assert!(!result.to_string().contains(REJECTED_API_KEY));
        call = next;
    }
    assert!(tool_definition(&call, TOOL).is_some());
    chat_reply(call, &mut stream, "I found them.").await;

    let mut stream = ReplyStream::new(daemon.send(&client, id, "What about the web?").await);
    let call = provider.next().await;
    assert_eq!(call.body["tools"], initial);
    let call = web_choices(&mut provider, call, "warm", "web_search").await;
    assert_eq!(call.body["tools"], initial);
    let (call, result) = search(
        &mut provider,
        call,
        "recent",
        json!({"query":"","summaries_only":true}),
    )
    .await;
    assert_eq!(result["candidates"][0]["target"], TOOL);
    assert_eq!(result["candidates"][1]["target"], "web_search");
    assert!(!result.to_string().contains(REJECTED_API_KEY));
    assert_eq!(call.body["tools"], initial);
    chat_reply(call, &mut stream, "There are two web tools.").await;
    daemon.stop().await;

    let daemon = web_search::configured(&db, &provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Find them again.").await);
    let call = provider.next().await;
    let call = web_choices(&mut provider, call, "restart", "web_fetch").await;
    chat_reply(call, &mut stream, "Found them.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn cancelling_and_disposing_a_bot_leaves_other_agents_independent() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("disposal/.metheus/metheus.sqlite3");
    let daemon = web_search::configured(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Find tools.").await);
    let call = provider.next().await;
    let (call, _) = search(&mut provider, call, "load", json!({"query":"web_search"})).await;
    let pending = web_choices(&mut provider, call, "before_cancel", "web_search").await;

    let mut check_new_bot = async |label: &str| {
        let other = daemon.create(&client).await;
        let mut reply = ReplyStream::new(
            daemon
                .send(&client, bot_id(&other), "What can you find?")
                .await,
        );
        let call = provider.next().await;
        let call = web_choices(&mut provider, call, label, "web_fetch").await;
        chat_reply(call, &mut reply, "Two web tools.").await;
    };
    check_new_bot("other_bot").await;
    let deleted = client
        .delete(format!("{}/bots/{id}", daemon.url))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    timeout(DEADLINE, pending.response.closed())
        .await
        .expect("cancelled search stream");
    assert!(stream.next().await.is_none());
    check_new_bot("after_disposal").await;
    daemon.stop().await;
}
