use super::*;
use crate::host_tools::{approval, latest_result};

const OPEN: &str = "bot_computer_browser_open";
const READ: &str = "bot_computer_browser_read";
const CLICK: &str = "bot_computer_browser_click";
const URL: &str = "https://supplier.test/report";

async fn decide(daemon: &Daemon, bot: &str, events: &mut ReplyStream, tool: &str, decision: &str) {
    let event = loop {
        let event = approval(events).await;
        if event["status"] == "pending" {
            break event;
        }
    };
    assert_eq!(event["tool"], tool, "{event}");
    let id = event["id"].as_str().unwrap();
    http_client()
        .post(format!("{}/bots/{bot}/approvals/{id}", daemon.url))
        .json(&json!({"decision":decision}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
}

#[tokio::test]
async fn browser_steps_need_separate_approval_and_explain_human_verification() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    let page = Uuid::new_v4();
    let revision = Uuid::new_v4();
    *executor.reply.lock().unwrap() = json!({"status":"available", "screen":"active", "revision":revision,
        "browser_actions":true, "web":{"page":page, "url":URL}});
    let daemon = start(&db, &provider, &socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                id,
                "Open the supplier in the Bot Computer browser and inspect the statement.",
            )
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, OPEN).await;
    call.tools(&[("open", OPEN, json!({"url":URL}))]).await;
    decide(&daemon, id, &mut events, OPEN, "approve").await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains(&page.to_string()));
    let args = json!({"page":page,"url":URL,"account":"demo","identity_path":"/identity"});
    executor.reply.lock().unwrap()["web"] = json!({"effect":"human"});
    let call = load_native(&mut provider, call, READ).await;
    call.tools(&[("inspect", READ, args.clone())]).await;
    decide(&daemon, id, &mut events, READ, "approve").await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Takeover"));
    let mut click = args;
    click["element"] = json!(Uuid::new_v4());
    let call = load_native(&mut provider, call, CLICK).await;
    call.tools(&[("submit", CLICK, click)]).await;
    decide(&daemon, id, &mut events, CLICK, "deny").await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));
    assert_eq!(executor.actions.lock().unwrap().len(), 2);
    assert_eq!(
        executor.actions.lock().unwrap()[0],
        json!({"op":"web_open","url":URL,"bot":id,"revision":revision,"version":1})
    );
    chat_reply(
        call,
        &mut stream,
        "Please take over for verification or cancel.",
    )
    .await;
    daemon.stop().await;
}
