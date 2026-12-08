use super::*;

#[tokio::test]
async fn desktop_credentials_require_fresh_native_consent_on_the_original_session() {
    const SAMPLE: &str = "simulated-desktop-sample";
    const ROTATED: &str = "rotated-desktop-sample";
    const INGRESS: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const HEADER: &str = "x-metheus-desktop-https-ingress";
    const NATIVE: &str = "native-consent-fixture";
    const PROOF: &str = "x-metheus-native-credential";
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    use crate::{BOOTSTRAP_KEY, MODEL, settings_command};
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut launch = settings_command(&db, &provider);
    launch
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("METHEUS_DESKTOP_HTTPS_INGRESS_TOKEN", INGRESS);
    let daemon = Daemon::launch(launch).await;
    crate::host_tools::set_permissions(
        &daemon,
        json!({"mode":"run_all", "alwaysAsk":[], "allowWithoutAsking":[]}),
    )
    .await;
    let client = http_client();
    let digest = ring::digest::digest(&ring::digest::SHA256, NATIVE.as_bytes());
    let owner = pair_exchange(&daemon, &client, "Mac mini", Some(digest.as_ref())).await;
    assert_eq!(owner["nativeCredentialEnrolled"], true);
    assert!(!owner.to_string().contains(NATIVE));
    assert!(owner.get("nativeCredentialDigest").is_none());
    let owner = owner["token"].as_str().unwrap();
    let other = pair(&daemon, &client, "Sender").await;
    let vault = format!("{}/settings/credential-vault", daemon.url);
    let credential = settings_json(
        client
            .post(&vault)
            .bearer_auth(owner)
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
    // Simulate the header the TLS proxy sets on its loopback hop. Native tests cover HTTPS.
    let connect = |trusted: bool, proof: Option<&str>| {
        let request = client
            .get(format!("{url}?credentials=true"))
            .bearer_auth(owner)
            .header(
                HEADER,
                if trusted {
                    INGRESS
                } else {
                    "untrusted-fixture"
                },
            );
        match proof {
            Some(proof) => request.header(PROOF, proof),
            None => request,
        }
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
    let approve = |session: &Value, request: &Value, token: &str, proof: Option<&str>| {
        let request = client
            .post(format!(
                "{url}/{}/{}/authorize",
                session.as_str().unwrap(),
                request["id"].as_str().unwrap()
            ))
            .bearer_auth(token)
            .header(HEADER, INGRESS);
        match proof {
            Some(proof) => request.header(PROOF, proof),
            None => request,
        }
        .send()
    };
    let submit = |session: &Value, request: &Value, outcome: Value| {
        client
            .post(format!(
                "{url}/{}/{}",
                session.as_str().unwrap(),
                request["id"].as_str().unwrap()
            ))
            .bearer_auth(owner)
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

    for (index, trusted, proof) in [(1, false, Some(NATIVE)), (5, true, None)] {
        let response = connect(trusted, proof).await.unwrap();
        assert_eq!(response.headers()["cache-control"], "no-store");
        let mut local = ReplyStream::new(response);
        local.expect("ready").await;
        let mut reply = ReplyStream::new(send().await.unwrap());
        tool(provider.next().await, index, "desktop_shell", args.clone()).await;
        let result = provider.next().await;
        assert!(latest_result(&result).contains("pair the Target Device again over HTTPS"));
        chat_reply(
            result,
            &mut reply,
            "This pairing cannot deliver credentials.",
        )
        .await;
        next_tool(&mut activity, "desktop_shell", "running").await;
        next_tool(&mut activity, "desktop_shell", "failed").await;
    }

    let mut desktop = ReplyStream::new(connect(true, Some(NATIVE)).await.unwrap());
    let session = desktop.expect("ready").await["session"].clone();
    let mut reply = ReplyStream::new(send().await.unwrap());
    tool(provider.next().await, 2, "desktop_shell", args.clone()).await;
    let denied = desktop.expect("request").await;
    assert_proposal(&denied);
    for (token, proof) in [
        (owner, None),
        (other.as_str(), Some(NATIVE)),
        (owner, Some("wrong-fixture")),
    ] {
        let response = approve(&session, &denied, token, proof).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.bytes().await.unwrap().is_empty());
    }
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
    let response = approve(&session, &denied, owner, Some(NATIVE))
        .await
        .unwrap();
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
    assert_eq!(client.patch(format!("{vault}/{handle}")).bearer_auth(owner)
        .json(&json!({"revision":credential["revision"], "fields":[{"name":"sample", "value":ROTATED}]}))
        .send().await.unwrap().status(), StatusCode::OK);
    let response = approve(&session, &stale, owner, Some(NATIVE))
        .await
        .unwrap();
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
    let mut replacement = ReplyStream::new(connect(true, Some(NATIVE)).await.unwrap());
    let new_session = replacement.expect("ready").await["session"].clone();
    for session in [&session, &new_session] {
        let response = approve(session, &pending, owner, Some(NATIVE))
            .await
            .unwrap();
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
    let insecure = client
        .post(format!(
            "{url}/{}/{}/authorize",
            new_session.as_str().unwrap(),
            fresh["id"].as_str().unwrap()
        ))
        .bearer_auth(owner)
        .header(PROOF, NATIVE)
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(insecure.status(), StatusCode::NOT_FOUND);
    assert!(insecure.bytes().await.unwrap().is_empty());
    let current = client
        .get(format!("{vault}/{handle}"))
        .bearer_auth(owner)
        .send()
        .await
        .unwrap();
    assert!(settings_json(current, StatusCode::OK).await["lastUsedAt"].is_null());
    let response = approve(&new_session, &fresh, owner, Some(NATIVE))
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap(), json!([ROTATED]));
    let current = client
        .get(format!("{vault}/{handle}"))
        .bearer_auth(owner)
        .send()
        .await
        .unwrap();
    assert!(settings_json(current, StatusCode::OK).await["lastUsedAt"].is_string());
    let response = approve(&new_session, &fresh, owner, Some(NATIVE))
        .await
        .unwrap();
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
        let notification = global.until("device_notification").await;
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
