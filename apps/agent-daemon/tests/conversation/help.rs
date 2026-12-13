use super::super::{chat_reply, timeline_items, tool_discovery_search::load_native};
use super::{
    Control, DEADLINE, Daemon, Executor, Provider, ReplyStream, StatusCode, Value, bot_id,
    http_client, json, observe, pair, start, timeout,
};

const HELP: &str = "bot_computer_request_help";
const REASON: &str = "Please complete the visual verification in the supplier window.";

async fn verification(
    daemon: &Daemon,
    provider: &mut Provider,
    executor: &mut Executor,
    bot: &str,
) -> (ReplyStream, Value) {
    let mut events = daemon.events(&http_client(), bot, 0).await;
    let stream = observe(daemon, provider, bot).await;
    executor
        .expect(bot, "windows")
        .await
        .windows("Supplier — visual verification required")
        .await;
    let call = provider.next().await;
    assert!(
        call.last_message()
            .to_string()
            .contains("visual verification required")
    );
    let call = load_native(provider, call, HELP).await;
    call.tools(&[("help", HELP, json!({"reason": REASON}))])
        .await;
    (stream, pending(&mut events).await)
}

async fn pending(events: &mut ReplyStream) -> Value {
    loop {
        let item = events.until("item").await;
        if item["kind"] == "computer_help" {
            assert_eq!(
                item["help"]["reason"],
                json!({"kind":"request","text":REASON})
            );
            assert_eq!(item["help"]["status"], "pending");
            return item["help"]["id"].clone();
        }
    }
}

fn help_position(snapshot: &Value, request: &Value, status: &str) -> i64 {
    let mut items = timeline_items(snapshot)
        .iter()
        .filter(|item| item["kind"] == "computer_help" && item["help"]["id"] == *request);
    let item = items
        .next()
        .expect("Computer Help Request is on the Timeline");
    assert!(items.next().is_none(), "duplicate Computer Help Request");
    assert_eq!(item["help"]["status"], status);
    assert_eq!(item["settled"], status != "pending");
    crate::timeline_position(item)
}

async fn assist(control: &Control, request: &Value) -> StatusCode {
    http_client()
        .post(&control.url)
        .bearer_auth(&control.token)
        .json(&json!({
            "connection":control.state["connection"], "revision":control.state["revision"],
            "action":"assist", "request":request
        }))
        .send()
        .await
        .unwrap()
        .status()
}

async fn controller_view(daemon: &Daemon, bot: &str, control: &Control) -> reqwest::Upgraded {
    let url = format!(
        "{}/bots/{bot}/computer/watch?connection={}&revision={}",
        daemon.url,
        control.state["connection"].as_str().unwrap(),
        control.state["revision"].as_str().unwrap()
    );
    super::upgrade(&http_client(), &url, &control.token).await
}

pub(crate) async fn complete_linux_verification(daemon: &Daemon, bot: &str, request: &Value) {
    let token = pair(daemon, &http_client(), "helper").await;
    super::browser_control::wait_for_form(daemon, bot, &token).await;
    let mut control = Control::subscribe(daemon, bot, &token, "controller").await;
    assert_eq!(control.state["status"], "running");
    assert_eq!(assist(&control, request).await, StatusCode::ACCEPTED);
    control.expect("stopping").await;
    control.expect("controlled").await;
    let mut view = controller_view(daemon, bot, &control).await;
    super::expect_bytes(&mut view, b"RFB 003.008\n").await;
    // Opening a tab focuses the address bar. Click the verification field
    // covering the middle of the screen, just as a viewer must do.
    for pressed in [true, false] {
        let response = http_client().post(&control.url).bearer_auth(&control.token)
            .json(&json!({
                "connection": control.state["connection"], "revision": control.state["revision"],
                "action":"event", "event":{"kind":"button", "button":1, "x":640, "y":400, "pressed":pressed}
            })).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(control.change("input").await, StatusCode::NO_CONTENT);
    assert_eq!(control.change("handback").await, StatusCode::ACCEPTED);
    control.expect("handing_back").await;
    control.expect("running").await;
}

#[tokio::test]
async fn text_only_verification_needs_an_explicit_stop_grant_and_handback() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let mut command = Daemon::command(
        &dir.path().join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    );
    command
        .env("METHEUS_AGENT_MODEL", "gpt-4-0125-preview")
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY)
        .env(
            "METHEUS_BOT_SCREEN_EXECUTOR",
            dir.path().join("executor.sock"),
        );
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let bot = bot_id(&a);
    let token = pair(&daemon, &client, "helper").await;
    let mut events = daemon.events(&client, bot, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot, "Verify the visual prompt on the Bot Screen.")
            .await,
    );
    let first = provider.next().await;
    let (call, result) = crate::scheduled_tasks::discovery::search(
        &mut provider,
        first,
        "shot",
        json!({"query":"bot_computer_screenshot","source":"builtin"}),
    )
    .await;
    assert_eq!(result["status"], "no_match");
    let call = load_native(&mut provider, call, HELP).await;
    call.tools(&[("help", HELP, json!({"reason": REASON}))])
        .await;
    let request = pending(&mut events).await;
    let mut control = Control::subscribe(&daemon, bot, &token, "controller").await;
    assert_eq!(control.state["status"], "running");
    assert_eq!(assist(&control, &request).await, StatusCode::ACCEPTED);
    control.expect("stopping").await;
    assert_eq!(control.change("input").await, StatusCode::CONFLICT);
    executor.expect(bot, "stop").await.stopped().await;
    control.expect("controlled").await;
    assert_eq!(control.state["controller"], true);
    let mut view = controller_view(&daemon, bot, &control).await;
    let super::Request(retain, mut socket, _) = executor.expect(bot, "retain").await;
    let mut display = super::attach_display(dir.path(), &retain, &mut socket).await;
    let private = "private display data";
    tokio::io::AsyncWriteExt::write_all(&mut display, private.as_bytes())
        .await
        .unwrap();
    super::expect_bytes(&mut view, private.as_bytes()).await;
    let (status, text) = tokio::join!(control.change("input"), async {
        executor.expect(bot, "input").await.deliver().await
    });
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(text.as_deref(), Some("synthetic"));
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::CONFLICT
    );
    assert!(provider.calls.try_recv().is_err());
    control.handback(&mut executor, bot).await;
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("handback"));
    assert!(!call.body.to_string().contains(private));
    assert_eq!(assist(&control, &request).await, StatusCode::CONFLICT);
    chat_reply(call, &mut stream, "I will check what changed.").await;
    assert!(
        timeline_items(&daemon.snapshot(&client, bot).await)
            .iter()
            .any(|item| item["help"]["id"] == request && item["help"]["status"] == "handed_back")
    );
    daemon.stop().await;
}

async fn cancel(daemon: &Daemon, bot: &str, token: &str, request: &Value) -> StatusCode {
    http_client()
        .post(format!("{}/bots/{bot}/computer/cancel", daemon.url))
        .bearer_auth(token)
        .json(&json!({"request":request}))
        .send()
        .await
        .unwrap()
        .status()
}

fn reject_help_updates(dir: &std::path::Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(dir.join("conversation/.metheus/metheus.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_help BEFORE UPDATE ON conversation_timeline
         WHEN OLD.kind = 'computer_help' BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
    )
    .unwrap();
    db
}

#[tokio::test]
async fn a_failed_cancellation_write_eventually_settles_the_original_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let bot = bot_id(&a);
    let token = pair(&daemon, &client, "helper").await;
    let (mut stream, request) = verification(&daemon, &mut provider, &mut executor, bot).await;
    let mut lease = executor.help_leases.try_recv().unwrap();
    let db = reject_help_updates(dir.path());
    let (one, two) = tokio::join!(
        cancel(&daemon, bot, &token, &request),
        cancel(&daemon, bot, &token, &request)
    );
    db.execute_batch("DROP TRIGGER fail_help").unwrap();
    assert!([one, two].contains(&StatusCode::SERVICE_UNAVAILABLE));
    assert!([one, two].contains(&StatusCode::CONFLICT));
    stream.until("settled").await;
    use tokio::io::AsyncReadExt;
    assert_eq!(
        timeout(DEADLINE, lease.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::CONFLICT
    );
    assert!(
        timeline_items(&daemon.snapshot(&client, bot).await)
            .iter()
            .any(|item| item["help"]["id"] == request
                && item["help"]["status"] == "cancelled"
                && item["settled"] == true)
    );
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn takeover_and_handback_recover_from_failed_help_writes() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let bot = bot_id(&a);
    let token = pair(&daemon, &client, "helper").await;
    let (mut stream, request) = verification(&daemon, &mut provider, &mut executor, bot).await;
    let mut control = Control::open(&daemon, bot, &token).await;
    let db = reject_help_updates(dir.path());
    control.takeover(&mut executor, bot).await;
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::CONFLICT
    );
    db.execute_batch("DROP TRIGGER fail_help").unwrap();
    timeout(DEADLINE, async {
        loop {
            if timeline_items(&daemon.snapshot(&client, bot).await)
                .iter()
                .any(|item| {
                    item["help"]["id"] == request
                        && item["help"]["status"] == "waiting_for_handback"
                })
            {
                break;
            }
        }
    })
    .await
    .expect("the pending item should reflect Takeover");
    assert!(provider.calls.try_recv().is_err());
    let db = reject_help_updates(dir.path());
    control.handback(&mut executor, bot).await;
    let snapshot = daemon.snapshot(&client, bot).await;
    assert!(
        timeline_items(&snapshot)
            .iter()
            .any(|item| item["help"]["status"] == "waiting_for_handback")
    );
    db.execute_batch("DROP TRIGGER fail_help").unwrap();
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("handback"));
    assert!(
        timeline_items(&daemon.snapshot(&client, bot).await)
            .iter()
            .any(|item| item["help"]["id"] == request
                && item["help"]["status"] == "handed_back"
                && item["settled"] == true)
    );
    chat_reply(call, &mut stream, "Checking the result.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn drawer_takeover_also_releases_the_blocked_step_only_after_handback() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let bot = bot_id(&a);
    let token = pair(&daemon, &client, "helper").await;
    let (mut stream, request) = verification(&daemon, &mut provider, &mut executor, bot).await;
    let position = help_position(&daemon.snapshot(&client, bot).await, &request, "pending");
    let mut control = Control::open(&daemon, bot, &token).await;
    control.takeover(&mut executor, bot).await;
    assert!(provider.calls.try_recv().is_err());
    control.handback(&mut executor, bot).await;
    let call = provider.next().await;
    assert_eq!(assist(&control, &request).await, StatusCode::CONFLICT);
    assert!(call.last_message().to_string().contains("handback"));
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::CONFLICT
    );
    chat_reply(call, &mut stream, "I will check what changed.").await;
    let snapshot = daemon.snapshot(&client, bot).await;
    assert_eq!(help_position(&snapshot, &request, "handed_back"), position);
    daemon.stop().await;
}

#[tokio::test]
async fn replaced_screens_and_restarted_calls_cannot_use_an_old_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let bot = bot_id(&a);
    let token = pair(&daemon, &client, "helper").await;
    let (_stream, request) = verification(&daemon, &mut provider, &mut executor, bot).await;
    let position = help_position(&daemon.snapshot(&client, bot).await, &request, "pending");
    let control = Control::subscribe(&daemon, bot, &token, "controller").await;
    let _lease = executor.help_leases.try_recv().unwrap();
    for (screen, status) in [
        ("lost", StatusCode::SERVICE_UNAVAILABLE),
        ("active", StatusCode::CONFLICT),
    ] {
        executor.screens.lock().unwrap().insert(
            bot.into(),
            json!({"status":"available","screen":screen,"revision":super::Uuid::new_v4()}),
        );
        assert_eq!(assist(&control, &request).await, status);
        assert_eq!(cancel(&daemon, bot, &token, &request).await, status);
    }
    assert_eq!(
        Control::open(&daemon, bot, &token).await.state["status"],
        "running"
    );
    daemon.stop().await;
    let daemon = start(dir.path(), &provider).await;
    let new = Control::open(&daemon, bot, &token).await;
    assert_eq!(assist(&new, &request).await, StatusCode::CONFLICT);
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        help_position(&daemon.snapshot(&client, bot).await, &request, "stale"),
        position
    );
    assert!(provider.calls.try_recv().is_err());
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn a_subagent_waiting_for_help_leaves_the_same_bots_other_window_available() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let bot = bot_id(&a);
    let token = pair(&daemon, &client, "helper").await;
    let mut events = daemon.events(&client, bot, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                bot,
                "Delegate supplier verification on the Bot Computer.",
            )
            .await,
    );
    let prompt = "Check the supplier verification on the Bot Computer";
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description":"Check supplier","prompt":prompt}),
        )])
        .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    chat_reply(root, &mut stream, "Checking the supplier.").await;
    let child = load_native(&mut provider, child, HELP).await;
    child
        .tools(&[("help", HELP, json!({"reason":REASON}))])
        .await;
    let request = pending(&mut events).await;
    let mut other = observe(&daemon, &mut provider, bot).await;
    executor
        .expect(bot, "windows")
        .await
        .windows("Other window")
        .await;
    let result = provider.next().await;
    assert!(result.last_message().to_string().contains("Other window"));
    chat_reply(result, &mut other, "Other window.").await;
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::NO_CONTENT
    );
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn cancellation_ends_only_the_blocked_work_without_opening_or_retrying() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let b = daemon.create(&client).await;
    let bot = bot_id(&a);
    let token = pair(&daemon, &client, "helper").await;
    let (mut stream, request) = verification(&daemon, &mut provider, &mut executor, bot).await;
    let mut lease = executor
        .help_leases
        .try_recv()
        .expect("pending assistance must retain the active screen");
    assert_eq!(
        lease.try_read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let control = Control::open(&daemon, bot, &token).await;
    assert_eq!(control.state["status"], "running");
    assert_eq!(
        cancel(&daemon, bot_id(&b), &token, &request).await,
        StatusCode::CONFLICT
    );
    let mut independent = observe(&daemon, &mut provider, bot_id(&b)).await;
    executor
        .expect(bot_id(&b), "windows")
        .await
        .windows("Unaffected")
        .await;
    chat_reply(provider.next().await, &mut independent, "Unaffected.").await;
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::NO_CONTENT
    );
    stream.until("settled").await;
    use tokio::io::AsyncReadExt;
    assert_eq!(
        timeout(DEADLINE, lease.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::CONFLICT
    );
    daemon.stop().await;
    let daemon = start(dir.path(), &provider).await;
    let snapshot = daemon.snapshot(&client, bot).await;
    let message = timeline_items(&snapshot)
        .iter()
        .find(|item| item["message"]["role"] == "user")
        .unwrap();
    assert_eq!(
        daemon
            .retry_work(&client, bot, message["message"]["id"].as_i64().unwrap())
            .await,
        StatusCode::CONFLICT
    );
    assert!(
        timeline_items(&snapshot)
            .iter()
            .any(|item| item["help"]["id"] == request && item["help"]["status"] == "cancelled")
    );
    assert_eq!(
        cancel(&daemon, bot, &token, &request).await,
        StatusCode::CONFLICT
    );
    let mut next = ReplyStream::new(daemon.send(&client, bot, "What's next?").await);
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("What's next?"));
    chat_reply(call, &mut next, "Ready.").await;
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}
