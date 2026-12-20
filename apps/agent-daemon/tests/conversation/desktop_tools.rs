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

async fn pair_with_id(daemon: &Daemon, client: &Client, name: &str) -> (String, Uuid) {
    let device = pair_exchange(daemon, client, name, None).await;
    assert!(device.get("nativeCredentialEnrolled").is_none());
    (
        device["token"].as_str().unwrap().to_owned(),
        device["device"]["id"].as_str().unwrap().parse().unwrap(),
    )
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
async fn pairing_reserves_the_host_target() {
    let directory = tempfile::tempdir().unwrap();
    let provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    for name in ["host", " Host ", "HOST"] {
        let response = client
            .post(format!("{}/api/pairing/codes", daemon.url))
            .bearer_auth(SETTINGS_TOKEN)
            .json(&json!({"name":name}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    daemon.stop().await;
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
        let call = if online {
            let mut call = first;
            for name in ["read", "edit", "write", "shell"] {
                call = load_native(&mut provider, call, name).await;
                let definition = crate::scheduled_tasks::tool_definition(&call, name).unwrap();
                assert!(
                    definition["parameters"]["required"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("target"))
                );
                let directory = call.body["messages"][0]["content"][0]["text"]
                    .as_str()
                    .unwrap();
                assert!(
                    directory.contains("Laptop") && directory.contains(r#""sending_device":true"#)
                );
                assert!(!directory.contains(r#""name":"host""#));
            }
            tool(
                call,
                5,
                "read",
                json!({"target":"bot_computer","path":"private.txt"}),
            )
            .await;
            let call = provider.next().await;
            assert!(latest_result(&call).contains("Bot Computer Agent Workspace is unavailable"));
            call
        } else {
            unavailable(&mut provider, first, "read").await
        };
        chat_reply(call, &mut stream, "Checked available targets.").await;
    }
    drop(desktop);
    daemon.stop().await;
}

#[tokio::test]
async fn loaded_definition_stays_fixed_while_presence_and_dispatch_follow_reconnections() {
    use crate::scheduled_tasks::tool_definition;
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    let (token, laptop_id) = pair_with_id(&daemon, &client, "Laptop").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let connect = |platform| {
        client
            .get(format!("{url}?platform={platform}"))
            .bearer_auth(&token)
            .send()
    };
    let mut desktop = ReplyStream::new(connect("macos").await.unwrap());
    let ready = desktop.expect("ready").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = ReplyStream::new(
        client
            .post(format!("{}/bots/{id}/messages", daemon.url))
            .bearer_auth(&token)
            .json(&json!({"text":"Read Documents/build.txt on this computer."}))
            .send()
            .await
            .unwrap(),
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "read").await;
    let loaded = tool_definition(&call, "read").unwrap().clone();
    // Loaded schemas stay stable. Only the current request describes live devices.
    assert!(!loaded["description"].as_str().unwrap().contains("macos"));
    assert!(call.body["messages"][0].to_string().contains("macos"));
    client
        .delete(format!("{url}/{}", ready["session"].as_str().unwrap()))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    tool(
        call,
        1,
        "read",
        json!({"target":laptop_id.to_string(), "path":"Documents/build.txt"}),
    )
    .await;
    let next = provider.next().await;
    assert!(
        latest_result(&next).contains("offline"),
        "{}",
        latest_result(&next)
    );
    assert_eq!(tool_definition(&next, "read"), Some(&loaded));
    assert!(!next.body["messages"][0].to_string().contains("macos"));
    let mut replacement = ReplyStream::new(connect("windows").await.unwrap());
    let session = replacement.expect("ready").await;
    tool(
        next,
        2,
        "read",
        json!({"target":laptop_id.to_string(), "path":"Documents/build.txt"}),
    )
    .await;
    let request = replacement.expect("request").await;
    assert_eq!(request["name"], "read");
    client
        .post(format!(
            "{url}/{}/{}",
            session["session"].as_str().unwrap(),
            request["id"].as_str().unwrap()
        ))
        .bearer_auth(&token)
        .json(&Execution::Denied {})
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let last = provider.next().await;
    assert_eq!(tool_definition(&last, "read"), Some(&loaded));
    assert!(last.body["messages"][0].to_string().contains("windows"));
    chat_reply(last, &mut stream, "The operation was denied.").await;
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
        |edits: Value| json!({"target":"Mac mini", "path":"Documents/report.txt", "edits":edits});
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
        tool(call, id, "edit", args(edits)).await;
        call = tokio::select! {
            request = desktop.expect("request") => panic!("invalid edit reached approval: {request}"),
            next = provider.next() => next,
        };
        assert!(!latest_result(&call).is_empty());
    }
    tool(
        call,
        4,
        "edit",
        args(json!([{"old_text":"old", "new_text":"new"}])),
    )
    .await;
    let review = tokio::select! {
        request = desktop.expect("request") => panic!("device dispatch bypassed review: {request}"),
        review = super::host_tools::review(&mut provider, r#"{"always_ask":"no_match","allow_without_asking":"match","request_authorization":"authorized"}"#) => review,
    };
    assert_eq!(
        review["proposed_call"]["target"],
        json!({"kind":"device", "name":"Mac mini"})
    );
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
        "shell",
        json!({"target":"Laptop","cwd":"Documents","command":"pwd"}),
    )
    .await;
    let review = super::host_tools::review(&mut provider, r#"{"always_ask":"no_match","allow_without_asking":"no_match","request_authorization":"authorized"}"#).await;
    assert_eq!(review["proposed_call"]["arguments"]["command"], "pwd");
    let event = super::host_tools::approval(&mut events).await;
    assert_eq!(event["reason"]["code"], "approval_request_authorized");
    assert_eq!(event["target"], json!({"kind":"device", "name":"Laptop"}));
    assert_eq!(event["tool"], "shell");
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

async fn decide_repeat(
    daemon: &Daemon,
    client: &Client,
    bot: &str,
    events: &mut ReplyStream,
    decision: &str,
) {
    loop {
        let event = super::host_tools::approval(events).await;
        if event["status"] != "pending" {
            continue;
        }
        assert_eq!(event["reason"]["code"], "approval_outcome_unknown");
        assert_eq!(event["outcomeUnknown"], true);
        let id = event["id"].as_str().unwrap();
        assert_eq!(
            client
                .post(format!("{}/bots/{bot}/approvals/{id}", daemon.url))
                .bearer_auth(SETTINGS_TOKEN)
                .json(&json!({"decision":decision}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
        return;
    }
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
    let (token, mac_id) = pair_with_id(&daemon, &client, "Mac mini").await;
    let (other, _windows_id) = pair_with_id(&daemon, &client, "Windows").await;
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
            ("en_read", "Read desktop file", "read"),
            ("zh_read", "请读取电脑文件", "read"),
            ("en_edit", "Edit desktop file", "edit"),
            ("zh_edit", "帮我修改电脑文件", "edit"),
            ("en_write", "Write desktop file", "write"),
            ("zh_write", "请写入电脑文件", "write"),
            ("en_shell", "Run desktop command", "shell"),
            ("zh_shell", "请在电脑上执行命令", "shell"),
        ],
    )
    .await;
    let first = load_native(&mut provider, first, "write").await;
    tool(
        first,
        1,
        "write",
        json!({"target":mac_id.to_string(), "path":"Documents/denied.txt", "content":"calibration\n"}),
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
    assert!(latest_result(&call).contains("Ask in Chat which target"));
    assert!(!work.join("denied.txt").exists());
    assert!(!mac_files.join("denied.txt").exists());
    assert!(!windows_files.join("denied.txt").exists());

    let call = load_native(&mut provider, call, "read").await;
    tool(
        call,
        2,
        "read",
        json!({"target":mac_id.to_string(), "path":"Documents/sample.txt"}),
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
        "read",
        json!({"target":mac_id.to_string(), "path":"Documents/protected.txt"}),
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
    let arguments = json!({"target":mac_id.to_string(), "path":"Documents/sample.txt", "content":"must stay on desktop"});
    let mut reply = ReplyStream::new(send(text).await.unwrap());
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "write").await;
    tool(call, 4, "write", arguments.clone()).await;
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
    tool(
        call,
        5,
        "write",
        json!({"path":"sample.txt", "content":"must not fall back"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Ask in Chat which target"));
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
        "write",
        json!({
            "target":mac_id.to_string(), "path":"Documents/offline.txt", "content":"offline fixture",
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
    tool(provider.next().await, 7, "write", arguments.clone()).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("outcome_unknown"));
    assert!(latest_result(&call).contains("Verify external state"));
    let mut events = daemon.events(&client, bot, 0).await;
    tool(call, 71, "write", arguments.clone()).await;
    tokio::select! {
        _ = decide_repeat(&daemon, &client, bot, &mut events, "deny") => (),
        request = reconnected.expect("request") => panic!("unapproved repeat reached desktop: {request}"),
    }
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));

    // Denial preserves the guard and requires a fresh Bot approval even in Run All.
    tool(call, 72, "write", arguments).await;
    decide_repeat(&daemon, &client, bot, &mut events, "approve").await;
    let retried = reconnected.expect("request").await;
    assert_eq!(retried["name"], "write");
    assert!(
        !serde_json::from_value::<Call>(retried.clone())
            .unwrap()
            .requires_native_approval()
    );
    assert_ne!(retried["id"], request["id"]);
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
    let authorize = |session: Uuid, token: &str| {
        client
            .post(format!("{url}/{session}/{new_id}/authorize"))
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .send()
    };
    assert_eq!(
        authorize(new_session, &other).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        authorize(session, &token).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        authorize(new_session, &token).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        authorize(new_session, &token).await.unwrap().status(),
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
        "write",
        json!({"target":mac_id.to_string(), "path":"Documents/sample.txt", "content":"must be denied"}),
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
        json!({"target":"bot_computer", "path":"sample.txt", "content":"host fixture"}),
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
async fn steering_preserves_a_remote_device_explicitly_named_by_another_sender() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    let laptop = pair(&daemon, &client, "Laptop").await;
    let phone = pair(&daemon, &client, "Phone").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let mut peer = ReplyStream::new(client.get(&url).bearer_auth(&laptop).send().await.unwrap());
    let ready: Ready = serde_json::from_value(peer.expect("ready").await).unwrap();
    let mut other = super::work_control::ToolExecutor::connect(&daemon, &client, &phone).await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let text = "Read Documents/label.txt on Laptop and report back to this device.";
    let mut chat = ReplyStream::new(daemon.send_as(&client, id, text, &phone).await);
    let held = provider.next().await;
    let _later = daemon
        .send_as(&client, id, "Include the date.", &laptop)
        .await;
    held.text("Checking.").await;
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "read").await;
    tool(
        call,
        0,
        "read",
        json!({"target":"Laptop", "path":"Documents/label.txt"}),
    )
    .await;
    let reviewed = super::host_tools::review(&mut provider,
        r#"{"always_ask":"no_match","allow_without_asking":"no_match","request_authorization":"authorized","later_instruction":"no_conflict"}"#).await;
    assert_eq!(
        reviewed["original_authorization_basis"][0]["sending_device"],
        "Phone"
    );
    assert_eq!(reviewed["proposed_call"]["target"]["name"], "Laptop");
    let request = peer.expect("request").await;
    let path = format!(
        "{url}/{}/{}",
        ready.session,
        request["id"].as_str().unwrap()
    );
    client
        .post(format!("{path}/authorize"))
        .bearer_auth(&laptop)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(path)
        .bearer_auth(&laptop)
        .json(&json!({"status":"completed","output":[{"type":"text","text":"blue"}]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Executed on Laptop"));
    tool(
        call,
        1,
        "read",
        json!({"target":"Phone", "path":"Documents/label.txt"}),
    )
    .await;
    let call = tokio::select! {
        _ = other.execute_next(async { Execution::Denied {} }) => panic!("Phone inherited the Laptop grant"),
        call = provider.next() => call,
    };
    assert!(latest_result(&call).contains("Ask in Chat"));
    chat_reply(call, &mut chat, "The label on Laptop is blue.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn revoking_the_author_during_review_blocks_dispatch_to_the_named_laptop() {
    revoke_remote_author(true).await;
}

#[tokio::test]
async fn revoking_the_author_after_review_blocks_native_release_on_the_named_laptop() {
    revoke_remote_author(false).await;
}

async fn revoke_remote_author(during_review: bool) {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) =
        super::host_tools::start_automatic(directory.path(), &provider, super::MODEL).await;
    let client = http_client();
    let laptop = pair(&daemon, &client, "Laptop").await;
    let phone = pair(&daemon, &client, "Phone").await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    let mut peer = ReplyStream::new(client.get(&url).bearer_auth(&laptop).send().await.unwrap());
    let destination: Ready = serde_json::from_value(peer.expect("ready").await).unwrap();
    let mut author = ReplyStream::new(client.get(&url).bearer_auth(&phone).send().await.unwrap());
    let ready: Ready = serde_json::from_value(author.expect("ready").await).unwrap();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let _first = daemon
        .send_as(&client, bot, "Read Documents/label.txt on Laptop.", &phone)
        .await;
    let held = provider.next().await;
    let mut chat = ReplyStream::new(
        daemon
            .send_as(&client, bot, "Include the date.", &laptop)
            .await,
    );
    held.text("Checking.").await;
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "read").await;
    tool(
        call,
        0,
        "read",
        json!({"target":"Laptop", "path":"Documents/label.txt"}),
    )
    .await;
    let reviewer = provider.next().await;
    assert!(
        reviewer.body["messages"][0]["content"]
            .to_string()
            .contains("Bot approval reviewer")
    );
    let revoke = async {
        client
            .post(format!(
                "{}/api/devices/paired/{}/revoke",
                daemon.url, ready.device
            ))
            .bearer_auth(SETTINGS_TOKEN)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    };
    let allow = reviewer.text(r#"{"always_ask":"no_match","allow_without_asking":"no_match","request_authorization":"authorized","later_instruction":"no_conflict"}"#);
    let call = if during_review {
        revoke.await;
        allow.await;
        let call = tokio::select! {
            event = peer.next() => panic!("Laptop received a revoked author's operation: {event:?}"),
            call = provider.next() => call,
        };
        assert!(
            latest_result(&call).contains("approval expired"),
            "{}",
            latest_result(&call)
        );
        call
    } else {
        allow.await;
        let request: Call = serde_json::from_value(peer.expect("request").await).unwrap();
        revoke.await;
        let release = client
            .post(format!(
                "{url}/{}/{}/authorize",
                destination.session, request.id
            ))
            .bearer_auth(&laptop)
            .send()
            .await
            .unwrap();
        assert!(!release.status().is_success());
        provider.next().await
    };
    chat_reply(call, &mut chat, "Please confirm the device.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn steering_keeps_each_computer_bound_to_its_own_pairing() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    let laptop = pair(&daemon, &client, "Laptop").await;
    let phone = pair(&daemon, &client, "Phone").await;
    let mut peer = ReplyStream::new(
        client
            .get(format!("{}/api/desktop-tools", daemon.url))
            .bearer_auth(&laptop)
            .send()
            .await
            .unwrap(),
    );
    let ready: Ready = serde_json::from_value(peer.expect(Ready::EVENT).await).unwrap();
    let mut phone_peer = super::work_control::ToolExecutor::connect(&daemon, &client, &phone).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut first = ReplyStream::new(
        daemon
            .send_as(&client, bot, "Check my files.", &phone)
            .await,
    );
    let held = provider.next().await;
    let read =
        "Read Documents/label.txt on this computer. Report back to Phone. Please call me Cedar.";
    let mut second = ReplyStream::new(daemon.send_as(&client, bot, read, &laptop).await);
    let mut third = ReplyStream::new(
        daemon
            .send_as(&client, bot, "Include the date.", &phone)
            .await,
    );
    held.text("Checking.").await;
    let call = provider.next().await;
    let parts = &call.last_message()["content"];
    assert!(
        call.chat_messages()[0]["content"]
            .as_str()
            .unwrap()
            .contains("Phone")
    );
    assert!(parts[0]["text"].as_str().unwrap().contains("Laptop"));
    assert!(parts[1]["text"].as_str().unwrap().contains("Phone"));
    let call = load_native(&mut provider, call, "read").await;
    tool(
        call,
        0,
        "read",
        json!({"target":"Phone", "path":"Documents/label.txt"}),
    )
    .await;
    let call = tokio::select! {
        _ = phone_peer.execute_next(async { Execution::Denied {} }) => panic!("the later sender inherited the Laptop read"),
        call = provider.next() => call,
    };
    assert!(latest_result(&call).contains("Ask in Chat"));
    // The normalized path is not a literal quote. Phone's unrelated follow-up
    // still cannot authorize the read on Phone.
    tool(
        call,
        4,
        "read",
        json!({"target":"Phone", "path":"./Documents/label.txt"}),
    )
    .await;
    let call = tokio::select! {
        _ = phone_peer.execute_next(async { Execution::Denied {} }) => panic!("Phone inherited a nonliteral read"),
        call = provider.next() => call,
    };
    assert!(latest_result(&call).contains("Ask in Chat"));
    let args = json!({"target":"Laptop", "path":"Documents/label.txt"});
    tool(call, 1, "read", args.clone()).await;
    let reviewed = super::host_tools::review(
        &mut provider,
        r#"{"always_ask":"no_match","allow_without_asking":"no_match","request_authorization":"uncertain","later_instruction":"no_conflict"}"#,
    ).await;
    let basis = reviewed["original_authorization_basis"].as_array().unwrap();
    assert_eq!(
        basis
            .iter()
            .map(|m| m["text"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["Check my files.", read, "Include the date."]
    );
    assert_eq!(basis[1]["sending_device"], "Laptop");
    assert_eq!(basis[0]["sending_device"], "Phone");
    assert_eq!(basis[2]["sending_device"], "Phone");
    assert_eq!(reviewed["subsequent_messages"], json!([]));
    let request = peer.expect("request").await;
    assert_eq!(request["arguments"]["path"], "Documents/label.txt");
    let revoke = format!("{}/api/devices/paired/{}/revoke", daemon.url, ready.device);
    client
        .post(revoke)
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let call = provider.next().await;
    let new_token = pair(&daemon, &client, "Laptop").await;
    let mut replacement =
        super::work_control::ToolExecutor::connect(&daemon, &client, &new_token).await;
    tool(call, 2, "read", args).await;
    let call = tokio::select! {
        _ = replacement.execute_next(async { Execution::Denied {} }) => panic!("a different pairing inherited the read"),
        call = provider.next() => call,
    };
    assert!(latest_result(&call).contains("Ask in Chat"));
    tool(
        call,
        3,
        "remember_user_memory",
        json!({
            "key":"profile.preferred_name", "value":"Cedar", "evidence":"Please call me Cedar."
        }),
    )
    .await;
    let call = provider.next().await;
    assert!(
        latest_result(&call).contains("UserMemory was not written"),
        "{}",
        latest_result(&call)
    );
    chat_reply(call, &mut first, "Please confirm the device.").await;
    // Revoking the Laptop also closes its response stream.
    while let Some((event, _)) = second.next().await {
        assert_ne!(event, "committed");
    }
    third.expect("committed").await;
    let history = daemon.read(&client, bot).await;
    assert_eq!(history["messages"][1]["text"], read);
    daemon.stop().await;
}

#[tokio::test]
async fn desktop_operations_resolve_the_sender_and_ask_for_ambiguous_targets_or_paths() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    let (mac, mac_id) = pair_with_id(&daemon, &client, "Mac mini").await;
    let (windows, windows_id) = pair_with_id(&daemon, &client, "Windows").await;
    let (_mac_studio, mac_studio_id) = pair_with_id(&daemon, &client, "Mac Studio").await;
    let (_office, _office_id) = pair_with_id(&daemon, &client, "Office").await;
    let (_office_upper, _office_upper_id) = pair_with_id(&daemon, &client, "OFFICE").await;
    let mac_studio_selector = mac_studio_id.to_string();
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

    for (name, args) in [
        ("read", json!({"path":"Documents/report.txt"})),
        (
            "edit",
            json!({"path":"Documents/report.txt", "edits":[{"old_text":"old", "new_text":"new"}]}),
        ),
        (
            "write",
            json!({"path":"Documents/report.txt", "content":"report"}),
        ),
        ("shell", json!({"cwd":"Documents", "command":"pwd"})),
    ] {
        let mut reply = ReplyStream::new(send("Check the report on Mac.").await.unwrap());
        let first = provider.next().await;
        let mut call = load_native(&mut provider, first, name).await;
        let directory = call.body["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
        for live in ["macos", "windows", r#""target":"bot_computer""#, "Mac mini"] {
            assert!(directory.contains(live), "{directory}");
        }
        assert!(!directory.contains("Mac Studio"));
        for (index, (target, reason)) in [
            (None, "which target"),
            (Some("Mac"), "unknown or revoked"),
            (Some("Office"), "unknown or revoked"),
            (Some("Unknown"), "unknown or revoked"),
            (Some(mac_studio_selector.as_str()), "offline"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut input = args.clone();
            if let Some(target) = target {
                input["target"] = json!(target);
            }
            tool(call, index, name, input).await;
            call = tokio::select! {
                event = mac_peer.next() => panic!("unresolved {name} reached Mac mini: {event:?}"),
                event = windows_peer.next() => panic!("unresolved {name} reached Windows: {event:?}"),
                next = provider.next() => next,
            };
            let result = latest_result(&call);
            assert!(
                result.contains(reason) && result.contains("Ask in Chat"),
                "{name} {target:?}: {result}"
            );
        }
        chat_reply(call, &mut reply, "Which Mac should I use?").await;
    }

    let mut reply = ReplyStream::new(send("Read the file on Mac mini.").await.unwrap());
    tool(
        provider.next().await,
        2,
        "read",
        json!({"target":mac_id.to_string()}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Ask in Chat for a specific file or folder"));
    chat_reply(call, &mut reply, "Which file should I read on Mac mini?").await;

    let mut reply = ReplyStream::new(
        send("Read East/report.txt on Mac mini and West/report.txt on this computer.")
            .await
            .unwrap(),
    );
    let held = provider.next().await;
    let _later = daemon
        .send_as(&client, bot, "Include the date.", &mac)
        .await;
    held.text("Checking.").await;
    provider
        .next()
        .await
        .tools(&[
            (
                "mac_report",
                "read",
                json!({"target":mac_id.to_string(), "path":"East/report.txt"}),
            ),
            (
                "windows_notes",
                "read",
                json!({"target":windows_id.to_string(), "path":"West/report.txt"}),
            ),
        ])
        .await;
    for _ in 0..2 {
        super::host_tools::review(&mut provider,
            r#"{"always_ask":"no_match","allow_without_asking":"no_match","request_authorization":"authorized","later_instruction":"no_conflict"}"#).await;
    }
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
        "read",
        json!({"target":"Laptop","path":path}),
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
        (
            2,
            "write",
            json!({"target":"bot_computer", "path":"status.txt","content":"OK"}),
        ),
        (
            3,
            "shell",
            json!({"target":"bot_computer", "command":format!("echo {label}")}),
        ),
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
        json!({"target":"bot_computer", "path":"status.txt","content":"private"}),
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
    let (sender, laptop_id) = pair_with_id(&daemon, &client, "Laptop").await;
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
        "read",
        json!({"target":laptop_id.to_string(), "path":"Documents/order.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Laptop is offline"));
    tool(
        call,
        2,
        "write",
        json!({"target":"bot_computer", "path":"status.txt","content":"guessed"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Laptop"));
    assert!(!work.join("status.txt").exists());
    tool(
        call,
        3,
        "write",
        json!({"target":"bot_computer", "path":"status.txt","content":"OK"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Laptop"));
    assert!(!work.join("status.txt").exists());
    chat_reply(call, &mut reply, "Laptop offline. No status written.").await;
    daemon.stop().await;
}
