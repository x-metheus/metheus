use super::super::settings_json;
use super::*;
use metheus_protocol::target_device::CredentialPayload;

#[tokio::test]
async fn desktop_credentials_require_fresh_native_consent_on_the_original_session() {
    credential_delivery(Some(crate::https::Https::new())).await;
}

#[tokio::test]
async fn remote_http_refuses_credentials_even_with_native_proof_and_forwarded_https() {
    credential_delivery(None).await;
}

async fn credential_delivery(tls: Option<crate::https::Https>) {
    const SAMPLE: &str = "simulated-desktop-sample";
    const ROTATED: &str = "rotated-desktop-sample";
    const NATIVE: &str = "native-consent-fixture";
    const PROOF: &str = "x-metheus-native-credential";
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    use crate::{BOOTSTRAP_KEY, MODEL, settings_command};
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let mut launch = settings_command(&db, &provider);
    let origin = if let Some(tls) = &tls {
        tls.configure(&mut launch, directory.path());
        tls.url()
    } else {
        let address = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        launch.arg("--remote-listen").arg(address.to_string());
        format!("http://{address}")
    };
    launch
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_AGENT_MODEL", MODEL);
    let daemon = Daemon::launch(launch).await;
    crate::host_tools::set_permissions(
        &daemon,
        json!({"mode":"run_all", "alwaysAsk":[], "allowWithoutAsking":[]}),
    )
    .await;
    let client =
        crate::versioned_client(tls.as_ref().map_or_else(crate::http_client_builder, |tls| {
            tls.client().timeout(crate::DEADLINE)
        }));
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
    let alternate = settings_json(
        client
            .post(&vault)
            .bearer_auth(owner)
            .json(&json!({
                "kind":"custom", "name":"Alternate fixture",
                "fields":[{"name":"sample", "label":"Sample", "value":SAMPLE}]
            }))
            .send()
            .await
            .unwrap(),
        StatusCode::CREATED,
    )
    .await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let url = format!("{origin}/api/desktop-tools");
    let plaintext = format!("{}/api/desktop-tools", daemon.url);
    let connect = |endpoint: &str, proof: Option<&str>| {
        let mut request = client
            .get(format!("{endpoint}?credentials=true"))
            .bearer_auth(owner);
        if endpoint.starts_with("http://") {
            request = request
                .header("forwarded", "proto=https")
                .header("x-forwarded-proto", "https");
        }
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
    let command = json!({"command":"printf sample", "cwd":"Documents", "timeout_secs":30});
    let mut args = command.clone();
    args["device"] = json!("Mac mini");
    args["credentials"] = json!([{"handle":handle, "field":"sample"}]);
    let approve = |session: &Value, request: &Value, token: &str, proof: Option<&str>| {
        let mut authorization = client
            .post(format!(
                "{url}/{}/{}/authorize",
                session.as_str().unwrap(),
                request["id"].as_str().unwrap()
            ))
            .bearer_auth(token);
        if let Some(confirmation) = request["confirmation"].as_str() {
            authorization = authorization.header("x-metheus-native-confirmation", confirmation);
        }
        match proof {
            Some(proof) => authorization.header(PROOF, proof),
            None => authorization,
        }
        .send()
    };
    let submit = |session: &Value, request: &Value, outcome: Execution| {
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
    let complete = || Execution::Completed {
        output: ContentItem::Text {
            text: "fixture approved".into(),
        }
        .into(),
    };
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

    let insecure = if tls.is_some() { &plaintext } else { &url };
    for (index, endpoint, proof) in [(1, insecure, Some(NATIVE)), (5, &url, None)] {
        let response = connect(endpoint, proof).await.unwrap();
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
    }

    if tls.is_none() {
        return;
    }
    let mut desktop = ReplyStream::new(connect(&url, Some(NATIVE)).await.unwrap());
    let session = desktop.expect("ready").await["session"].clone();
    let mut reply = ReplyStream::new(send().await.unwrap());
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "desktop_shell").await;
    assert!(!latest_result(&call).contains(handle));
    for private in [SAMPLE, ROTATED, NATIVE] {
        assert!(!call.body.to_string().contains(private));
    }
    tool(call, 2, "desktop_shell", args.clone()).await;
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
        submit(&session, &denied, Execution::Denied {})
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

    let mut reply = ReplyStream::new(send().await.unwrap());
    tool(provider.next().await, 3, "desktop_shell", args.clone()).await;
    let original = desktop.expect("request").await;
    assert_proposal(&original);
    let response = approve(&session, &original, owner, Some(NATIVE))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .json::<CredentialPayload>()
            .await
            .unwrap()
            .into_values()[0]
            .as_str(),
        SAMPLE
    );

    // Reconnect after releasing credentials and before reporting any result.
    let mut replacement = ReplyStream::new(connect(&url, Some(NATIVE)).await.unwrap());
    let new_session = replacement.expect("ready").await["session"].clone();
    let call = provider.next().await;
    assert!(latest_result(&call).contains("outcome_unknown"));
    let mut distinct = args.clone();
    distinct["credentials"][0]["handle"] = alternate["handle"].clone();
    tool(call, 9, "desktop_shell", distinct).await;
    let alternate_request = replacement.expect("request").await;
    assert_eq!(alternate_request["arguments"], command);
    assert_eq!(
        alternate_request["credentialDetail"]["credentialLabels"],
        json!(["Alternate fixture"])
    );
    assert!(alternate_request.get("confirmation").is_none());
    assert_eq!(
        submit(&new_session, &alternate_request, Execution::Denied {})
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));
    let mut equivalent = args.clone();
    equivalent["timeout_secs"] = json!(30.0);
    tool(call, 4, "desktop_shell", equivalent).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("outcome_unknown"));
    tool(call, 6, "desktop_shell", args.clone()).await;
    let stale = replacement.expect("request").await;
    assert_proposal(&stale);
    assert_eq!(stale["outcomeUnknown"], true);
    assert_eq!(client.patch(format!("{vault}/{handle}")).bearer_auth(owner)
        .json(&json!({"revision":credential["revision"], "fields":[{"name":"sample", "value":ROTATED}]}))
        .send().await.unwrap().status(), StatusCode::OK);
    let response = approve(&new_session, &stale, owner, Some(NATIVE))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(response.bytes().await.unwrap().is_empty());
    let call = provider.next().await;
    assert!(latest_result(&call).contains("credential changed"));

    tool(call, 7, "desktop_shell", args.clone()).await;
    let fresh = replacement.expect("request").await;
    assert_proposal(&fresh);
    assert_eq!(fresh["outcomeUnknown"], true);
    assert_ne!(fresh["id"], stale["id"]);
    let response = approve(&session, &fresh, owner, Some(NATIVE))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(response.bytes().await.unwrap().is_empty());
    let insecure = client
        .post(format!(
            "{plaintext}/{}/{}/authorize",
            new_session.as_str().unwrap(),
            fresh["id"].as_str().unwrap()
        ))
        .bearer_auth(owner)
        .header(PROOF, NATIVE)
        .header(
            "x-metheus-native-confirmation",
            fresh["confirmation"].as_str().unwrap(),
        )
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(insecure.status(), StatusCode::NOT_FOUND);
    assert!(insecure.bytes().await.unwrap().is_empty());
    let response = approve(&new_session, &fresh, owner, Some(NATIVE))
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .json::<CredentialPayload>()
            .await
            .unwrap()
            .into_values()[0]
            .as_str(),
        ROTATED
    );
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
    chat_reply(
        provider.next().await,
        &mut reply,
        "The desktop command completed.",
    )
    .await;

    let mut reply = ReplyStream::new(send().await.unwrap());
    tool(provider.next().await, 8, "desktop_shell", args).await;
    let pending = replacement.expect("request").await;
    assert_proposal(&pending);
    // Change the fixture key after the request enters the pending state.
    std::fs::write(directory.path().join("metheus-vault-test.key"), [0; 32]).unwrap();
    let response = approve(&new_session, &pending, owner, Some(NATIVE))
        .await
        .unwrap();
    assert_eq!(
        settings_json(response, StatusCode::SERVICE_UNAVAILABLE).await["code"],
        "vault_ciphertext_unreadable"
    );
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Verify the original key and the Vault backup."));
    assert_eq!(
        submit(&new_session, &pending, complete())
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    chat_reply(call, &mut reply, "Credential Vault protection failed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn desktop_scheduled_credentials_fail_actionably_without_a_native_request() {
    use crate::scheduled_tasks::{chat_tool, wait_for_failures};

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
    for (index, mode) in ["normal", "read_only"].into_iter().enumerate() {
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
        let call = unavailable(&mut provider, call, "desktop_shell").await;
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
        assert_eq!(notification["destination"], "scheduled_tasks");
        assert!(notification.get("toolId").is_none());
        let failures = wait_for_failures(&daemon, &client, bot, index + 1).await;
        assert_eq!(failures[0]["task"], plan);
        assert_eq!(failures[0]["settingsShortcut"], "credentials");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), desktop.next())
                .await
                .is_err()
        );
    }
    daemon.stop().await;
}
