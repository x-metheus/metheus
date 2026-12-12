//! Drive deferred native tools through the same Conversation as their execution tests.

use super::*;

#[tokio::test]
async fn web_fetch_keeps_its_public_destination_check_before_and_after_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("fetch/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Check the page.").await);
    let mut call = provider.next().await;
    for id in ["direct", "discovered"] {
        if id == "discovered" {
            call = load(&mut provider, call, "web_fetch").await;
        }
        let tools = call.body["tools"].to_string();
        call.tools(&[(
            id,
            "web_fetch",
            json!({"url":format!("{}/private-{id}", daemon.url)}),
        )])
        .await;
        call = provider.next().await;
        assert!(host_tools::latest_result(&call).contains("outside the public Web"));
        assert_eq!(call.body["tools"].to_string(), tools);
    }
    chat_reply(call, &mut stream, "This is a private address.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_workspace_that_moves_mid_turn_loses_candidates_and_loaded_definitions() {
    let dir = tempfile::tempdir().unwrap();
    let client = http_client();
    let mut provider = Provider::start().await;
    let (daemon, workspace) = host_tools::start(dir.path(), &provider).await;
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot_id(&bot), "Find workspace tools.")
            .await,
    );
    let call = provider.next().await;
    let call = check_recall(
        &mut provider,
        call,
        &[
            ("en_read", "Show file contents", "read"),
            ("zh_read", "帮我读取文件", "read"),
            ("en_edit", "Replace text in this file", "edit"),
            ("zh_edit", "帮我修改文件", "edit"),
            ("en_write", "Create file in workspace", "write"),
            ("zh_write", "需要写入文件", "write"),
            ("en_shell", "Run command in workspace", "shell"),
            ("zh_shell", "请执行命令", "shell"),
        ],
    )
    .await;
    let call = load(&mut provider, call, "read").await;
    std::fs::rename(workspace, dir.path().join("moved")).unwrap();
    let call = unavailable(&mut provider, call, "read").await;
    let call = unavailable(&mut provider, call, "write").await;
    chat_reply(call, &mut stream, "Workspace unavailable.").await;
    daemon.stop().await;
}

pub(crate) async fn load(provider: &mut Provider, call: ProviderCall, name: &str) -> ProviderCall {
    assert!(
        tool_definition(&call, name).is_none(),
        "initially offered {name}"
    );
    let (next, result) = search(
        provider,
        call,
        &format!("load_{name}"),
        json!({"query":name, "source":"builtin"}),
    )
    .await;
    assert_eq!(
        result,
        json!({"status":"loaded", "source":"builtin", "target":name})
    );
    assert!(tool_definition(&next, name).is_some(), "missing {name}");
    next
}

pub(crate) async fn unavailable(
    provider: &mut Provider,
    mut call: ProviderCall,
    name: &str,
) -> ProviderCall {
    for summaries in [true, false] {
        let (next, result) = search(
            provider,
            call,
            &format!("blocked_{name}_{summaries}"),
            json!({"query":name,"target":name,"source":"builtin","summaries_only":summaries}),
        )
        .await;
        assert_eq!(result["status"], "no_match", "{name} was offered");
        assert!(tool_definition(&next, name).is_none());
        call = next;
    }
    call
}
