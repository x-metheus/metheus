use super::*;

#[tokio::test]
async fn desktop_credentials_require_fresh_native_consent_on_the_original_session() {
    const SAMPLE: &str = "simulated-desktop-sample";
    const ROTATED: &str = "rotated-desktop-sample";
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    // This fixture sets Bot Approval Rules to Run all.
    let (daemon, _) = start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
    let client = http_client();
    let owner = pair(&daemon, &client, "Mac mini").await;
    let other = pair(&daemon, &client, "Sender").await;
    let vault = format!("{}/settings/credential-vault", daemon.url);
    let credential = settings_json(
        client
            .post(&vault)
            .bearer_auth(&owner)
            .json(&json!({
                "kind":"custom", "name":"Sample fixture",
                "fields":[{"name":"sample", "label":"Sample", "value":SAMPLE}]
            }))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let handle = credential["handle"].as_str().unwrap();
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut activity = daemon.events(&client, bot, 0).await;
    let url = format!("{}/api/desktop-tools", daemon.url);
    // The paired client simulates the application protocol. Native tests cover the HTTPS gate.
    let connect = |credentials: bool| {
        client
            .get(format!("{url}?credentials={credentials}"))
            .bearer_auth(&owner)
            .send()
    };
    let send = || {
        client
            .post(format!("{}/bots/{bot}/messages", daemon.url))
            .bearer_auth(&other)
            .json(&json!({"text":"Run printf sample in Documents on Mac mini."}))
            .send()
    };
    let command = json!({"command":"printf sample", "cwd":"Documents"});
    let mut args = command.clone();
    args["device"] = json!("Mac mini");
    args["credentials"] = json!([{"handle":handle, "field":"sample"}]);
    let approve = |session: &Value, request: &Value, token: &str| {
        client
            .post(format!(
                "{url}/{}/{}/authorize",
                session.as_str().unwrap(),
                request["id"].as_str().unwrap()
            ))
            .bearer_auth(token)
            .send()
    };
    let submit = |session: &Value, request: &Value, outcome: Value| {
        client
            .post(format!(
                "{url}/{}/{}",
                session.as_str().unwrap(),
                request["id"].as_str().unwrap()
            ))
            .bearer_auth(&owner)
            .json(&outcome)
            .send()
    };
    let complete =
        || json!({"status":"completed", "output":[{"type":"text", "text":"fixture approved"}]});
    let assert_proposal = |request: &Value| {
        assert_eq!(request["arguments"], command);
        assert_eq!(
            request["credentialDetail"],
            json!({
                "credentialLabels":["Sample fixture"], "fieldNames":["sample"], "plaintextCommandAccess":true
            })
        );
        assert!(!request.to_string().contains(SAMPLE));
        assert!(!request.to_string().contains(ROTATED));
    };

    let mut local = ReplyStream::new(connect(false).await.unwrap());
    local.expect("ready").await;
    let mut reply = ReplyStream::new(send().await.unwrap());
    tool(provider.next().await, 1, "desktop_shell", args.clone()).await;
    let result = provider.next().await;
    assert!(latest_result(&result).contains("HTTPS"));
    chat_reply(result, &mut reply, "Credentials require HTTPS.").await;
    next_tool(&mut activity, "desktop_shell", "running").await;
    next_tool(&mut activity, "desktop_shell", "failed").await;

    let mut desktop = ReplyStream::new(connect(true).await.unwrap());
    let session = desktop.expect("ready").await["session"].clone();
    let mut reply = ReplyStream::new(send().await.unwrap());
    tool(provider.next().await, 2, "desktop_shell", args.clone()).await;
    let denied = desktop.expect("request").await;
    assert_proposal(&denied);
    let response = approve(&session, &denied, &other).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(response.bytes().await.unwrap().is_empty());
    assert_eq!(
        submit(&session, &denied, complete())
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        submit(&session, &denied, json!({"status":"denied"}))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let response = approve(&session, &denied, &owner).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(response.bytes().await.unwrap().is_empty());
    let result = provider.next().await;
    assert!(latest_result(&result).contains("denied"));
    chat_reply(result, &mut reply, "Denied on the Target Device.").await;
    next_tool(&mut activity, "desktop_shell", "running").await;
    next_tool(&mut activity, "desktop_shell", "failed").await;

    let mut reply = ReplyStream::new(send().await.unwrap());
    tool(provider.next().await, 3, "desktop_shell", args.clone()).await;
    let stale = desktop.expect("request").await;
    assert_proposal(&stale);
    assert_eq!(client.patch(format!("{vault}/{handle}")).bearer_auth(&owner)
        .json(&json!({"revision":credential["revision"], "fields":[{"name":"sample", "value":ROTATED}]}))
        .send().await.unwrap().status(), StatusCode::OK);
    let response = approve(&session, &stale, &owner).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(response.bytes().await.unwrap().is_empty());
    chat_reply(
        provider.next().await,
        &mut reply,
        "The credential was rotated.",
    )
    .await;
    next_tool(&mut activity, "desktop_shell", "running").await;
    next_tool(&mut activity, "desktop_shell", "failed").await;

    let mut reply = ReplyStream::new(send().await.unwrap());
    tool(provider.next().await, 4, "desktop_shell", args).await;
    let pending = desktop.expect("request").await;
    assert_proposal(&pending);
    let failed = next_tool(&mut activity, "desktop_shell", "running").await;
    let mut replacement = ReplyStream::new(connect(true).await.unwrap());
    let new_session = replacement.expect("ready").await["session"].clone();
    for session in [&session, &new_session] {
        let response = approve(session, &pending, &owner).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.bytes().await.unwrap().is_empty());
    }
    chat_reply(
        provider.next().await,
        &mut reply,
        "The desktop reconnected.",
    )
    .await;
    assert_eq!(
        next_tool(&mut activity, "desktop_shell", "interrupted").await,
        failed
    );
    let retry = failed.as_str().unwrap();
    assert_eq!(
        client
            .post(format!("{}/bots/{bot}/tools/{retry}/retry", daemon.url))
            .bearer_auth(&other)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let fresh = replacement.expect("request").await;
    assert_proposal(&fresh);
    assert_ne!(fresh["id"], pending["id"]);
    let response = approve(&new_session, &fresh, &owner).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap(), json!([ROTATED]));
    let response = approve(&new_session, &fresh, &owner).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(response.bytes().await.unwrap().is_empty());
    assert_eq!(
        submit(&new_session, &fresh, complete())
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    daemon.stop().await;
}

#[tokio::test]
async fn desktop_scheduled_credentials_fail_actionably_without_a_native_request() {
    use crate::scheduled_tasks::{chat_tool, tool_definition};

    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
    let client = http_client();
    let token = pair(&daemon, &client, "Mac mini").await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut desktop = ReplyStream::new(
        client
            .get(format!("{}/api/desktop-tools?credentials=true", daemon.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap(),
    );
    desktop.expect("ready").await;
    let mut global = ReplyStream::new(
        client
            .get(format!("{}/conversations/events", daemon.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap(),
    );
    global.expect("caught_up").await;

    let text = "Use a webhook to run a sample command on Mac mini.";
    for mode in ["normal", "read_only"] {
        let (mut reply, call, saved) = chat_tool(
        &daemon,
        &client,
        bot,
        &mut provider,
        text,
        json!({
            "action":"create", "name":format!("Desktop sample {mode}"), "instructions":text, "evidence":text,
            "trigger":{"kind":"webhook"}, "permissionMode":mode, "reportingMode":"new_findings"
        }),
    )
    .await;
        chat_reply(call, &mut reply, "The sample webhook is ready.").await;
        let plan = saved["plan"]["id"].as_str().unwrap();
        let hook = settings_json(
            client
                .get(format!(
                    "{}/bots/{bot}/scheduled-tasks/{plan}/webhook",
                    daemon.url
                ))
                .send()
                .await
                .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(
            client
                .post(format!("{}{}", daemon.url, hook["path"].as_str().unwrap()))
                .bearer_auth(hook["token"].as_str().unwrap())
                .json(&json!({"event":"sample"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::ACCEPTED
        );
        let call = provider.next().await;
        assert_eq!(
            tool_definition(&call, "desktop_shell").is_some(),
            mode == "normal"
        );
        tool(
            call,
            1,
            "desktop_shell",
            json!({
                "device":"Mac mini", "cwd":"Documents", "command":"printf sample",
                "credentials":[{"handle":"unused-fixture", "field":"sample"}]
            }),
        )
        .await;
        let refusal = provider.next().await;
        let feedback: Value = serde_json::from_str(latest_result(&refusal)).unwrap();
        assert_eq!(feedback["code"], "desktop_credential_approval_required");
        let message = feedback["message"].as_str().unwrap();
        assert!(message.contains("Desktop Settings") && message.contains("confirm Retry"));
        refusal.text(r#"{"findings":[]}"#).await;
        refusal.finish().await;
        let notification = tokio::time::timeout(crate::DEADLINE, async {
            loop {
                let (event, body) = global.next().await.expect("the paired feed must stay open");
                if event == "device_notification" {
                    break body;
                }
            }
        })
        .await
        .expect("the unsuccessful Run sends an actionable notification");
        assert_eq!(notification["kind"], "actionable_failure");
        assert_eq!(notification["bot"], bot);
        assert!(notification["toolId"].is_string());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), desktop.next())
                .await
                .is_err()
        );
    }
    daemon.stop().await;
}
