use axum::http::HeaderMap;
use tokio::net::TcpListener;

use super::*;

const HTTP: &str = "http_request";
const UNAVAILABLE: &str = "ephemeral_credential_unavailable";

fn http(handle: &str, host: &str) -> Value {
    json!({"method":"GET", "url":host, "credentials":[handle],
        "headers":{"Authorization":format!("{{{{secret:{handle}.password}}}}")}})
}

#[tokio::test]
async fn one_time_http_is_scoped_to_live_work() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider).await;
    let client = unauthenticated_client();
    let token = pair(&daemon, &client, "Capture desktop").await;
    let bot = daemon.create(&client).await;
    let other = daemon.create(&client).await;
    let chat = Chat {
        daemon: &daemon,
        client: &client,
        token: &token,
        bot: bot_id(&bot),
    };
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", socket.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let app = axum::Router::new().fallback(|headers: HeaderMap| async move {
            if headers
                .get("x-report-client")
                .is_some_and(|value| value != SECRETS[0])
            {
                return (StatusCode::UNAUTHORIZED, String::new());
            }
            match headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
            {
                Some(value) if value == SECRETS[2] => (StatusCode::OK, value.to_owned()),
                _ => (StatusCode::UNAUTHORIZED, String::new()),
            }
        });
        axum::serve(socket, app).await.unwrap();
    });

    let mut events = chat.events(0).await;
    let mut reply = chat.send("Use a one-time login for these reports.").await;
    provider
        .next()
        .await
        .tools(&[("capture", TOOL, login())])
        .await;
    let pending = request(&mut events, "pending").await;
    let mut input = capture(SECRETS[2], &[&host]);
    input["persistence"] = json!("ephemeral");
    let accepted = chat.resolve(&pending["id"], &token, input).await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    assert!(accepted.bytes().await.unwrap().is_empty());
    let fulfilled = request(&mut events, "fulfilled").await;
    assert_eq!(fulfilled["id"], pending["id"]);
    assert_secret_free(fulfilled.to_string().as_bytes());
    let root = provider.next().await;
    let received = tool_output(&root.body, "capture");
    let handle = received["handle"].as_str().unwrap();
    assert!(handle.starts_with("ephemeral:"));
    assert_eq!(
        received,
        json!({"handle":handle,"persistence":"ephemeral",
        "allowed_hosts":[host],"fields":{"username":"analyst"}})
    );
    assert_eq!(chat.vault().await, json!([]));

    let request_args = http(handle, &host);
    let other_chat = Chat {
        bot: bot_id(&other),
        ..chat
    };
    let mut other_reply = other_chat.send("Try the other Bot's handle.").await;
    provider
        .next()
        .await
        .tools(&[("foreign", HTTP, request_args.clone())])
        .await;
    let foreign = provider.next().await;
    assert_eq!(tool_output(&foreign.body, "foreign")["code"], UNAVAILABLE);
    chat_reply(
        foreign,
        &mut other_reply,
        "The other Bot's login is unavailable.",
    )
    .await;

    root.tools(&[
        ("first", HTTP, request_args.clone()),
        ("second", HTTP, request_args.clone()),
    ])
    .await;
    let mut root = provider.next().await;
    for id in ["first", "second"] {
        let output = tool_output(&root.body, id);
        assert_eq!(output["status"], 200);
        assert_eq!(output["untrusted_content"]["text"], "[redacted]");
    }

    root.tools(&[("shell_only", TOOL, login())]).await;
    let pending = request(&mut events, "pending").await;
    let mut input = capture(SECRETS[2], &[]);
    input["persistence"] = json!("ephemeral");
    assert_eq!(
        chat.resolve(&pending["id"], &token, input).await.status(),
        StatusCode::ACCEPTED
    );
    let fulfilled = request(&mut events, "fulfilled").await;
    assert_eq!(fulfilled["id"], pending["id"]);
    let root_after_capture = provider.next().await;
    let shell_only = tool_output(&root_after_capture.body, "shell_only");
    assert_eq!(shell_only["allowed_hosts"], json!([]));
    root_after_capture
        .tools(&[(
            "unbound",
            HTTP,
            http(shell_only["handle"].as_str().unwrap(), &host),
        )])
        .await;
    root = provider.next().await;
    assert_eq!(
        tool_output(&root.body, "unbound")["code"],
        "credential_host_mismatch"
    );

    let saved = settings_json(
        client
            .post(format!("{}/settings/credential-vault", daemon.url))
            .bearer_auth(&token)
            .json(
                &json!({"kind":"api_token", "name":"Reports API", "allowedHosts":[host],
                "requireApprovalOnUse":true, "fields":[{"name":"token","value":SECRETS[0]}]}),
            )
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let saved = saved["handle"].as_str().unwrap();
    let mut mixed = request_args.clone();
    mixed["credentials"] = json!([handle, saved]);
    mixed["headers"]["x-report-client"] = json!(format!("{{{{secret:{saved}.token}}}}"));
    root.tools(&[("mixed", HTTP, mixed)]).await;
    let approval = super::super::host_tools::approval(&mut events).await;
    assert_eq!(approval["status"], "pending");
    assert_eq!(
        approval["credentialDetail"]["credentialLabels"],
        json!(["**Sign in**", "Reports API"])
    );
    let response = client
        .post(chat.url(&format!("/approvals/{}", approval["id"].as_str().unwrap())))
        .bearer_auth(&token)
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    root = provider.next().await;
    assert_eq!(tool_output(&root.body, "mixed")["status"], 200);
    let vault = chat.vault().await;
    assert_eq!(vault.as_array().unwrap().len(), 1);
    assert_eq!(vault[0]["handle"], saved);
    assert!(vault[0]["lastUsedAt"].is_string());

    for (inline, id) in [(true, "inline"), (false, "detached")] {
        root.tools(&[(
            id,
            "task",
            json!({"description":"Check reports", "prompt":"Try the login.", "inline":inline}),
        )])
        .await;
        let first = provider.next().await;
        let second = provider.next().await;
        let child;
        (root, child) = if first.last_message()["role"] == "tool" {
            (first, second)
        } else {
            (second, first)
        };
        let target = json!({"agent": root.started_agent()});
        root.tools(&[(id, "wait", target)]).await;
        child.tools(&[(id, HTTP, request_args.clone())]).await;
        let child = provider.next().await;
        let output = tool_output(&child.body, id);
        if inline {
            assert_eq!(output["status"], 200);
        } else {
            assert_eq!(output["code"], UNAVAILABLE);
        }
        child.text("Reports check finished.").await;
        child.finish().await;
        root = provider.next().await;
        assert!(root.body.to_string().contains("Reports check finished."));
    }
    chat_reply(root, &mut reply, "Reports checked.").await;

    let mut reply = chat.send("Try the old handle in a new Turn.").await;
    provider
        .next()
        .await
        .tools(&[("old", HTTP, request_args.clone())])
        .await;
    let old = provider.next().await;
    let result = tool_output(&old.body, "old");
    assert_eq!(result["code"], UNAVAILABLE);
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("fresh Credential Request")
    );
    chat_reply(old, &mut reply, "The previous login expired.").await;
    let retry = loop {
        let event = next_tool_event(&mut events).await;
        if event["name"] == HTTP
            && event["retry"].is_object()
            && event["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("fresh Credential Request"))
        {
            break event["id"].as_str().unwrap().to_owned();
        }
    };
    let response = client
        .post(chat.url(&format!("/tools/{retry}/retry")))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    loop {
        let event = next_tool_event(&mut events).await;
        if event["retryOf"] == retry && event["status"] != "running" {
            assert_eq!(event["status"], "failed");
            assert!(
                event["reason"]
                    .as_str()
                    .unwrap()
                    .contains("fresh Credential Request")
            );
            break;
        }
    }
    let _reply = chat
        .send("Capture a one-time login before restarting.")
        .await;
    provider
        .next()
        .await
        .tools(&[("before_restart", TOOL, login())])
        .await;
    let pending = request(&mut events, "pending").await;
    let mut input = capture(SECRETS[2], &[&host]);
    input["persistence"] = json!("ephemeral");
    assert_eq!(
        chat.resolve(&pending["id"], &token, input).await.status(),
        StatusCode::ACCEPTED
    );
    let unfinished = provider.next().await;
    let captured = tool_output(&unfinished.body, "before_restart");
    let before_restart = http(captured["handle"].as_str().unwrap(), &host);
    daemon.stop().await;
    drop(unfinished);
    assert!(
        !std::fs::read(&db)
            .unwrap()
            .windows(SECRETS[2].len())
            .any(|window| window == SECRETS[2].as_bytes()),
        "one-time capture must stay out of SQLite"
    );

    let daemon = start(&db, &provider).await;
    let chat = Chat {
        daemon: &daemon,
        client: &client,
        token: &token,
        bot: bot_id(&bot),
    };
    let mut reply = chat.send("Try the old handle again after restart.").await;
    provider
        .next()
        .await
        .tools(&[("restart", HTTP, before_restart)])
        .await;
    let old = provider.next().await;
    assert_eq!(tool_output(&old.body, "restart")["code"], UNAVAILABLE);
    chat_reply(old, &mut reply, "The previous login is still unavailable.").await;
    daemon.stop().await;
    upstream.abort();
}
