use super::*;
use crate::{chat_reply, host_tools::approval, tool_discovery_search::load_native};

const READ: &str = "bot_computer_browser_read";
const CLICK: &str = "bot_computer_browser_click";

async fn pending(events: &mut ReplyStream) -> Value {
    loop {
        let event = approval(events).await;
        if event["status"] == "pending" {
            return event;
        }
    }
}

async fn decide(daemon: &Daemon, bot: &str, request: &Value, decision: &str) {
    http_client()
        .post(format!(
            "{}/bots/{bot}/approvals/{}",
            daemon.url,
            request["id"].as_str().unwrap()
        ))
        .json(&json!({"decision":decision}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
}

#[tokio::test]
async fn handback_protects_completed_uploads_even_with_new_handles_in_the_same_turn() {
    const UPLOAD: &str = "bot_computer_browser_upload";
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                id,
                "Upload projects/demo/bill.txt once in my Bot Computer browser.",
            )
            .await,
    );
    let args = || json!({"page":Uuid::new_v4(),"url":"https://supplier.test/form", "account":"demo","identity_path":"/account", "element":Uuid::new_v4(), "path":"projects/demo/bill.txt"});
    let call = provider.next().await;
    load_native(&mut provider, call, UPLOAD)
        .await
        .tools(&[("upload", UPLOAD, args())])
        .await;
    decide(&daemon, id, &pending(&mut events).await, "approve").await;
    let upload = executor.expect(id, "web_upload").await;
    let revision = upload.0["revision"].clone();
    upload.reply(json!({"status":"available","revision":revision,"screen":"active","browser_actions":true,"web":{"effect":"verified"}})).await;
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("verified"));
    session.takeover(&mut executor, id).await;
    session.handback(&mut executor, id).await;
    call.tools(&[("stale", UPLOAD, args())]).await;
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("interrupted"));
    assert!(call.body.to_string().contains("completed before Takeover"));
    assert!(!call.chat_messages().iter().any(|message| {
        message["role"] == "tool"
            && message["content"]
                .as_str()
                .is_some_and(|text| text.contains("verified"))
    }));
    load_native(&mut provider, call, UPLOAD)
        .await
        .tools(&[("again", UPLOAD, args())])
        .await;
    let repeat = pending(&mut events).await;
    assert_eq!(repeat["outcomeUnknown"], true, "{repeat}");
    decide(&daemon, id, &repeat, "deny").await;
    chat_reply(
        provider.next().await,
        &mut stream,
        "The upload was already completed.",
    )
    .await;
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn takeover_drops_late_browser_reads_and_fences_pending_and_dispatched_clicks() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                id,
                "Check the form in my Bot Computer browser and submit once.",
            )
            .await,
    );
    let mut call = provider.next().await;
    for (step, name) in [("read", READ), ("pending", CLICK), ("sent", CLICK)] {
        let mut args = json!({"page":Uuid::new_v4(),"url":"https://supplier.test/form", "account":"demo","identity_path":"/account"});
        if name == CLICK {
            args["element"] = json!(Uuid::new_v4());
        }
        call = load_native(&mut provider, call, name).await;
        call.tools(&[(step, name, args)]).await;
        let pending = loop {
            let event = approval(&mut events).await;
            if event["status"] == "pending" {
                break event;
            }
        };
        let decision = client
            .post(format!(
                "{}/bots/{id}/approvals/{}",
                daemon.url,
                pending["id"].as_str().unwrap()
            ))
            .json(&json!({"decision":"approve"}));
        if step == "pending" {
            session.takeover(&mut executor, id).await;
            assert_eq!(approval(&mut events).await["status"], "stale");
            assert_eq!(
                decision.send().await.unwrap().status(),
                StatusCode::CONFLICT
            );
        } else {
            decision.send().await.unwrap().error_for_status().unwrap();
            let request = executor
                .expect(
                    id,
                    if name == CLICK {
                        "web_click"
                    } else {
                        "web_read"
                    },
                )
                .await;
            let revision = request.0["revision"].clone();
            session.takeover(&mut executor, id).await;
            let web = if name == CLICK {
                json!({"effect":"uncertain"})
            } else {
                json!({"text":"private late statement","elements":[]})
            };
            request.reply(json!({"status":"available","revision":revision,"screen":"active","browser_actions":true,"web":web})).await;
        }
        session.handback(&mut executor, id).await;
        call = provider.next().await;
        assert!(!call.body.to_string().contains("private late statement"));
        let result = call.last_message().to_string();
        assert!(result.contains("interrupted"), "{result}");
        if step == "sent" {
            assert!(result.contains("ask before repeating"), "{result}");
        }
    }
    chat_reply(
        call,
        &mut stream,
        "Please verify whether the form was submitted.",
    )
    .await;
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}
