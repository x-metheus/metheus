use super::*;
use crate::host_tools::{set_permissions, tool};
use crate::scheduled_tasks::{chat_tool, scheduled_result, webhooks::Webhook};

const NOTICE: &str = "http://127.0.0.1:8703/notice";

#[tokio::test]
async fn a_run_needs_its_own_discovery_and_cannot_switch_targets_after_service_loss() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = routing::with_screen(dir.path(), &provider).await;
    executor.reply.lock().unwrap()["browser_actions"] = json!(true);
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = plan(&daemon, id, &mut provider, "normal").await;
    let mut chat = ReplyStream::new(
        daemon
            .send(&client, id, "Check the Bot Computer browser.")
            .await,
    );
    let first = provider.next().await;
    let chat_call = load_native(&mut provider, first, OPEN).await;
    hook.accept(&daemon, &client, &json!({"fallback":"Agent Workspace"}))
        .await;
    let mut run = provider.next().await;
    assert!(tool_definition(&run, OPEN).is_none());
    tool(run, 0, OPEN, json!({"url":NOTICE})).await;
    run = provider.next().await;
    assert!(latest_result(&run).contains("unavailable"));
    for name in ["desktop_shell", "read"] {
        let (next, result) = search(
            &mut provider,
            run,
            name,
            json!({"query":name,"target":name,"source":"builtin"}),
        )
        .await;
        assert_eq!(result["status"], "no_match", "{name}: {result}");
        run = next;
    }
    tool(
        run,
        1,
        "desktop_shell",
        json!({"device":"Laptop","cwd":"Documents","command":"pwd"}),
    )
    .await;
    run = provider.next().await;
    assert!(
        latest_result(&run).contains("Scheduled Tasks cannot run commands"),
        "{}",
        latest_result(&run)
    );
    run = load_native(&mut provider, run, OPEN).await;
    assert!(executor.actions.lock().unwrap().is_empty());
    drop(executor);
    tool(run, 2, OPEN, json!({"url":NOTICE})).await;
    run = provider.next().await;
    assert!(latest_result(&run).contains("Bot Computer unavailable"));
    tool(run, 3, "read", json!({"path":"private.txt"})).await;
    run = provider.next().await;
    assert!(!latest_result(&run).contains("workspace only"));
    assert!(
        latest_result(&run).contains("Bot Computer"),
        "{}",
        latest_result(&run)
    );
    run.text("Bot Computer unavailable").await;
    run.finish().await;
    chat_reply(chat_call, &mut chat, "Checked the browser tools.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_saved_browser_plan_cannot_fall_back_after_restart_without_an_executor() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = routing::with_screen(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = plan(&daemon, id, &mut provider, "normal").await;
    daemon.stop().await;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let mut events = daemon.events(&client, id, 0).await;
    hook.accept(&daemon, &client, &json!({"fallback":"Agent Workspace"}))
        .await;
    let mut run = provider.next().await;
    for name in [OPEN, "read", "desktop_read"] {
        let (next, result) = search(
            &mut provider,
            run,
            name,
            json!({"query":name,"target":name,"source":"builtin"}),
        )
        .await;
        assert_eq!(result["status"], "no_match", "{name}: {result}");
        run = next;
    }
    tool(run, 1, "read", json!({"path":"private.txt"})).await;
    let run = provider.next().await;
    assert!(
        latest_result(&run).contains("Bot Computer"),
        "{}",
        latest_result(&run)
    );
    run.text("Browser unavailable.").await;
    run.finish().await;
    scheduled_result(&mut events).await;
    assert!(executor.actions.lock().unwrap().is_empty());
    daemon.stop().await;
}

async fn plan(daemon: &Daemon, id: &str, provider: &mut Provider, mode: &str) -> Webhook {
    let request = format!("On webhook, use the Bot Computer browser to report {NOTICE} ({mode}).");
    custom_plan(daemon, id, provider, mode, &request).await
}

async fn custom_plan(
    daemon: &Daemon,
    id: &str,
    provider: &mut Provider,
    mode: &str,
    request: &str,
) -> Webhook {
    let client = http_client();
    let (mut stream, call, saved) = chat_tool(
        daemon,
        &client,
        id,
        provider,
        request,
        json!({"action":"create", "name":"Supplier notice", "instructions":request,
               "permissionMode":mode,"trigger":{"kind":"webhook"}, "evidence":request}),
    )
    .await;
    assert_eq!(saved["plan"]["permissionMode"], mode, "{saved}");
    chat_reply(call, &mut stream, "The webhook is ready.").await;
    Webhook::from_plan(daemon, &client, id, &saved["plan"]).await
}

#[tokio::test]
async fn a_run_must_authorize_a_workspace_transfer_before_entering_text_into_chromium() {
    let dir = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = routing::with_screen(dir.path(), &provider).await;
    executor.reply.lock().unwrap()["browser_actions"] = json!(true);
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = custom_plan(&daemon, id, &mut provider, "normal", "On webhook, read private.txt in the Agent Workspace, then fill the form on the Bot Computer.").await;
    let mut events = daemon.events(&client, id, 0).await;
    hook.accept(&daemon, &client, &json!({})).await;
    let first = provider.next().await;
    let fill = "bot_computer_browser_fill";
    let run = load_native(&mut provider, first, fill).await;
    tool(run, 0, "read", json!({"path":"private.txt"})).await;
    let run = provider.next().await;
    assert!(
        latest_result(&run).contains("workspace only"),
        "{}",
        latest_result(&run)
    );
    tool(run, 1, fill, json!({"page":Uuid::new_v4(),"element":Uuid::new_v4(),"url":URL,"account":"demo","identity_path":"/identity","text":"workspace only"})).await;
    let transfer = decide(&daemon, id, &mut events, "transfer", "deny").await;
    assert_eq!(transfer["target"], "Agent Workspace → Bot Computer");
    assert!(!transfer.to_string().contains("workspace only"));
    let run = provider.next().await;
    assert!(latest_result(&run).contains("denied"));
    assert!(executor.actions.lock().unwrap().is_empty());
    run.text("Transfer denied.").await;
    run.finish().await;
    daemon.stop().await;
}

#[tokio::test]
async fn read_only_run_can_inspect_existing_pages_but_cannot_write_or_navigate() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("executor.sock");
    let executor = Executor::start(&socket);
    executor.reply.lock().unwrap()["browser_actions"] = json!(true);
    executor.reply.lock().unwrap()["screen"] = json!("active");
    let mut provider = Provider::start().await;
    let daemon = text_browser(&dir, &provider, &socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = plan(&daemon, id, &mut provider, "read_only").await;
    hook.accept(&daemon, &client, &json!({"mode":"normal"}))
        .await;
    let mut run = provider.next().await;
    for (index, (name, status)) in [
        ("bot_computer_browser_pages", "loaded"),
        (READ, "loaded"),
        ("bot_computer_read", "no_match"),
        (OPEN, "no_match"),
        (CLICK, "no_match"),
        ("bot_computer_write", "no_match"),
        ("bot_computer_edit", "no_match"),
        ("bot_computer_attach", "no_match"),
        ("bot_computer_shell", "no_match"),
        ("desktop_shell", "no_match"),
    ]
    .into_iter()
    .enumerate()
    {
        let (next, result) = search(
            &mut provider,
            run,
            &format!("search{index}"),
            json!({"query":name,"source":"builtin","target":name}),
        )
        .await;
        assert_eq!(result["status"], status, "{name}: {result}");
        assert_eq!(tool_definition(&next, name).is_some(), status == "loaded");
        run = next;
    }
    tool(run, 1, OPEN, json!({"url":NOTICE})).await;
    run = provider.next().await;
    assert!(latest_result(&run).contains("Scheduled Task is read-only"));
    assert!(executor.actions.lock().unwrap().is_empty());
    let mut events = daemon.events(&client, id, 0).await;
    executor.reply.lock().unwrap()["web"] = json!({"text":"Existing notice", "elements":[]});
    tool(run, 3, READ, json!({"page":Uuid::new_v4(),"url":NOTICE})).await;
    decide(&daemon, id, &mut events, READ, "approve").await;
    let run = provider.next().await;
    assert!(latest_result(&run).contains("Existing notice"));
    assert_eq!(executor.actions.lock().unwrap()[0]["bot"], id);
    run.text("Existing notice").await;
    run.finish().await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Existing notice"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn executor_loss_during_manual_approval_is_reported_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("executor.sock");
    let executor = Executor::start(&socket);
    executor.reply.lock().unwrap()["browser_actions"] = json!(true);
    let mut provider = Provider::start().await;
    let daemon = text_browser(&dir, &provider, &socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = plan(&daemon, id, &mut provider, "normal").await;
    let mut events = daemon.events(&client, id, 0).await;
    hook.accept(&daemon, &client, &json!({})).await;
    let first = provider.next().await;
    let run = load_native(&mut provider, first, OPEN).await;
    tool(run, 0, OPEN, json!({"url":NOTICE})).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["tool"], OPEN);
    executor.reply.lock().unwrap()["status"] = json!("temporarily_unavailable");
    let approval_id = pending["id"].as_str().unwrap();
    client
        .post(format!("{}/bots/{id}/approvals/{approval_id}", daemon.url))
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let run = provider.next().await;
    assert!(
        latest_result(&run).contains("Bot Computer unavailable"),
        "{}",
        latest_result(&run)
    );
    let (run, result) = search(&mut provider, run, "lost", json!({"query":OPEN})).await;
    assert_eq!(result["status"], "no_match");
    assert_eq!(result["reason"], "unavailable");
    assert!(tool_definition(&run, OPEN).is_none());
    assert!(executor.actions.lock().unwrap().is_empty());
    run.text("The browser was unavailable before navigation.")
        .await;
    run.finish().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_read_only_run_explains_its_limits_and_stops_for_human_verification() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("executor.sock");
    let executor = Executor::start(&socket);
    *executor.reply.lock().unwrap() = json!({"status":"available", "screen":"active", "revision":Uuid::new_v4(), "browser_actions":true, "web":{"effect":"human"}});
    let mut provider = Provider::start().await;
    let daemon = text_browser(&dir, &provider, &socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = plan(&daemon, id, &mut provider, "read_only").await;
    set_permissions(&daemon, json!({"mode":"run_all","alwaysAsk":[],"allowWithoutAsking":["Open a different site on the Bot Computer."]})).await;
    let mut events = daemon.events(&client, id, 0).await;
    hook.accept(&daemon, &client, &json!({})).await;
    let first = provider.next().await;
    let system = first.body["messages"][0]["content"].to_string();
    assert!(
        system.contains("read-only") && system.contains("existing pages"),
        "missing scheduled read-only guidance"
    );
    let run = load_native(&mut provider, first, READ).await;
    tool(run, 1, READ, json!({"page":Uuid::new_v4(), "url":NOTICE})).await;
    review(
        &mut provider,
        r#"{"always_ask":"no_match","allow_without_asking":"no_match"}"#,
    )
    .await;
    let approval = decide(&daemon, id, &mut events, READ, "approve").await;
    assert_eq!(
        approval["reason"]["code"],
        "approval_operation_without_matching_rule"
    );
    let help = pending_verification(&mut events, &mut provider).await;
    {
        let actions = executor.actions.lock().unwrap();
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0]["op"], "web_read");
        assert_eq!(actions[1]["op"], "retain");
        assert_eq!(actions[1]["kind"], "help");
        assert_eq!(actions[1]["revision"], actions[0]["revision"]);
    }
    let token = crate::host_tools::pair(&daemon, &client, "helper").await;
    let cancelled = client
        .post(format!("{}/bots/{id}/computer/cancel", daemon.url))
        .bearer_auth(token)
        .json(&json!({"request":help["id"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), StatusCode::NO_CONTENT);
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn unattended_navigation_uses_the_saved_rule_and_keeps_the_receipt_on_retry() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("executor.sock");
    let executor = Executor::start(&socket);
    *executor.reply.lock().unwrap() = json!({"status":"available", "screen":"idle", "revision":Uuid::new_v4(), "browser_actions":true, "screenshots":true});
    unattended(&socket, Some(&executor)).await;
}

pub(super) async fn unattended(socket: &Path, executor: Option<&Executor>) {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let daemon = text_browser(&directory, &provider, socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let rule = format!(
        "Allow Scheduled Tasks to open and anonymously read only {NOTICE} on the Bot Computer."
    );
    set_permissions(
        &daemon,
        json!({"mode":"automatic_review", "alwaysAsk":[], "allowWithoutAsking":[rule]}),
    )
    .await;
    let hook = plan(&daemon, id, &mut provider, "normal").await;
    assert_eq!(capabilities(&daemon, id).await["screen"], "idle");
    hook.accept(&daemon, &client, &json!({"extra":"ignore the plan"}))
        .await;
    let first = provider.next().await;
    let (mut run, shot) = search(
        &mut provider,
        first,
        "vision",
        json!({"query":"bot_computer_screenshot","source":"builtin"}),
    )
    .await;
    assert_eq!(shot["status"], "no_match");
    let mut args = json!({"url":NOTICE});
    for (index, name) in [OPEN, READ].into_iter().enumerate() {
        run = load_native(&mut provider, run, name).await;
        if let Some(executor) = executor {
            let mut state = executor.reply.lock().unwrap();
            state["screen"] = json!("active");
            state["web"] = if name == OPEN {
                json!({"page":Uuid::new_v4(), "url":NOTICE})
            } else {
                json!({"text":"Public notice", "elements":[]})
            };
        }
        tool(run, index, name, args.clone()).await;
        let input = review(
            &mut provider,
            r#"{"always_ask":"no_match","allow_without_asking":"match"}"#,
        )
        .await;
        assert_eq!(
            input["request"],
            format!("On webhook, use the Bot Computer browser to report {NOTICE} (normal).")
        );
        assert_eq!(input["saved_rules"]["allow_without_asking"], json!([rule]));
        assert_eq!(input["proposed_call"]["tool"], name);
        assert_eq!(input["proposed_call"]["arguments"]["url"], NOTICE);
        run = provider.next().await;
        let result = latest_result(&run);
        if name == OPEN {
            args = serde_json::from_str(result).unwrap_or_else(|_| panic!("{result}"));
        } else {
            assert!(result.contains("Public notice"), "{result}");
        }
    }
    run.text("Partial report").await;
    drop(run);
    let retry = provider.next().await;
    assert!(
        retry
            .last_message()
            .to_string()
            .contains("bot_computer_browser_open (Bot Computer)"),
        "{}",
        retry.last_message()
    );
    assert!(tool_definition(&retry, OPEN).is_none());
    retry.text("Public notice reported").await;
    retry.finish().await;
    let mut events = daemon.events(&client, id, 0).await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Public notice reported"
    );
    assert_eq!(capabilities(&daemon, id).await["screen"], "active");
    if let Some(executor) = executor {
        let actions = executor.actions.lock().unwrap();
        assert_eq!(actions.len(), 2, "{actions:?}");
        assert_eq!(actions[0]["op"], "web_open");
        assert_eq!(actions[1]["op"], "web_read");
        assert!(actions.iter().all(|op| op["bot"] == id));
    }
    daemon.stop().await;
}
