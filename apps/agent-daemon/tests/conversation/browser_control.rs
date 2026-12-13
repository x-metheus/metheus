use super::*;
use crate::{chat_reply, host_tools::approval, tool_discovery_search::load_native};

const READ: &str = "bot_computer_browser_read";
const CLICK: &str = "bot_computer_browser_click";

pub(super) async fn pending(events: &mut ReplyStream) -> Value {
    loop {
        let event = approval(events).await;
        if event["status"] == "pending" {
            return event;
        }
    }
}

pub(super) async fn decide(daemon: &Daemon, bot: &str, request: &Value, decision: &str) {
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

// Structured reads can finish before Chromium owns a visible window. Wait for
// the fixture's blue field in the paired preview before taking control.
pub(super) async fn wait_for_form(daemon: &Daemon, id: &str, token: &str) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let client = http_client();
    timeout(DEADLINE, async {
        loop {
            let preview: Value = client
                .get(format!("{}/bots/{id}/computer/thumbnail", daemon.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let jpeg = STANDARD.decode(preview["jpeg"].as_str().unwrap()).unwrap();
            let image = image::load_from_memory(&jpeg).unwrap().to_rgb8();
            let [red, green, blue] = image.get_pixel(80, 100).0;
            if red < 40 && (100..140).contains(&green) && (150..190).contains(&blue) {
                break;
            }
        }
    })
    .await
    .expect("the synthetic form is visible");
}

#[tokio::test]
#[ignore = "run test_browser_actions.py FIXTURE --handback on the offline Chromium fixture"]
async fn linux_counted_handback() {
    use crate::host_tools::latest_result;
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(
        std::env::var_os("METHEUS_TEST_BROWSER_EXECUTOR").unwrap(),
        dir.path().join("executor.sock"),
    )
    .unwrap();
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut events = daemon.events(&client, id, 0).await;
    let open = "bot_computer_browser_open";
    let pages = "bot_computer_browser_pages";
    for outcome in ["accepted", "rejected", "unknown"] {
        let url = format!("http://127.0.0.1:8703/order/{outcome}");
        let mut stream = ReplyStream::new(
            daemon
                .send(
                    &client,
                    id,
                    &format!(
                        "Submit {url} once in my Bot Computer browser for demo. Verify the receipt."
                    ),
                )
                .await,
        );
        let mut call = provider.next().await;
        let mut document = json!({"url":url,"account":"demo","identity_path":"/identity"});
        for name in [open, READ, CLICK] {
            if name == CLICK && outcome == "accepted" {
                break;
            }
            let args = if name == open {
                json!({"url":url})
            } else {
                document.clone()
            };
            load_native(&mut provider, call, name)
                .await
                .tools(&[(name, name, args)])
                .await;
            let event = pending(&mut events).await;
            assert_eq!(event["tool"], name);
            decide(&daemon, id, &event, "approve").await;
            call = provider.next().await;
            let result = latest_result(&call);
            if name == CLICK {
                assert!(result.contains("uncertain"), "{result}");
            } else {
                let output: Value =
                    serde_json::from_str(result).unwrap_or_else(|_| panic!("{result}"));
                if name == open {
                    document["page"] = output["page"].clone();
                } else {
                    document["element"] = output["elements"][0]["element"].clone();
                }
            }
        }
        if outcome == "accepted" {
            wait_for_form(&daemon, id, &token).await;
        }
        let mut control = Control::open(&daemon, id, &token).await;
        assert_eq!(control.change("takeover").await, StatusCode::ACCEPTED);
        control.expect("stopping").await;
        control.expect("controlled").await;
        if outcome == "accepted" {
            // The person completes the step before the Bot ever clicks.
            for pressed in [true, false] {
                let response = client.post(&control.url).bearer_auth(&token).json(&json!({
                    "connection":control.state["connection"],"revision":control.state["revision"],
                    "action":"event","event":{"kind":"button","button":1,"x":640,"y":400,"pressed":pressed}
                })).send().await.unwrap();
                assert_eq!(response.status(), StatusCode::NO_CONTENT);
            }
        }
        assert_eq!(control.change("handback").await, StatusCode::ACCEPTED);
        control.expect("handing_back").await;
        control.expect("running").await;
        let old = document["page"].clone();
        document.as_object_mut().unwrap().remove("element");
        if outcome == "accepted" {
            call.tools(&[("old", READ, document.clone())]).await;
            call = provider.next().await;
            assert!(latest_result(&call).contains("interrupted"));
        }
        load_native(&mut provider, call, pages)
            .await
            .tools(&[("inventory", pages, json!({}))])
            .await;
        decide(&daemon, id, &pending(&mut events).await, "approve").await;
        call = provider.next().await;
        let inventory: Value = serde_json::from_str(latest_result(&call)).unwrap();
        let current = inventory["pages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|page| page["url"] == url)
            .unwrap();
        assert_ne!(current["page"], old);
        document["page"] = current["page"].clone();
        load_native(&mut provider, call, READ)
            .await
            .tools(&[("receipt", READ, document.clone())])
            .await;
        let check = pending(&mut events).await;
        assert_eq!(check["tool"], READ);
        decide(&daemon, id, &check, "approve").await;
        call = provider.next().await;
        let result = latest_result(&call);
        assert!(result.contains(outcome), "{outcome}: {result}");
        if outcome == "unknown" {
            let receipt: Value = serde_json::from_str(result).unwrap();
            document["element"] = receipt["elements"][0]["element"].clone();
            load_native(&mut provider, call, CLICK)
                .await
                .tools(&[("retry", CLICK, document.clone())])
                .await;
            call = provider.next().await;
            assert!(latest_result(&call).contains("may have taken effect"));
            load_native(&mut provider, call, CLICK)
                .await
                .tools(&[("confirm", CLICK, document)])
                .await;
            let repeat = pending(&mut events).await;
            assert_eq!(repeat["outcomeUnknown"], true);
            decide(&daemon, id, &repeat, "deny").await;
            call = provider.next().await;
            assert!(latest_result(&call).contains("denied"));
        }
        chat_reply(
            call,
            &mut stream,
            &format!("Receipt: {outcome}. No repeat."),
        )
        .await;
    }
    daemon.stop().await;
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
    let call = tokio::select! {
        _ = pending(&mut events) => panic!("a fresh inspection is required before asking to repeat an upload"),
        call = provider.next() => call,
    };
    assert!(call.last_message().to_string().contains("Inspect"));
    let mut document = args();
    document.as_object_mut().unwrap().remove("path");
    document.as_object_mut().unwrap().remove("element");
    load_native(&mut provider, call, READ)
        .await
        .tools(&[("inspect", READ, document.clone())])
        .await;
    let check = pending(&mut events).await;
    assert_eq!(check["tool"], READ);
    decide(&daemon, id, &check, "approve").await;
    let read = executor.expect(id, "web_read").await;
    let revision = read.0["revision"].clone();
    let element = Uuid::new_v4();
    read.reply(json!({"status":"available","revision":revision,"screen":"active","browser_actions":true,"web":{"text":"Invoice already received","elements":[{"kind":"file","label":"Invoice","element":element}]}})).await;
    let call = provider.next().await;
    assert!(
        call.last_message()
            .to_string()
            .contains("Invoice already received")
    );
    document["element"] = json!(element);
    document["path"] = json!("projects/demo/bill.txt");
    let mut call = call;
    for (field, changed) in [("url", "https://other.test/form"), ("account", "other")] {
        let mut wrong = document.clone();
        wrong[field] = json!(changed);
        call.tools(&[(field, UPLOAD, wrong)]).await;
        call = tokio::select! {
            _ = pending(&mut events) => panic!("an observation for demo cannot authorize another {field}"),
            response = provider.next() => response,
        };
        assert!(call.last_message().to_string().contains("Inspect"));
    }
    call.tools(&[("repeat", UPLOAD, document)]).await;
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
async fn live_turn_must_inspect_before_its_first_action_after_takeover() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let other = daemon.create(&client).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let mut events = daemon.events(&client, id, 0).await;
    let request = "Submit the order once on my Bot Computer.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, request).await);
    let call = provider.next().await;
    let mut other_stream = ReplyStream::new(daemon.send(&client, bot_id(&other), request).await);
    let other_call = provider.next().await;
    session.takeover(&mut executor, id).await;
    session.handback(&mut executor, id).await;
    let args = json!({"page":Uuid::new_v4(),"url":"https://supplier.test/form", "account":"demo","identity_path":"/account", "element":Uuid::new_v4()});
    load_native(&mut provider, call, CLICK)
        .await
        .tools(&[("first", CLICK, args.clone())])
        .await;
    let call = tokio::select! {
        _ = pending(&mut events) => panic!("the interrupted Turn must inspect before approval"),
        response = provider.next() => response,
    };
    assert!(call.last_message().to_string().contains("Inspect"));
    chat_reply(call, &mut stream, "Check the order before continuing.").await;

    // Neither a different Bot's live Turn nor a new Turn inherits this interruption.
    let mut other_events = daemon.events(&client, bot_id(&other), 0).await;
    let mut fresh = ReplyStream::new(daemon.send(&client, id, request).await);
    let fresh_call = provider.next().await;
    for (bot, call, events, stream) in [
        (
            bot_id(&other),
            other_call,
            &mut other_events,
            &mut other_stream,
        ),
        (id, fresh_call, &mut events, &mut fresh),
    ] {
        load_native(&mut provider, call, CLICK)
            .await
            .tools(&[("new", CLICK, args.clone())])
            .await;
        let approval = pending(events).await;
        assert_eq!(approval["tool"], CLICK);
        decide(&daemon, bot, &approval, "deny").await;
        chat_reply(provider.next().await, stream, "No submission.").await;
    }
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn browser_retries_retain_identity_and_never_replay_navigation() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let url = "https://supplier.test/form";
    let inspect =
        json!({"page":Uuid::new_v4(),"url":url,"account":"demo","identity_path":"/account"});
    for (name, op, args) in [
        (READ, "web_read", inspect),
        ("bot_computer_browser_open", "web_open", json!({"url":url})),
    ] {
        let mut stream = ReplyStream::new(
            daemon
                .send(&client, id, "Check the form in my Bot Computer browser.")
                .await,
        );
        let first = provider.next().await;
        load_native(&mut provider, first, name)
            .await
            .tools(&[(op, name, args)])
            .await;
        let approval = pending(&mut events).await;
        assert_eq!(approval["tool"], name);
        decide(&daemon, id, &approval, "approve").await;
        let first = executor.expect(id, op).await;
        let request = first.0.clone();
        drop(first);
        if name == READ {
            let retry = tokio::select! {
                retry = executor.expect(id, op) => retry,
                call = provider.next() => panic!("read not retried: {}", call.last_message()),
            };
            assert_eq!(retry.0, request);
            assert_eq!(retry.0["account"], "demo");
            assert_eq!(retry.0["identity_path"], "/account");
            retry.reply(json!({"status":"available","revision":request["revision"],"screen":"active","browser_actions":true,"web":{"text":"verified fresh page","elements":[]}})).await;
        }
        let call = tokio::select! {
            call = provider.next() => call,
            _ = executor.incoming.recv() => panic!("unexpected retry: {op}"),
        };
        assert_eq!(
            call.last_message()
                .to_string()
                .contains("verified fresh page"),
            name == READ
        );
        chat_reply(call, &mut stream, "Checked.").await;
    }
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
            // A restored tool definition alone cannot make the old form current.
            load_native(&mut provider, call, READ)
                .await
                .tools(&[(&format!("inspect_{step}"), READ, args.clone())])
                .await;
            let inspection = pending(&mut events).await;
            assert_eq!(inspection["tool"], READ);
            decide(&daemon, id, &inspection, "approve").await;
            let read = executor.expect(id, "web_read").await;
            let revision = read.0["revision"].clone();
            let element = Uuid::new_v4();
            read.reply(json!({"status":"available","revision":revision,"screen":"active","browser_actions":true,"web":{"text":"Submit once","elements":[{"kind":"button","label":"Submit","element":element}]}})).await;
            call = provider.next().await;
            assert!(call.last_message().to_string().contains("Submit once"));
            args["element"] = json!(element);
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
