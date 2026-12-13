#[path = "desktop_tools/credentials.rs"]
mod credentials;

use metheus_protocol::operation::{Operation, WriteArgs};
use metheus_protocol::target_device::{Call, ContentItem, Execution, Ready};
use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::host_tools::{latest_result, start, start_for_model, tool};
use super::tool_discovery_search::{check_recall, external::unavailable, load_native};
use super::{Daemon, Provider, ReplyStream, SETTINGS_TOKEN, bot_id, chat_reply, http_client};

pub(super) async fn pair(daemon: &Daemon, client: &Client, name: &str) -> String {
    let device = pair_exchange(daemon, client, name, None).await;
    assert!(device.get("nativeCredentialEnrolled").is_none());
    device["token"].as_str().unwrap().to_owned()
}

async fn pair_exchange(
    daemon: &Daemon,
    client: &Client,
    name: &str,
    native_digest: Option<&[u8]>,
) -> Value {
    let code: Value = client
        .post(format!("{}/api/pairing/codes", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"name": name}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut input = json!({"code": code["code"]});
    if let Some(digest) = native_digest {
        input["nativeCredentialDigest"] = json!(digest);
    }
    client
        .post(format!("{}/api/pairing/exchange", daemon.url))
        .json(&input)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn discovery_with_host_disabled_tracks_live_paired_targets() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut command = Daemon::command(&db, &provider);
    command
        .arg("--host-tools=false")
        .env("METHEUS_AGENT_MODEL", super::MODEL)
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut desktop = None;
    for online in [false, true] {
        if online {
            let mut peer = ReplyStream::new(
                client
                    .get(format!("{}/api/desktop-tools", daemon.url))
                    .bearer_auth(&sender)
                    .send()
                    .await
                    .unwrap(),
            );
            peer.expect("ready").await;
            desktop = Some(peer);
        }
        let mut stream = ReplyStream::new(
            client
                .post(format!("{}/bots/{id}/messages", daemon.url))
                .bearer_auth(&sender)
                .json(&json!({"text":"Which files can you read?"}))
                .send()
                .await
                .unwrap(),
        );
        let first = provider.next().await;
        let call = unavailable(&mut provider, first, "read").await;
        let call = if online {
            load_native(&mut provider, call, "desktop_read").await
        } else {
            unavailable(&mut provider, call, "desktop_read").await
        };
        chat_reply(call, &mut stream, "Checked available targets.").await;
    }
    drop(desktop);
    daemon.stop().await;
}

#[tokio::test]
async fn invalid_target_edits_never_ask_for_approval_or_block_a_valid_edit() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
    let client = http_client();
    let token = pair(&daemon, &client, "Mac mini").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let mut desktop = ReplyStream::new(
        client
            .get(&url)
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap(),
    );
    let ready: Ready = serde_json::from_value(desktop.expect(Ready::EVENT).await).unwrap();
    let bot = daemon.create(&client).await;
    let mut reply = ReplyStream::new(
        client
            .post(format!("{}/bots/{}/messages", daemon.url, bot_id(&bot)))
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"text":"Edit Documents/report.txt on Mac mini."}))
            .send()
            .await
            .unwrap(),
    );
    let args =
        |edits: Value| json!({"device":"Mac mini", "path":"Documents/report.txt", "edits":edits});
    super::host_tools::set_permissions(&daemon, json!({
        "mode":"automatic_review", "alwaysAsk":[], "allowWithoutAsking":["Edit reports on Mac mini"]
    })).await;
    let mut call = provider.next().await;
    for (id, edits) in [
        (1, json!([])),
        (2, json!([{"old_text":"", "new_text":"note"}])),
        (
            3,
            json!([{"old_text":"old", "new_text":"new"}, {"old_text":"a\r\n", "new_text":"a\n"}]),
        ),
    ] {
        tool(call, id, "desktop_edit", args(edits)).await;
        call = tokio::select! {
            request = desktop.expect("request") => panic!("invalid edit reached approval: {request}"),
            next = provider.next() => next,
        };
        assert!(!latest_result(&call).is_empty());
    }
    tool(
        call,
        4,
        "desktop_edit",
        args(json!([{"old_text":"old", "new_text":"new"}])),
    )
    .await;
    let review = tokio::select! {
        request = desktop.expect("request") => panic!("device dispatch bypassed review: {request}"),
        review = super::host_tools::review(&mut provider, r#"{"always_ask":"no_match","allow_without_asking":"match"}"#) => review,
    };
    assert_eq!(review["proposed_call"]["target"], "Mac mini");
    assert_eq!(review["proposed_call"]["tool"], "edit");
    assert!(!review.to_string().contains("\"old\""));
    assert!(!review.to_string().contains("\"new\""));
    let request: Call = serde_json::from_value(desktop.expect("request").await).unwrap();
    assert!(!request.requires_native_approval());
    let Operation::Edit(edit) = request.operation else {
        panic!("expected an edit")
    };
    assert_eq!(edit.edits[0].old_text, "old");
    assert!(!edit.edits[0].replace_all);
    client
        .post(format!("{url}/{}/{}", ready.session, request.id))
        .bearer_auth(&token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&Execution::Denied {})
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    chat_reply(provider.next().await, &mut reply, "Edit declined.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn an_explicit_device_command_is_reviewed_and_a_permission_change_blocks_release() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    let token = pair(&daemon, &client, "Laptop").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let mut desktop = ReplyStream::new(client.get(&url).bearer_auth(&token).send().await.unwrap());
    let ready: Ready = serde_json::from_value(desktop.expect(Ready::EVENT).await).unwrap();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    super::host_tools::set_permissions(
        &daemon,
        json!({"mode":"automatic_review", "alwaysAsk":[], "allowWithoutAsking":[]}),
    )
    .await;
    let mut reply = ReplyStream::new(
        client
            .post(format!("{}/bots/{id}/messages", daemon.url))
            .bearer_auth(&token)
            .json(&json!({"text":"Run pwd in Documents on Laptop."}))
            .send()
            .await
            .unwrap(),
    );
    tool(
        provider.next().await,
        1,
        "desktop_shell",
        json!({"device":"Laptop","cwd":"Documents","command":"pwd"}),
    )
    .await;
    let review = super::host_tools::review(&mut provider, r#"{"always_ask":"no_match","allow_without_asking":"no_match","request_authorization":"authorized"}"#).await;
    assert_eq!(review["proposed_call"]["arguments"]["command"], "pwd");
    let event = super::host_tools::approval(&mut events).await;
    assert_eq!(event["reason"]["code"], "approval_request_authorized");
    let request: Call = serde_json::from_value(desktop.expect("request").await).unwrap();
    assert!(!request.requires_native_approval());
    super::host_tools::set_permissions(&daemon, json!({"mode":"automatic_review", "alwaysAsk":["Ask about every command"], "allowWithoutAsking":[]})).await;
    let release = client
        .post(format!("{url}/{}/{}/authorize", ready.session, request.id))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert!(!release.status().is_success());
    let call = provider.next().await;
    assert!(
        latest_result(&call).contains("approval"),
        "{}",
        latest_result(&call)
    );
    chat_reply(call, &mut reply, "Permissions changed. No command ran.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn desktop_tools_report_correlated_results_denial_and_disconnect() {
    let directory = tempfile::tempdir().unwrap();
    let mac_files = directory.path().join("mac-documents");
    let windows_files = directory.path().join("windows-documents");
    std::fs::create_dir(&mac_files).unwrap();
    std::fs::create_dir(&windows_files).unwrap();
    std::fs::write(mac_files.join("sample.txt"), "desktop fixture").unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
    let client = http_client();
    let token = pair(&daemon, &client, "Mac mini").await;
    let other = pair(&daemon, &client, "Windows").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let connect = |token: &str| {
        client
            .get(&url)
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
    };
    assert_eq!(
        connect(SETTINGS_TOKEN).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let mut desktop = ReplyStream::new(connect(&token).await.unwrap());
    let ready: Ready = serde_json::from_value(desktop.expect(Ready::EVENT).await).unwrap();
    let session = ready.session;
    let mut sending_desktop = ReplyStream::new(connect(&other).await.unwrap());
    let Ready {
        session: sender_session,
        ..
    } = serde_json::from_value(sending_desktop.expect(Ready::EVENT).await).unwrap();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let send = |text: &str| {
        client
            .post(format!("{}/bots/{bot}/messages", daemon.url))
            .bearer_auth(&other)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"text": text}))
            .send()
    };
    let mut reply = ReplyStream::new(
        send("Write a calibration sample and read sample.txt in Documents on Mac mini.")
            .await
            .unwrap(),
    );
    let first = provider.next().await;
    let first = check_recall(
        &mut provider,
        first,
        &[
            ("en_desktop_read", "Read desktop file", "desktop_read"),
            ("zh_desktop_read", "请读取电脑文件", "desktop_read"),
            ("en_desktop_edit", "Edit desktop file", "desktop_edit"),
            ("zh_desktop_edit", "帮我修改电脑文件", "desktop_edit"),
            ("en_desktop_write", "Write desktop file", "desktop_write"),
            ("zh_desktop_write", "请写入电脑文件", "desktop_write"),
            ("en_desktop_shell", "Run desktop command", "desktop_shell"),
            ("zh_desktop_shell", "请在电脑上执行命令", "desktop_shell"),
        ],
    )
    .await;
    let first = load_native(&mut provider, first, "desktop_write").await;
    tool(
        first,
        1,
        "desktop_write",
        json!({"device":"Mac", "path":"Documents/denied.txt", "content":"calibration\n"}),
    )
    .await;
    let request: Call = serde_json::from_value(desktop.expect("request").await).unwrap();
    assert_eq!(
        request.operation,
        Operation::Write(WriteArgs {
            path: "Documents/denied.txt".into(),
            content: "calibration\n".into(),
        }),
    );
    let id = request.id;
    let result = |token: &str| {
        client
            .post(format!("{url}/{session}/{id}"))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&Execution::Denied {})
            .send()
    };
    assert_eq!(
        result(&other).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        result(&token).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));
    tool(
        call,
        10,
        "write",
        json!({"path":"denied.txt", "content":"must not fall back"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("requested desktop"));
    assert!(!work.join("denied.txt").exists());
    assert!(!mac_files.join("denied.txt").exists());
    assert!(!windows_files.join("denied.txt").exists());

    let call = load_native(&mut provider, call, "desktop_read").await;
    tool(
        call,
        2,
        "desktop_read",
        json!({"device":"mac mini", "path":"Documents/sample.txt"}),
    )
    .await;
    let request = desktop.expect("request").await;
    assert_eq!(request["name"], "read");
    assert_eq!(request["arguments"], json!({"path":"Documents/sample.txt"}));
    let id = request["id"].as_str().unwrap();
    let result_url = format!("{url}/{session}/{id}");
    let result = |token: &str, text: &str| {
        client
            .post(&result_url)
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&Execution::Completed {
                output: ContentItem::Text { text: text.into() }.into(),
            })
            .send()
    };
    let authorize = |token: &str| {
        client
            .post(format!("{result_url}/authorize"))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
    };
    assert_eq!(
        result(&token, "a premature result").await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        authorize(&other).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        authorize(&token).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        authorize(&token).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let fixture_text = std::fs::read_to_string(mac_files.join("sample.txt")).unwrap();
    assert_eq!(
        result(&token, &fixture_text).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        result(&token, &fixture_text).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let call = provider.next().await;
    assert_eq!(
        latest_result(&call),
        "Executed on Mac mini.\ndesktop fixture"
    );
    assert!(
        call.chat_messages()
            .iter()
            .any(|message| message["tool_call_id"] == "call_fixture_2")
    );
    chat_reply(call, &mut reply, "The read on Mac mini completed.").await;
    let mut reply = ReplyStream::new(
        send("Read the protected sample in Documents on Mac mini.")
            .await
            .unwrap(),
    );
    tool(
        provider.next().await,
        3,
        "desktop_read",
        json!({"device":"Mac mini", "path":"Documents/protected.txt"}),
    )
    .await;
    let protected = desktop.expect("request").await;
    let result_url = format!("{url}/{session}/{}", protected["id"].as_str().unwrap());
    assert_eq!(
        client
            .post(format!("{result_url}/authorize"))
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client
            .post(result_url)
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(
                &json!({"status":"refused", "message":"Permission denied by the operating system."})
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Mac mini: Permission denied by the operating system."));
    chat_reply(call, &mut reply, "Mac mini denied filesystem access.").await;
    let text = "Write Documents/sample.txt on Mac mini.";
    let arguments = json!({"device":"Mac mini", "path":"Documents/sample.txt", "content":"must stay on desktop"});
    let mut reply = ReplyStream::new(send(text).await.unwrap());
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "desktop_write").await;
    tool(call, 4, "desktop_write", arguments.clone()).await;
    let request = desktop.expect("request").await;
    let pending = format!("{url}/{session}/{}", request["id"].as_str().unwrap());
    assert_eq!(
        client
            .post(format!("{pending}/authorize"))
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    drop(desktop);
    let call = provider.next().await;
    assert!(latest_result(&call).contains("outcome_unknown"));
    assert!(crate::scheduled_tasks::tool_definition(&call, "desktop_write").is_none());
    let call = unavailable(&mut provider, call, "desktop_write").await;
    let call = unavailable(&mut provider, call, "write").await;
    tool(
        call,
        5,
        "write",
        json!({"path":"sample.txt", "content":"must not fall back"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("requested desktop"));
    assert!(!work.join("sample.txt").exists());
    chat_reply(
        call,
        &mut reply,
        "Mac mini disconnected. The write may have taken effect.",
    )
    .await;

    let mut reply = ReplyStream::new(send(text).await.unwrap());
    tool(
        provider.next().await,
        6,
        "desktop_write",
        json!({
            "device":"Mac mini", "path":"Documents/offline.txt", "content":"offline fixture",
        }),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Mac mini is offline"));
    chat_reply(call, &mut reply, "Mac mini is offline.").await;

    let mut reconnected = ReplyStream::new(connect(&token).await.unwrap());
    let Ready {
        session: new_session,
        ..
    } = serde_json::from_value(reconnected.expect(Ready::EVENT).await).unwrap();
    assert_ne!(new_session, session);
    let mut reply = ReplyStream::new(
        send("Repeat the interrupted write on Mac mini.")
            .await
            .unwrap(),
    );
    tool(provider.next().await, 7, "desktop_write", arguments.clone()).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("outcome_unknown"));
    assert!(latest_result(&call).contains("Verify external state"));
    tool(call, 71, "desktop_write", arguments.clone()).await;
    let denied = reconnected.expect("request").await;
    assert_eq!(denied["outcomeUnknown"], true);
    assert_eq!(
        client
            .post(format!(
                "{url}/{new_session}/{}",
                denied["id"].as_str().unwrap()
            ))
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&Execution::Denied {})
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));

    // Denial preserves the guard and requires a new native decision on another invocation.
    tool(call, 72, "desktop_write", arguments).await;
    let retried = reconnected.expect("request").await;
    assert_eq!(retried["name"], "write");
    assert_eq!(retried["outcomeUnknown"], true);
    assert_ne!(retried["id"], request["id"]);
    assert_ne!(retried["confirmation"], denied["confirmation"]);
    assert_eq!(
        retried["arguments"],
        json!({"path":"Documents/sample.txt", "content":"must stay on desktop"})
    );
    let new_id = retried["id"].as_str().unwrap();
    let result_url = format!("{url}/{new_session}/{new_id}");
    let complete = || {
        client
            .post(&result_url)
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"status":"completed", "output":[{"type":"text", "text":"desktop write fixture"}]}))
            .send()
    };
    assert_eq!(complete().await.unwrap().status(), StatusCode::NOT_FOUND);
    let authorize = |session: Uuid, token: &str, confirmation: Option<&str>| {
        let mut request = client
            .post(format!("{url}/{session}/{new_id}/authorize"))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION);
        if let Some(confirmation) = confirmation {
            request = request.header("x-metheus-native-confirmation", confirmation);
        }
        request.send()
    };
    let confirmation = retried["confirmation"].as_str();
    assert_eq!(
        authorize(new_session, &other, confirmation)
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        authorize(session, &token, confirmation)
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        authorize(new_session, &token, None).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        authorize(new_session, &token, denied["confirmation"].as_str())
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        authorize(new_session, &token, confirmation)
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        authorize(new_session, &token, confirmation)
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    std::fs::write(mac_files.join("sample.txt"), "must stay on desktop").unwrap();
    assert_eq!(complete().await.unwrap().status(), StatusCode::NO_CONTENT);
    let call = provider.next().await;
    assert_eq!(
        latest_result(&call),
        "Executed on Mac mini.\ndesktop write fixture"
    );
    chat_reply(call, &mut reply, "The Mac mini write completed.").await;
    assert!(!work.join("sample.txt").exists());
    assert!(!windows_files.join("sample.txt").exists());
    assert_eq!(
        client
            .delete(format!("{url}/{sender_session}"))
            .bearer_auth(&other)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        sending_desktop.next().await,
        None,
        "no call went to Windows"
    );

    let mut reply = ReplyStream::new(send(text).await.unwrap());
    tool(
        provider.next().await,
        8,
        "desktop_write",
        json!({"device":"Mac mini", "path":"Documents/sample.txt", "content":"must be denied"}),
    )
    .await;
    let pending = reconnected.expect("request").await;
    let revoke = format!("{}/api/devices/paired/{}/revoke", daemon.url, ready.device);
    assert_eq!(
        client
            .post(revoke)
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        client
            .post(format!(
                "{url}/{new_session}/{}/authorize",
                pending["id"].as_str().unwrap()
            ))
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Mac mini disconnected before returning a result"));
    chat_reply(call, &mut reply, "The Mac mini operation was interrupted.").await;
    let replacement = pair(&daemon, &client, "Mac mini").await;
    let mut replacement_desktop = ReplyStream::new(connect(&replacement).await.unwrap());
    let replacement_ready: Ready =
        serde_json::from_value(replacement_desktop.expect(Ready::EVENT).await).unwrap();
    assert_ne!(replacement_ready.device, ready.device);
    assert_eq!(
        std::fs::read_to_string(mac_files.join("sample.txt")).unwrap(),
        "must stay on desktop"
    );
    assert!(!work.join("sample.txt").exists());

    let mut reply = ReplyStream::new(send("Write the host sample.").await.unwrap());
    tool(
        provider.next().await,
        9,
        "write",
        json!({"path":"sample.txt", "content":"host fixture"}),
    )
    .await;
    let call = provider.next().await;
    assert_eq!(
        std::fs::read_to_string(work.join("sample.txt")).unwrap(),
        "host fixture"
    );
    chat_reply(call, &mut reply, "The daemon host write completed.").await;

    daemon.stop().await;
}

#[tokio::test]
async fn desktop_operations_resolve_the_sender_and_ask_for_ambiguous_targets_or_paths() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    let mac = pair(&daemon, &client, "Mac mini").await;
    let windows = pair(&daemon, &client, "Windows").await;
    pair(&daemon, &client, "Mac Studio").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let mut mac_peer = ReplyStream::new(
        client
            .get(format!("{url}?platform=macos"))
            .bearer_auth(&mac)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap(),
    );
    let mac_session = mac_peer.expect("ready").await;
    let mut windows_peer = ReplyStream::new(
        client
            .get(format!("{url}?platform=windows"))
            .bearer_auth(&windows)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap(),
    );
    let windows_session = windows_peer.expect("ready").await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let send = |text: &str| {
        client
            .post(format!("{}/bots/{bot}/messages", daemon.url))
            .bearer_auth(&windows)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"text": text}))
            .send()
    };

    let mut reply = ReplyStream::new(send("Read Documents/report.txt on Mac.").await.unwrap());
    let first = provider.next().await;
    let model_input = first.body.to_string();
    assert!(model_input.contains("macos") && model_input.contains("windows"));
    let first = unavailable(&mut provider, first, "desktop_read").await;
    tool(
        first,
        1,
        "desktop_read",
        json!({"device":"Mac", "path":"Documents/report.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("device name is ambiguous"));
    tool(call, 10, "read", json!({"path":"Documents/report.txt"})).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("requested desktop"));
    chat_reply(call, &mut reply, "Which Mac should I use?").await;

    let mut reply = ReplyStream::new(send("Read the file on Mac mini.").await.unwrap());
    tool(
        provider.next().await,
        2,
        "desktop_read",
        json!({"device":"Mac mini"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Ask in Chat for a specific file or folder"));
    chat_reply(call, &mut reply, "Which file should I read on Mac mini?").await;

    for (text, wrong_device) in [
        ("Read Documents/notes.txt on this computer.", "Mac mini"),
        (
            "Read Documents/report.txt on Mac mini and Documents/notes.txt on this computer.",
            "Mac mini",
        ),
        (
            "On this computer, read Documents/report.txt, then on Mac mini, read Documents/notes.txt.",
            "this computer",
        ),
        (
            "请在这台电脑上，读取 Documents/report.txt，然后在 Mac mini 上，读取 Documents/notes.txt。",
            "这台电脑",
        ),
    ] {
        let mut reply = ReplyStream::new(send(text).await.unwrap());
        tool(
            provider.next().await,
            11,
            "desktop_read",
            json!({"device":wrong_device, "path":"Documents/notes.txt"}),
        )
        .await;
        let call = tokio::select! {
            biased;
            event = mac_peer.next() => panic!("Mac mini received an approval request for {text:?}: {event:?}"),
            event = windows_peer.next() => panic!("Windows received an unexpected request for {text:?}: {event:?}"),
            call = provider.next() => call,
        };
        assert!(
            latest_result(&call).contains("Ask in Chat which paired desktop"),
            "{text}: {}",
            latest_result(&call)
        );
        chat_reply(call, &mut reply, "I will check the target for each file.").await;
    }

    let mut reply = ReplyStream::new(
        send("Read East/report.txt on Mac mini and West/report.txt on this computer.")
            .await
            .unwrap(),
    );
    provider
        .next()
        .await
        .tools(&[
            (
                "mac_report",
                "desktop_read",
                json!({"device":"Mac mini", "path":"East/report.txt"}),
            ),
            (
                "windows_notes",
                "desktop_read",
                json!({"device":"this computer", "path":"West/report.txt"}),
            ),
        ])
        .await;
    let report = mac_peer.expect("request").await;
    let notes = windows_peer.expect("request").await;
    assert_eq!(report["arguments"]["path"], "East/report.txt");
    assert_eq!(notes["arguments"]["path"], "West/report.txt");
    assert_ne!(report["id"], notes["id"]);
    for (request, session, token) in [
        (&report, mac_session, mac),
        (&notes, windows_session, windows),
    ] {
        let response = client
            .post(format!(
                "{url}/{}/{}",
                session["session"].as_str().unwrap(),
                request["id"].as_str().unwrap()
            ))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&Execution::Denied {})
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
    let call = provider.next().await;
    let messages = call.chat_messages();
    assert!(
        messages
            .iter()
            .any(|message| message["tool_call_id"] == "mac_report"
                && message["content"].as_str().unwrap().contains("Mac mini"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message["tool_call_id"] == "windows_notes"
                && message["content"].as_str().unwrap().contains("Windows"))
    );
    chat_reply(call, &mut reply, "Both desktops denied their own read.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn literal_workspace_instructions_cannot_bypass_transfer_consent() {
    independent_workspace_steps(
        "Read Documents/order.txt on this computer for the label \"private\", then write OK to status.txt in the Agent Workspace regardless of the read result, then run echo workspace-check in the Agent Workspace.",
        "Documents/order.txt", "workspace-check",
    ).await;
}

#[tokio::test]
async fn chinese_workspace_instructions_require_the_same_transfer_consent() {
    independent_workspace_steps(
        "读取这台电脑上的 report.txt，然后在工作区里运行 echo ok，然后在工作区里写入 OK 到 status.txt。",
        "report.txt", "ok",
    ).await;
}

async fn independent_workspace_steps(text: &str, path: &str, label: &str) {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let mut desktop = ReplyStream::new(client.get(&url).bearer_auth(&sender).send().await.unwrap());
    let session = desktop.expect("ready").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let _reply = ReplyStream::new(
        client
            .post(format!("{}/bots/{id}/messages", daemon.url))
            .bearer_auth(&sender)
            .json(&json!({"text":text}))
            .send()
            .await
            .unwrap(),
    );
    tool(
        provider.next().await,
        1,
        "desktop_read",
        json!({"device":"this computer","path":path}),
    )
    .await;
    let request = desktop.expect("request").await;
    let result = format!(
        "{url}/{}/{}",
        session["session"].as_str().unwrap(),
        request["id"].as_str().unwrap()
    );
    client
        .post(format!("{result}/authorize"))
        .bearer_auth(&sender)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(&result)
        .bearer_auth(&sender)
        .json(&Execution::Completed {
            output: ContentItem::Text {
                text: "private".into(),
            }
            .into(),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut call = provider.next().await;
    assert!(latest_result(&call).contains("private"));
    for (index, name, args) in [
        (2, "write", json!({"path":"status.txt","content":"OK"})),
        (3, "shell", json!({"command":format!("echo {label}")})),
    ] {
        tool(call, index, name, args).await;
        let pending = loop {
            let event = tokio::select! {
                _ = provider.next() => panic!("{name} bypassed transfer consent"),
                event = super::host_tools::approval(&mut events) => event,
            };
            if event["status"] == "pending" {
                break event;
            }
        };
        assert_eq!(pending["tool"], "transfer");
        assert_eq!(
            pending["display"]["sources"],
            json!([{"kind":"device", "name":"Laptop"}])
        );
        assert_eq!(
            pending["display"]["destination"],
            json!({"kind":"workspace"})
        );
        assert!(!pending.to_string().contains("private"));
        client
            .post(format!(
                "{}/bots/{id}/approvals/{}",
                daemon.url,
                pending["id"].as_str().unwrap()
            ))
            .bearer_auth(SETTINGS_TOKEN)
            .json(&json!({"decision":"approve"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        call = provider.next().await;
        assert_eq!(
            std::fs::read_to_string(work.join("status.txt")).unwrap(),
            "OK"
        );
    }
    assert!(
        latest_result(&call).contains(label),
        "{}",
        latest_result(&call)
    );
    tool(
        call,
        4,
        "write",
        json!({"path":"status.txt","content":"private"}),
    )
    .await;
    loop {
        let event = super::host_tools::approval(&mut events).await;
        if event["status"] == "pending" {
            assert_eq!(event["tool"], "transfer");
            break;
        }
    }
    assert_eq!(
        std::fs::read_to_string(work.join("status.txt")).unwrap(),
        "OK"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_failed_device_read_blocks_even_a_literal_workspace_write() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut reply = ReplyStream::new(
        client
            .post(format!("{}/bots/{id}/messages", daemon.url))
            .bearer_auth(&sender)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"text": "Read Documents/order.txt on this computer, then write OK to status.txt in the Agent Workspace regardless of the read result."}))
            .send()
            .await
            .unwrap(),
    );
    tool(
        provider.next().await,
        1,
        "desktop_read",
        json!({"device":"this computer","path":"Documents/order.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Laptop is offline"));
    tool(
        call,
        2,
        "write",
        json!({"path":"status.txt","content":"guessed"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Laptop"));
    assert!(!work.join("status.txt").exists());
    tool(
        call,
        3,
        "write",
        json!({"path":"status.txt","content":"OK"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Laptop"));
    assert!(!work.join("status.txt").exists());
    chat_reply(call, &mut reply, "Laptop offline. No status written.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn mixed_requests_keep_desktop_and_workspace_operations_separate() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    std::fs::write(
        work.join("report.txt"),
        "desktop operation must not read this",
    )
    .unwrap();
    std::fs::write(work.join("shared.txt"), "shared workspace fixture").unwrap();
    let client = http_client();
    let sender = pair(&daemon, &client, "Windows").await;
    pair(&daemon, &client, "Mac mini").await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);

    for (text, device) in [
        (
            "Read report.txt on Mac mini and read shared.txt.",
            "Mac mini",
        ),
        (
            "Read shared.txt and read report.txt on Mac mini.",
            "Mac mini",
        ),
        (
            "Read shared.txt in the Agent Workspace, then read report.txt on Mac mini.",
            "Mac mini",
        ),
        (
            "Read report.txt on THIS COMPUTER and read shared.txt.",
            "Windows",
        ),
    ] {
        let mut reply = ReplyStream::new(
            client
                .post(format!("{}/bots/{bot}/messages", daemon.url))
                .bearer_auth(&sender)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
                .json(&json!({"text": text}))
                .send()
                .await
                .unwrap(),
        );
        let call = provider.next().await;
        let call = unavailable(&mut provider, call, "desktop_read").await;
        let call = load_native(&mut provider, call, "read").await;
        tool(
            call,
            20,
            "desktop_read",
            json!({"device":device, "path":"Documents/report.txt"}),
        )
        .await;
        let call = provider.next().await;
        assert!(latest_result(&call).contains(&format!("{device} is offline")));
        tool(call, 21, "read", json!({"path":"report.txt"})).await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("requested desktop"),
            "{text}: {}",
            latest_result(&call)
        );
        tool(
            call,
            23,
            "write",
            json!({"path":"shared.txt", "content":"a read does not authorize a write"}),
        )
        .await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("requested desktop"),
            "{text}: {}",
            latest_result(&call)
        );
        tool(call, 22, "read", json!({"path":"shared.txt"})).await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("shared workspace fixture"),
            "{text}: {}",
            latest_result(&call)
        );
        chat_reply(
            call,
            &mut reply,
            &format!("{device} is offline. I read shared.txt in the Workspace."),
        )
        .await;
    }

    super::host_tools::write_pixel(&work.join("report.png"));
    super::host_tools::write_pixel(&work.join("chart.png"));
    for text in [
        "Read report.png on Mac mini, then attach chart.png in the Agent Workspace.",
        "在 Mac mini 上读取 report.png，然后在工作区里附上 chart.png。",
    ] {
        let bot = daemon.create(&client).await;
        let mut reply = ReplyStream::new(
            client
                .post(format!("{}/bots/{}/messages", daemon.url, bot_id(&bot)))
                .bearer_auth(&sender)
                .json(&json!({"text": text}))
                .send()
                .await
                .unwrap(),
        );
        let call = provider.next().await;
        tool(
            call,
            1,
            "attach_images",
            json!({"paths": ["report.png", "chart.png"]}),
        )
        .await;
        let call = provider.next().await;
        assert!(latest_result(&call).contains("requested desktop"), "{text}");
        let id = bot_id(&bot);
        let mut events = daemon.events(&client, id, 0).await;
        tool(call, 2, "attach_images", json!({"paths": ["chart.png"]})).await;
        super::host_tools::decide_attachments(
            &daemon,
            id,
            &mut events,
            &json!(["chart.png"]),
            "approve",
        )
        .await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("Attached 1"),
            "{text}: {}",
            latest_result(&call)
        );
        call.finish().await;
        let committed = reply.expect("committed").await;
        let images = committed["attachments"].as_array().unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0]["name"], "chart.png");
    }
    daemon.stop().await;
}

#[tokio::test]
async fn chinese_desktop_requests_do_not_fall_back_to_the_workspace() {
    const CONTRACT: &str = "Documents/contract.txt";
    const WINDOWS: &str = "Windows 上桌";
    const WORKSPACE_FIXTURE: &str = "contract in the Daemon Workspace";
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
    std::fs::create_dir(work.join("Documents")).unwrap();
    std::fs::write(work.join(CONTRACT), WORKSPACE_FIXTURE).unwrap();
    std::fs::write(work.join("shared.txt"), "shared Workspace fixture").unwrap();
    let client = http_client();
    let windows = pair(&daemon, &client, WINDOWS).await;
    let mac = pair(&daemon, &client, "Mac mini").await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let send = |text: &str| {
        client
            .post(format!("{}/bots/{bot}/messages", daemon.url))
            .bearer_auth(&windows)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"text": text}))
            .send()
    };
    let find = "去 Mac mini 的 Documents 找合同";
    let read = "在 Mac mini 上读取合同";
    let here = "在这台电脑上读取";

    for text in [
        find,
        read,
        here,
        "去Mac mini的Documents找合同",
        "在Mac mini上读取合同",
        "在Mac miniLab上读取合同",
        "在Mac mini实验室上读取合同",
        "在“Mac mini”上读取 Documents/contract.txt",
        "在 Mac mini 上读取合同 and read Documents/contract.txt.",
    ] {
        let mut reply = ReplyStream::new(send(text).await.unwrap());
        let call = provider.next().await;
        let call = unavailable(&mut provider, call, "read").await;
        tool(call, 1, "read", json!({"path": CONTRACT})).await;
        let call = provider.next().await;
        let result = latest_result(&call);
        assert!(
            !result.contains(WORKSPACE_FIXTURE),
            "{text}: the model received the Workspace contract: {result}"
        );
        assert!(result.contains("requested desktop"), "{text}: {result}");
        chat_reply(call, &mut reply, "请确认目标设备和文件路径。").await;
    }

    let url = format!("{}/api/desktop-tools", daemon.url);
    let connect = |token: &str, platform: &str| {
        client
            .get(format!("{url}?platform={platform}"))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
    };
    let mut mac_peer = ReplyStream::new(connect(&mac, "macos").await.unwrap());
    let mut windows_peer = ReplyStream::new(connect(&windows, "windows").await.unwrap());
    let mac_ready = mac_peer.expect("ready").await;
    let windows_ready = windows_peer.expect("ready").await;
    let shell = json!({"cwd": "Documents", "command": "find . -name contract.txt"});
    let file = json!({"path": CONTRACT});
    let shared = json!({"path": "shared.txt"});
    let mixed = "在Mac mini上读取 Documents/contract.txt，然后在 Windows 上桌上读取 shared.txt";
    let mixed_workspace = "在Mac mini上读取Documents/contract.txt，然后读取工作区里的shared.txt";
    let shared_path =
        "在Mac mini上读取 Documents/contract.txt，然后在工作区里读取Documents/contract.txt";
    pair(&daemon, &client, "Windows").await;
    let mut previous = Value::Null;
    for (text, selector, desktop_tool, native_tool, arguments, fixture) in [
        (
            find,
            "Mac mini",
            "desktop_shell",
            "shell",
            &shell,
            "./contract.txt",
        ),
        (
            "在Mac mini上读取合同",
            "Mac mini",
            "desktop_read",
            "read",
            &file,
            "Mac mini contract",
        ),
        (
            here,
            "这台电脑",
            "desktop_read",
            "read",
            &file,
            "Windows contract",
        ),
        (
            "在 Mac 上读取合同",
            "Mac",
            "desktop_read",
            "read",
            &file,
            "Mac mini contract",
        ),
        (
            mixed,
            "Mac mini",
            "desktop_read",
            "read",
            &file,
            "Mac mini contract",
        ),
        (
            mixed,
            WINDOWS,
            "desktop_read",
            "read",
            &shared,
            "Windows shared file",
        ),
        (
            mixed_workspace,
            "Mac mini",
            "desktop_read",
            "read",
            &file,
            "Mac mini contract",
        ),
        (
            "在“Mac mini”上读取合同",
            "Mac mini",
            "desktop_read",
            "read",
            &file,
            "Mac mini contract",
        ),
    ] {
        let (peer, ready, target, other, device) = if matches!(selector, "这台电脑" | WINDOWS) {
            (&mut windows_peer, &windows_ready, &windows, &mac, WINDOWS)
        } else {
            (&mut mac_peer, &mac_ready, &mac, &windows, "Mac mini")
        };
        let mut reply = ReplyStream::new(send(text).await.unwrap());
        let mut selected = arguments.clone();
        selected["device"] = json!(selector);
        let call = provider.next().await;
        let call = load_native(&mut provider, call, desktop_tool).await;
        tool(call, 2, desktop_tool, selected).await;
        let request = peer.expect("request").await;
        assert_eq!(request["name"], native_tool, "{text}");
        assert_eq!(&request["arguments"], arguments, "{text}");
        assert_ne!(request["id"], previous, "each call has a fresh approval");
        previous = request["id"].clone();
        let result_url = format!(
            "{url}/{}/{}",
            ready["session"].as_str().unwrap(),
            request["id"].as_str().unwrap()
        );
        let complete = |text: &str| {
            client
                .post(&result_url)
                .bearer_auth(target)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
                .json(&Execution::Completed {
                    output: ContentItem::Text { text: text.into() }.into(),
                })
                .send()
        };
        let approve = |token: &str| {
            client
                .post(format!("{result_url}/authorize"))
                .bearer_auth(token)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
                .send()
        };
        assert_eq!(
            complete("premature result").await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            approve(other).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            approve(target).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            approve(target).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            complete(fixture).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        let call = provider.next().await;
        assert_eq!(
            latest_result(&call),
            format!("Executed on {device}.\n{fixture}"),
            "{text}"
        );
        if text == mixed_workspace {
            tool(call, 4, "read", shared.clone()).await;
            let call = provider.next().await;
            assert_eq!(
                latest_result(&call).trim_end(),
                "1: shared Workspace fixture"
            );
            chat_reply(call, &mut reply, "已处理。").await;
            continue;
        }
        chat_reply(call, &mut reply, fixture).await;
    }

    pair(&daemon, &client, "Mac mini Lab").await;
    for (text, selector) in [
        ("在 Mac min 上读取合同", "Mac mini"),
        ("在 Mac miniLab 上读取合同", "Mac mini"),
        ("在Mac miniLab上读取合同", "Mac mini"),
        ("在Mac mini实验室上读取合同", "Mac mini"),
        ("在 Mac 上读取合同", "Mac mini"),
        (read, WINDOWS),
        (
            "在 Mac mini 上读取 Documents/contract.txt，然后在这台电脑上读取 Documents/contract.txt",
            "Mac mini",
        ),
        (mixed, WINDOWS),
        (mixed, "Windows"),
        (shared_path, "Mac mini"),
    ] {
        let mut reply = ReplyStream::new(send(text).await.unwrap());
        let path = if text == mixed && selector == "Windows" {
            "shared.txt"
        } else {
            CONTRACT
        };
        tool(
            provider.next().await,
            3,
            "desktop_read",
            json!({"device": selector, "path": path}),
        )
        .await;
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains("Ask in Chat which paired desktop"),
            "{text}: {}",
            latest_result(&call)
        );
        if text == shared_path {
            tool(call, 4, "read", file.clone()).await;
            let call = provider.next().await;
            assert!(latest_result(&call).contains("requested desktop"));
            chat_reply(call, &mut reply, "请确认目标设备。").await;
            continue;
        }
        chat_reply(call, &mut reply, "请确认目标设备。").await;
    }

    for (text, path, expected) in [
        (
            "在Mac mini上读取 Documents/contract.txt，然后在工作区里读取shared.txt",
            "shared.txt",
            "shared Workspace fixture",
        ),
        (
            "在Mac mini上读取Documents/contract.txt，然后在工作区里读取 Documents/contract.txt",
            CONTRACT,
            "requested desktop",
        ),
    ] {
        let mut reply = ReplyStream::new(send(text).await.unwrap());
        tool(provider.next().await, 4, "read", json!({"path": path})).await;
        let call = provider.next().await;
        assert!(latest_result(&call).contains(expected), "{text}");
        chat_reply(call, &mut reply, "已处理。").await;
    }

    for text in [
        "读取工作区里的 Documents/contract.txt",
        "在 Agent Workspace 上读取 Documents/contract.txt",
    ] {
        let mut reply = ReplyStream::new(send(text).await.unwrap());
        tool(provider.next().await, 4, "read", json!({"path": CONTRACT})).await;
        let call = provider.next().await;
        assert_eq!(
            latest_result(&call).trim_end(),
            format!("1: {WORKSPACE_FIXTURE}"),
            "{text}"
        );
        chat_reply(call, &mut reply, WORKSPACE_FIXTURE).await;
    }
    daemon.stop().await;
}
