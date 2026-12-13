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
async fn active_controls_retry_a_disconnect_but_stop_at_takeover() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    let name = "bot_computer_controls";
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Inspect controls on the Bot Computer.")
            .await,
    );
    let first = provider.next().await;
    load_native(&mut provider, first, name)
        .await
        .tools(&[("inspect", name, json!({}))])
        .await;
    review(&mut provider, ALLOW).await;
    drop(executor.expect(id, "controls").await);
    let retry = tokio::select! {
        retry = executor.expect(id, "controls") => retry,
        call = provider.next() => panic!("controls not retried: {}", call.last_message()),
    };
    control.takeover(&mut executor, id).await;
    drop(retry);
    assert!(provider.calls.try_recv().is_err());
    control.handback(&mut executor, id).await;
    let call = tokio::select! {
        call = provider.next() => call,
        _ = executor.incoming.recv() => panic!("read crossed the control generation"),
    };
    assert!(call.last_message().to_string().contains("interrupted"));
    chat_reply(call, &mut stream, "I will inspect again.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn fresh_native_handles_cannot_repeat_an_uncertain_click_after_handback_or_restart() {
    use super::browser_control::{decide, pending};
    use crate::host_tools::{latest_result, set_permissions};
    const CONTROLS: &str = "bot_computer_controls";
    const CLICK: &str = "bot_computer_click";
    const MATCH: &str = r#"{"always_ask":"no_match","allow_without_asking":"match"}"#;
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let mut daemon = start(dir.path(), &provider).await;
    let handle = |target: &str| format!("{target}.{}", Uuid::new_v4());
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    set_permissions(
        &daemon,
        json!({"mode":"automatic_review","alwaysAsk":[],"allowWithoutAsking":["Click Submit or Help."]}),
    )
    .await;
    for restart in [false, true] {
        if restart {
            daemon.stop().await;
            daemon = start(dir.path(), &provider).await;
        }
        let cursor = daemon.snapshot(&client, id).await["cursor"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let mut events = daemon.events(&client, id, cursor).await;
        let mut stream = ReplyStream::new(
            daemon
                .send(
                    &client,
                    id,
                    "Inspect the application and click Submit once.",
                )
                .await,
        );
        let first = provider.next().await;
        let mut call = first;
        if !restart {
            let mut session = Control::open(&daemon, id, &token).await;
            for effect in ["stale", "uncertain"] {
                call = load_native(&mut provider, call, CLICK).await;
                call.tools(&[(effect, CLICK, json!({"element":handle("submit")}))])
                    .await;
                review(&mut provider, MATCH).await;
                let click = executor.expect(id, "click").await;
                let revision = click.0["revision"].clone();
                click.reply(json!({"status":"available","revision":revision,"screen":"active","effect":effect})).await;
                call = provider.next().await;
            }
            assert!(latest_result(&call).contains("uncertain"));
            session.takeover(&mut executor, id).await;
            session.handback(&mut executor, id).await;
        }
        let element = handle("submit");
        call = load_native(&mut provider, call, CONTROLS).await;
        call.tools(&[("inspect", CONTROLS, json!({}))]).await;
        review(&mut provider, ALLOW).await;
        let controls = executor.expect(id, "controls").await;
        let revision = controls.0["revision"].clone();
        controls.reply(json!({"status":"available","revision":revision,"screen":"active","controls":[{"name":"Submit","element":element}]})).await;
        let inspected = provider.next().await;
        assert!(latest_result(&inspected).contains(&element));
        let inspected = load_native(&mut provider, inspected, CLICK).await;
        inspected
            .tools(&[("check", CLICK, json!({"element":element}))])
            .await;
        let warning = provider.next().await;
        assert!(
            warning
                .last_message()
                .to_string()
                .contains("may already have taken effect"),
            "ordinary approval was attempted: {}",
            warning.last_message()
        );
        let warning = load_native(&mut provider, warning, CLICK).await;
        warning
            .tools(&[("repeat", CLICK, json!({"element":element}))])
            .await;
        let repeat = tokio::select! {
            event = pending(&mut events) => event,
            _ = provider.next() => panic!("ordinary review cannot authorize an unresolved repeat"),
            _ = executor.incoming.recv() => panic!("repeat reached the executor"),
        };
        assert_eq!(repeat["outcomeUnknown"], true);
        decide(&daemon, id, &repeat, "deny").await;
        let mut call = provider.next().await;
        if restart {
            call = load_native(&mut provider, call, CLICK).await;
            call.tools(&[("other", CLICK, json!({"element":handle("help")}))])
                .await;
            review(&mut provider, MATCH).await;
            let other = executor.expect(id, "click").await;
            other.reply(json!({"status":"available","revision":revision,"screen":"active","effect":"verified"})).await;
            call = provider.next().await;
        }
        chat_reply(call, &mut stream, "No repeat.").await;
        assert!(executor.incoming.try_recv().is_err());
    }
    // One stale handle and one delivered Submit. Help is independent.
    let attempts = executor.submissions.lock().unwrap();
    assert_eq!(attempts.len(), 3);
    assert!(
        attempts[2]["element"]
            .as_str()
            .unwrap()
            .starts_with("help.")
    );
}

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
