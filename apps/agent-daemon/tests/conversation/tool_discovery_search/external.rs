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
            call = load_native(&mut provider, call, "web_fetch").await;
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
async fn library_save_reviews_web_snapshots_without_workspace_access() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let client = http_client();
    let mut provider = Provider::start().await;
    let db = dir.path().join("save/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, super::super::FULL_CONTEXT_MODEL).await;
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let url = format!("{}/bots/{bot}", daemon.url);
    let mut events = daemon.events(&client, bot, 0).await;
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot, "把网页存到资料库，以便之后核对。")
            .await,
    );
    let first = provider.next().await;
    let call = check_recall(
        &mut provider,
        first,
        &[
            ("zh_page", "给网页保存快照", "library_save"),
            ("en_page", "archive this web page for later", "library_save"),
            ("save_page", "save web page", "library_save"),
        ],
    )
    .await;
    let mut call = load_native(&mut provider, call, "library_save").await;
    for (id, args, reason) in [
        (
            "file",
            json!({"mode":"snapshot","path":"notes.md"}),
            "Workspace",
        ),
        (
            "link",
            json!({"mode":"workspace_link","path":"notes.md"}),
            "Workspace",
        ),
        (
            "link_url",
            json!({"mode":"workspace_link","url":"https://example.org"}),
            "path",
        ),
        (
            "link_mixed",
            json!({"mode":"workspace_link","path":"notes.md","url":"https://example.org"}),
            "path",
        ),
        (
            "snapshot_mixed",
            json!({"mode":"snapshot","path":"notes.md","url":"https://example.org"}),
            "path",
        ),
        (
            "local",
            json!({"mode":"web_snapshot","url":daemon.url}),
            "outside the public Web",
        ),
        (
            "mixed",
            json!({"mode":"web_snapshot","url":"https://example.org","path":"draft"}),
            "url",
        ),
        (
            "wrong",
            json!({"mode":"snapshot","url":"https://example.org"}),
            "path",
        ),
    ] {
        call.tools(&[(id, "library_save", args)]).await;
        call = provider.next().await;
        let result = host_tools::latest_result(&call);
        assert!(result.contains(reason), "{result}");
    }
    let args = json!({"mode":"web_snapshot","url":"https://example.org/report"});
    call.tools(&[("save", "library_save", args.clone())]).await;
    let review = host_tools::review(
        &mut provider,
        r#"{"always_ask":"no_match","allow_without_asking":"no_match"}"#,
    )
    .await;
    assert_eq!(review["proposed_call"]["arguments"], args);
    let pending = host_tools::approval(&mut events).await;
    assert_eq!(pending["tool"], "library_save");
    assert_eq!(
        pending["display"],
        json!({"kind":"web_snapshot", "url":"https://example.org/report"})
    );
    assert_eq!(pending["status"], "pending");
    let id = pending["id"].as_str().unwrap();
    client
        .post(format!("{url}/approvals/{id}"))
        .bearer_auth(&token)
        .json(&json!({"decision":"deny"}))
        .send()
        .await?
        .error_for_status()?;
    let call = provider.next().await;
    assert!(host_tools::latest_result(&call).contains("denied"));
    chat_reply(call, &mut reply, "没有保存网页。").await;
    let page: serde_json::Value = client
        .get(format!("{url}/library"))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["library_revision"], 0);
    daemon.stop().await;
    Ok(())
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
            ("zh_archive", "把工作区文件保存到资料库", "library_save"),
            (
                "en_archive",
                "archive this file in my Library",
                "library_save",
            ),
        ],
    )
    .await;
    let call = load_native(&mut provider, call, "read").await;
    let call = load_native(&mut provider, call, "library_save").await;
    std::fs::rename(workspace, dir.path().join("moved")).unwrap();
    let call = unavailable(&mut provider, call, "read").await;
    let call = unavailable(&mut provider, call, "write").await;
    let call = unavailable(&mut provider, call, "attach_images").await;
    assert!(tool_definition(&call, "library_save").is_some());
    call.tools(&[(
        "moved",
        "library_save",
        json!({"mode":"snapshot", "path":"notes.md"}),
    )])
    .await;
    let call = provider.next().await;
    assert!(host_tools::latest_result(&call).contains("Workspace"));
    chat_reply(call, &mut stream, "Workspace unavailable.").await;
    daemon.stop().await;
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
