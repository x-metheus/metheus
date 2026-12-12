use super::*;
use crate::{chat_reply, host_tools::approval, tool_discovery_search::load_native};

const READ: &str = "bot_computer_browser_read";
const CLICK: &str = "bot_computer_browser_click";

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
