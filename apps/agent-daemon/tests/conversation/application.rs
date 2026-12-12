use super::*;
use crate::{
    chat_reply,
    host_tools::{approval, review},
    tool_discovery_search::load_native,
};

const SCREENSHOT: &str = "bot_computer_screenshot";
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";

#[tokio::test]
async fn only_current_screenshots_reach_an_image_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let url = format!("{}/bots/{id}", daemon.url);
    let mut events = ReplyStream::new(client.get(format!("{url}/events")).send().await.unwrap());
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Show the current Bot Screen twice.")
            .await,
    );
    let first = provider.next().await;
    let mut call = load_native(&mut provider, first, SCREENSHOT).await;
    for attempt in ["first", "late"] {
        call.tools(&[(attempt, SCREENSHOT, json!({}))]).await;
        review(&mut provider, ALLOW).await;
        let approval_id = loop {
            let event = approval(&mut events).await;
            if event["status"] == "pending" {
                break event["id"].as_str().unwrap().to_owned();
            }
        };
        client
            .post(format!("{url}/approvals/{approval_id}"))
            .json(&json!({"decision":"approve"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let capture = executor.expect(id, "screenshot").await;
        let revision = capture.0["revision"].clone();
        if attempt == "late" {
            session.takeover(&mut executor, id).await;
        }
        capture
            .reply(json!({"status":"available", "revision":revision, "screen":"active", "screenshot":PNG}))
            .await;
        if attempt == "late" {
            session.handback(&mut executor, id).await;
        }
        call = provider.next().await;
        assert_eq!(call.body.to_string().contains(PNG), attempt == "first");
    }
    assert!(call.last_message().to_string().contains("interrupted"));
    chat_reply(call, &mut stream, "Rechecking the screen.").await;
    daemon.stop().await;
}
