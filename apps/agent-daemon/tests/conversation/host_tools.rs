#[path = "host_tools/credentials.rs"]
mod credentials;

use std::fs;
use std::path::{Path, PathBuf};

use metheus_protocol::{PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::tool_discovery_search::load_native;
use super::{
    Daemon, Provider, ProviderCall, ReplyStream, SETTINGS_TOKEN, bot_id, chat_reply, daemon_home,
    http_client, provision_settings, put_settings, settings_command, timeline_items,
    timeline_position, unauthenticated_client,
};

const TOOLS: [&str; 4] = ["read", "edit", "write", "shell"];

fn require_filtered_environment(command: &str) -> String {
    let mut script = String::new();
    for name in metheus_credential_redaction::PROVIDER_CREDENTIAL_ENV
        .into_iter()
        .chain([
            metheus_daemon_instance::MANAGED_SHUTDOWN_TOKEN_ENV,
            metheus_daemon_instance::MANAGED_SESSION_PATH_ENV,
        ])
    {
        #[cfg(unix)]
        script.push_str(&format!("test -z \"${{{name}+x}}\" || exit 29\n"));
        #[cfg(windows)]
        script.push_str(&format!("if (Test-Path Env:{name}) {{ exit 29 }}\n"));
    }
    script.push_str(command);
    script
}

fn workspace(directory: &Path) -> PathBuf {
    let work = directory.join("workspace");
    fs::create_dir(&work).unwrap();
    work
}

pub(super) async fn start(directory: &Path, provider: &Provider) -> (Daemon, PathBuf) {
    start_for_model(directory, provider, super::MODEL).await
}

pub(super) async fn start_for_model(
    directory: &Path,
    provider: &Provider,
    model: &str,
) -> (Daemon, PathBuf) {
    let (daemon, work) = start_automatic(directory, provider, model).await;
    set_permissions(&daemon, json!({"version": 1, "rules": []})).await;
    (daemon, work)
}

pub(super) async fn start_automatic(
    directory: &Path,
    provider: &Provider,
    model: &str,
) -> (Daemon, PathBuf) {
    let work = workspace(directory);
    let db = directory.join("conversation/.metheus/metheus.sqlite3");
    provision_settings(&db);
    let configured = serde_json::to_string(&work).unwrap();
    fs::write(
        daemon_home(&db).join("config.toml"),
        format!(
            "listen_port = 0\nworkspace = {configured}\n{}",
            super::VAULT_FIXTURE_CONFIG,
        ),
    )
    .unwrap();
    let mut command = settings_command(&db, provider);
    command
        .env("METHEUS_AGENT_MODEL", model)
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY)
        .env("ANTHROPIC_API_KEY", "fixture-anthropic-key")
        .env("BRAVE_API_KEY", "fixture-brave-key")
        .env("TAVILY_API_KEY", "fixture-tavily-key")
        .env(
            metheus_daemon_instance::MANAGED_SHUTDOWN_TOKEN_ENV,
            "fixture-shutdown-token",
        )
        .env(
            metheus_daemon_instance::MANAGED_SESSION_PATH_ENV,
            directory.join("managed-session.json"),
        );
    let daemon = Daemon::launch(command).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    (daemon, work)
}

pub(super) async fn set_permissions(daemon: &Daemon, settings: Value) {
    let response = http_client()
        .put(format!("{}/settings/bot-permissions", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&settings)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap(), settings);
}

#[tokio::test]
async fn host_tools_use_the_flag_then_environment_then_config() {
    let client = http_client();
    let mut provider = Provider::start().await;
    for (config, env, flag, expected) in [
        (false, None, None, "no_match"),
        (false, Some("true"), None, "loaded"),
        (true, Some("false"), None, "no_match"),
        (true, Some("true"), Some("--host-tools=false"), "no_match"),
        (false, Some("false"), Some("--host-tools=true"), "loaded"),
        (false, Some("false"), Some("--host-tools"), "loaded"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join(".metheus/metheus.sqlite3");
        let mut command = Daemon::command(&db, &provider);
        fs::write(
            daemon_home(&db).join("config.toml"),
            format!(
                "listen_port = 0\nhost_tools_enabled = {config}\n{}",
                super::VAULT_FIXTURE_CONFIG
            ),
        )
        .unwrap();
        command
            .env("METHEUS_AGENT_MODEL", super::MODEL)
            .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY)
            .args(flag);
        if let Some(value) = env {
            command.env("METHEUS_HOST_TOOLS", value);
        }
        let daemon = Daemon::launch(command).await;
        let bot = daemon.create(&client).await;
        let mut stream = send(&daemon, &client, &bot, "Check host shell availability.").await;
        let call = provider.next().await;
        let (call, result) = super::scheduled_tasks::discovery::search(
            &mut provider,
            call,
            "shell",
            json!({"query":"shell", "target":"shell", "source":"builtin"}),
        )
        .await;
        assert_eq!(result["status"], expected, "{config}, {env:?}, {flag:?}");
        chat_reply(call, &mut stream, "Checked.").await;
        daemon.stop().await;
    }
}

#[tokio::test]
async fn host_tools_default_to_automatic_review() {
    let directory = tempfile::tempdir().unwrap();
    let provider = Provider::start().await;
    let (daemon, _) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(&daemon, json!({"version": 1, "rules": []})).await;
    let client = http_client();
    let url = format!("{}/settings/bot-permissions", daemon.url);
    let response = client
        .get(&url)
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"version": 1, "rules": []})
    );
    daemon.stop().await;
}

pub(super) async fn approval(events: &mut ReplyStream) -> Value {
    tokio::time::timeout(super::DEADLINE, async {
        loop {
            let (name, value) = events.next().await.expect("Conversation stream stays open");
            if name == "approval" {
                return value;
            }
        }
    })
    .await
    .expect("Conversation publishes the approval")
}

pub(super) async fn pair(daemon: &Daemon, client: &Client, name: &str) -> String {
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
    let device: Value = client
        .post(format!("{}/api/pairing/exchange", daemon.url))
        .json(&json!({"code": code["code"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    device["token"].as_str().unwrap().to_owned()
}

const AUTHORIZED: &str = r#"{"rule":"no_match","request_authorization":"authorized"}"#;
pub(super) const NO_MATCH: &str = r#"{"rule":"no_match","request_authorization":"uncertain"}"#;

pub(super) async fn review(provider: &mut Provider, response: &str) -> Value {
    let reviewer = provider.next().await;
    let system = reviewer.body["messages"][0]["content"].to_string();
    assert!(system.contains("Bot approval reviewer"), "{system}");
    assert!(reviewer.body["tools"].is_null() || reviewer.body["tools"] == json!([]));
    let content = &reviewer.last_message()["content"];
    let input: Value = serde_json::from_str(
        content
            .as_str()
            .or_else(|| content[0]["text"].as_str())
            .unwrap(),
    )
    .unwrap();
    reviewer.text(response).await;
    input
}

#[tokio::test]
async fn library_save_keeps_its_original_authority_when_a_steer_withdraws_consent()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        start_automatic(dir.path(), &provider, super::FULL_CONTEXT_MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    fs::write(workspace.join("report.txt"), "Private draft")?;
    let client = http_client();
    let token = pair(&daemon, &client, "Reviewer").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let mut events = daemon.events(&client, bot, 0).await;
    let request = "Save a copy of report.txt in the Library.";
    let mut reply = ReplyStream::new(daemon.send(&client, bot, request).await);
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "library_save").await;
    call.tools(&[(
        "archive",
        "library_save",
        json!({"mode":"snapshot", "path":"report.txt"}),
    )])
    .await;
    let stale = provider.next().await;
    let withdrawal = "Don't save the report after all.";
    let _follow_up = daemon.send(&client, bot, withdrawal).await;
    stale.text(AUTHORIZED).await;
    let input = review(&mut provider, r#"{"rule":"no_match","request_authorization":"authorized","later_instruction":"explicit_revocation"}"#).await;
    assert_eq!(input["original_authorization_basis"][0]["text"], request);
    assert_eq!(input["subsequent_messages"][0]["text"], withdrawal);
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["reason"]["code"], "approval_request_unverified");
    let wait = events.until("chat_wait").await;
    assert_eq!(
        wait["rootBlockers"],
        json!([{"kind":"approval", "requestId":pending["id"]}])
    );
    let url = format!("{}/bots/{bot}", daemon.url);
    let id = pending["id"].as_str().unwrap();
    client
        .post(format!("{url}/approvals/{id}"))
        .bearer_auth(&token)
        .json(&json!({"decision":"deny"}))
        .send()
        .await?
        .error_for_status()?;
    chat_reply(provider.next().await, &mut reply, "No copy saved.").await;
    let page: Value = client
        .get(format!("{url}/library"))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["items"], json!([]));
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn library_save_reviews_a_one_time_copy_without_publishing_an_attachment()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        start_automatic(dir.path(), &provider, super::FULL_CONTEXT_MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    fs::create_dir(workspace.join("reports"))?;
    let original = workspace.join("reports/Budget.md");
    fs::write(&original, "Coriander allocation 750 EUR")?;
    let client = http_client();
    let token = pair(&daemon, &client, "Archivist").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let mut events = daemon.events(&client, bot, 0).await;
    let request = "Keep a one-time copy of reports/Budget.md in your Library.";
    let mut reply = ReplyStream::new(daemon.send(&client, bot, request).await);
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "library_save").await;
    let args = json!({"mode":"snapshot", "path":"reports/Budget.md"});
    call.tools(&[("archive", "library_save", args.clone())])
        .await;
    let input = review(&mut provider, AUTHORIZED).await;
    assert_eq!(input["request"], request);
    assert_eq!(input["proposed_call"]["tool"], "library_save");
    assert_eq!(input["proposed_call"]["place"], "bot_computer");
    assert_eq!(input["proposed_call"]["arguments"], args);
    assert!(!input.to_string().contains("Coriander"));
    assert_eq!(approval(&mut events).await["status"], "allowed");
    let call = provider.next().await;
    let result: Value = serde_json::from_str(latest_result(&call))?;
    let id = serde_json::from_value(result["document_id"].clone())?;
    assert_eq!(result["title"], "Budget.md");
    // A retry of the same request still requires review, but owns one snapshot.
    call.tools(&[("retry", "library_save", args)]).await;
    review(&mut provider, AUTHORIZED).await;
    assert_eq!(approval(&mut events).await["status"], "allowed");
    let call = provider.next().await;
    assert_eq!(serde_json::from_str::<Value>(latest_result(&call))?, result);
    fs::write(&original, "Replacement 900 EUR")?;
    let item = super::attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
    assert_eq!(item["item"]["origin"], "workspace_snapshot");
    assert_eq!(item["item"]["storage_mode"], "private_asset");
    assert_eq!(item["item"]["title"], "Budget.md");
    assert!(item["item"]["source_uri"].is_null());
    fs::remove_file(&original)?;
    let call = load_native(&mut provider, call, "library_search").await;
    call.tools(&[("find", "library_search", json!({"query":"Coriander"}))])
        .await;
    let call = provider.next().await;
    let found: Value = serde_json::from_str(latest_result(&call))?;
    assert_eq!(found["hits"].as_array().unwrap().len(), 1);
    assert_eq!(found["hits"][0]["document_id"], json!(id));
    assert!(
        found["hits"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("750 EUR")
    );
    call.text("Archived.").await;
    let committed = reply.until("committed").await;
    assert!(
        committed["attachments"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    assert_eq!(
        daemon.read(&client, bot).await["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    daemon.stop().await;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let url = format!("{}/bots/{bot}", daemon.url);
    let item = super::attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
    assert_eq!(item["item"]["document_revision"], 1);
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot, "What was the saved allocation?")
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "library_read").await;
    call.tools(&[("verify", "library_read", json!({"document_id":id}))])
        .await;
    let call = provider.next().await;
    let saved: Value = serde_json::from_str(latest_result(&call))?;
    assert!(
        saved["chunks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Coriander allocation 750 EUR")
    );
    chat_reply(call, &mut reply, "Verified the saved copy.").await;
    fs::write(&original, "User's new document")?;
    client.delete(&url).send().await?.error_for_status()?;
    daemon.stop().await;
    assert_eq!(fs::read_to_string(&original)?, "User's new document");
    Ok(())
}

#[tokio::test]
async fn automatic_review_uses_the_shared_workspace_and_accepts_one_paired_response() {
    const REQUEST: &str = "Read shared.txt, then write the checked result.";
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) =
        start_automatic(directory.path(), &provider, super::FULL_CONTEXT_MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    fs::write(work.join("shared.txt"), "shared by both Bots").unwrap();
    let client = super::unauthenticated_client();
    let sender = pair(&daemon, &client, "Originating desktop").await;
    let responder = pair(&daemon, &client, "Responding desktop").await;
    let first = create_bot(&daemon, &client).await;
    let second = create_bot(&daemon, &client).await;
    for bot in [&first, &second] {
        let id = bot_id(bot);
        let url = format!("{}/bots/{id}", daemon.url);
        let follow = |token: &str| {
            client
                .get(format!("{url}/events"))
                .bearer_auth(token)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
                .send()
        };
        let mut events = ReplyStream::new(follow(&sender).await.unwrap());
        let mut reply = ReplyStream::new(
            client
                .post(format!("{url}/messages"))
                .bearer_auth(&sender)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
                .json(&json!({"text": REQUEST}))
                .send()
                .await
                .unwrap(),
        );
        tool(
            provider.next().await,
            1,
            "read",
            json!({"target":"bot_computer", "path": "shared.txt"}),
        )
        .await;
        let input = review(&mut provider, AUTHORIZED).await;
        assert_eq!(input["request"], REQUEST);
        assert_eq!(input["proposed_call"]["arguments"]["path"], "shared.txt");
        let continued = provider.next().await;
        assert!(latest_result(&continued).contains("shared by both Bots"));
        let read = approval(&mut events).await;
        assert_eq!(read["status"], "allowed");
        assert_eq!(read["bot"], id);
        assert_eq!(read["reason"]["code"], "approval_request_authorized");

        if bot == &first {
            let mut peer_events = ReplyStream::new(follow(&responder).await.unwrap());
            assert_eq!(approval(&mut peer_events).await, read);
            tool(
                continued,
                2,
                "write",
                json!({"target":"bot_computer", "path": "verified.txt", "content": "verified"}),
            )
            .await;
            let input = review(&mut provider, NO_MATCH).await;
            assert!(input["proposed_call"]["arguments"].get("content").is_none());
            assert_eq!(input["proposed_call"]["arguments"]["content_omitted"], true);
            let pending = approval(&mut events).await;
            assert_eq!(approval(&mut peer_events).await, pending);
            assert_eq!(pending["status"], "pending");
            assert_eq!(pending["botName"], first["name"]);
            assert_eq!(pending["tool"], "write");
            assert_eq!(pending["target"]["kind"], "bot_computer");
            pending["target"]["id"]
                .as_str()
                .unwrap()
                .parse::<uuid::Uuid>()
                .unwrap();
            assert!(
                pending["operation"]
                    .as_str()
                    .unwrap()
                    .contains("verified.txt")
            );
            assert!(!work.join("verified.txt").exists());
            let approval_id = pending["id"].as_str().unwrap();
            let respond = |bot, token: Option<&str>| {
                let request = client
                    .post(format!("{}/bots/{bot}/approvals/{approval_id}", daemon.url))
                    .json(&json!({"decision": "approve"}));
                match token {
                    Some(token) => request
                        .bearer_auth(token)
                        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION),
                    None => request,
                }
                .send()
            };
            assert_eq!(
                respond(id, None).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                respond(bot_id(&second), Some(&responder))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::CONFLICT
            );
            let (one, two) =
                tokio::join!(respond(id, Some(&responder)), respond(id, Some(&responder)));
            let mut statuses = [one.unwrap().status(), two.unwrap().status()];
            statuses.sort();
            assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);
            let resolved = approval(&mut events).await;
            assert_eq!(approval(&mut peer_events).await, resolved);
            assert_eq!(resolved["id"], pending["id"]);
            assert_eq!(resolved["status"], "allowed");
            assert_eq!(resolved["resolution"]["code"], "approval_approved_in_chat");
            let continued = provider.next().await;
            assert_eq!(
                fs::read_to_string(work.join("verified.txt")).unwrap(),
                "verified"
            );
            chat_reply(continued, &mut reply, "Work completed.").await;
        } else {
            chat_reply(continued, &mut reply, "Shared file read.").await;
        }
    }
    daemon.stop().await;
}

#[tokio::test]
async fn unified_review_enforces_rules_and_expires_approvals_on_permission_changes() {
    const OLD_TEXT: &str = "private existing text";
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_automatic(directory.path(), &provider, super::MODEL).await;
    let rules = json!({
        "version": 1,
        "rules": [
            "Always ask before changing a sensitive file.",
            "Allow writing the exact text 'verified' to results.txt."
        ]
    });
    set_permissions(&daemon, rules.clone()).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let url = format!("{}/bots/{id}", daemon.url);
    let mut events = daemon.events(&client, id, 0).await;
    let mut reply = send(&daemon, &client, &bot, "Write 'verified' to results.txt.").await;
    let main = provider.next().await;
    tool(
        main,
        1,
        "write",
        json!({"target":"bot_computer", "path": "results.txt", "content": "verified"}),
    )
    .await;
    let input = review(&mut provider, AUTHORIZED).await;
    assert_eq!(
        input["saved_rules"],
        json!([
            "Always ask before changing a sensitive file.",
            "Allow writing the exact text 'verified' to results.txt."
        ])
    );
    assert_eq!(
        input["original_authorization_basis"][0]["text"],
        "Write 'verified' to results.txt."
    );
    assert_eq!(input["subsequent_messages"], json!([]));
    assert_eq!(input["proposed_call"]["arguments"]["content"], "verified");
    let allowed = approval(&mut events).await;
    assert_eq!(allowed["status"], "allowed");
    assert_eq!(allowed["reason"]["code"], "approval_request_authorized");
    let mut next = provider.next().await;
    assert_eq!(
        fs::read_to_string(work.join("results.txt")).unwrap(),
        "verified"
    );

    for (index, response, reason) in [
        (
            2,
            r#"{"rule":"match","request_authorization":"authorized"}"#,
            "approval_rule_matched",
        ),
        (
            3,
            r#"{"rule":"match","request_authorization":"authorized"}"#,
            "approval_rule_matched",
        ),
        (
            4,
            r#"{"rule":"uncertain","request_authorization":"authorized"}"#,
            "approval_rule_uncertain",
        ),
        (
            6,
            r#"{"rule":"no_match","request_authorization":"uncertain"}"#,
            "approval_request_unverified",
        ),
        (
            5,
            "the reviewer output was malformed",
            "approval_review_unavailable",
        ),
    ] {
        if index == 2 {
            tool(
                next,
                index,
                "edit",
                json!({"target":"bot_computer", "path": "results.txt", "edits": [
                    {"old_text": OLD_TEXT, "new_text": "verified", "replace_all": true},
                    {"old_text": "verified", "new_text": OLD_TEXT}
                ]}),
            )
            .await;
            let input = review(&mut provider, response).await;
            let edit = &input["proposed_call"]["arguments"]["edits"][0];
            assert_eq!(edit["old_text_omitted"], true);
            assert_eq!(edit["new_text"], "verified");
            assert_eq!(edit["replace_all"], true);
            assert!(edit.get("old_text").is_none());
            let second = &input["proposed_call"]["arguments"]["edits"][1];
            assert_eq!(second["replace_all"], false);
            assert_eq!(second["new_text_omitted"], true);
            assert!(!input.to_string().contains(OLD_TEXT));
        } else {
            tool(
                next,
                index,
                "read",
                json!({"target":"bot_computer", "path": "results.txt"}),
            )
            .await;
            review(&mut provider, response).await;
        }
        let pending = approval(&mut events).await;
        assert_eq!(pending["status"], "pending", "{pending}");
        assert_eq!(pending["reason"]["code"], reason, "{pending}");
        let call = pending["id"].as_str().unwrap();
        let deny = || {
            client
                .post(format!("{url}/approvals/{call}"))
                .bearer_auth(SETTINGS_TOKEN)
                .json(&json!({"decision": "deny"}))
                .send()
        };
        if index == 5 {
            set_permissions(
                &daemon,
                json!({
                    "version": 1, "rules": ["Changed rule"]
                }),
            )
            .await;
            assert_eq!(deny().await.unwrap().status(), StatusCode::CONFLICT);
            let stale = approval(&mut events).await;
            assert_eq!(stale["id"], pending["id"]);
            assert_eq!(stale["status"], "stale");
            assert_eq!(stale["resolution"]["code"], "approval_settings_changed");
        } else {
            assert_eq!(deny().await.unwrap().status(), StatusCode::ACCEPTED);
            let denied = approval(&mut events).await;
            assert_eq!(denied["id"], pending["id"]);
            assert_eq!(denied["status"], "denied");
            assert_eq!(denied["resolution"]["code"], "approval_denied_in_chat");
        }
        next = provider.next().await;
        assert!(latest_result(&next).contains("denied or its approval expired"));
    }
    chat_reply(next, &mut reply, "The verification write completed.").await;
    let before_restart = daemon.snapshot(&client, id).await;
    let decision = timeline_items(&before_restart)
        .iter()
        .find(|item| {
            item["kind"] == "approval"
                && item["approval"]["status"] == "denied"
                && item["approval"]["resolution"]["code"] == "approval_denied_in_chat"
        })
        .expect("the approval decided in Chat is in the Timeline");
    assert_eq!(decision["settled"], true);
    daemon.stop().await;

    let daemon = Daemon::launch(settings_command(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
    ))
    .await;
    let saved: Value = client
        .get(format!("{}/settings/bot-permissions", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["rules"], json!(["Changed rule"]));
    let restored = daemon.snapshot(&client, id).await;
    assert!(
        timeline_items(&restored).contains(decision),
        "the same decided approval and position survive a restart"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn chat_admitted_during_review_invalidates_the_decision_but_keeps_manual_approval_live() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(
        &daemon,
        json!({"version":1, "rules":["Allow writes to log.txt."]}),
    )
    .await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let first = "Write a note to log.txt";
    let second = "Don't write the confidential note.";
    let mut reply = send(&daemon, &client, &bot, first).await;
    tool(
        provider.next().await,
        1,
        "write",
        json!({"target":"bot_computer", "path":"log.txt", "content":"confidential"}),
    )
    .await;
    let stale = provider.next().await;
    assert!(
        stale.body["messages"][0]["content"]
            .to_string()
            .contains("Bot approval reviewer")
    );
    let _withdrawal = send(&daemon, &client, &bot, second).await;
    stale.text(AUTHORIZED).await;
    let input = review(&mut provider, r#"{"rule":"no_match","request_authorization":"authorized","later_instruction":"explicit_revocation"}"#).await;
    assert_eq!(
        input["original_authorization_basis"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(input["original_authorization_basis"][0]["text"], first);
    assert_eq!(input["subsequent_messages"][0]["text"], second);
    assert_eq!(input["proposed_call"]["arguments"]["content_omitted"], true);
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["reason"]["code"], "approval_request_unverified");
    let _third = send(&daemon, &client, &bot, "Show a preview instead.").await;
    let decision = client
        .post(format!(
            "{}/bots/{id}/approvals/{}",
            daemon.url,
            pending["id"].as_str().unwrap()
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision":"deny"}))
        .send()
        .await
        .unwrap();
    assert_eq!(decision.status(), StatusCode::ACCEPTED);
    assert_eq!(approval(&mut events).await["status"], "denied");
    assert!(!work.join("log.txt").exists());
    let mut next = provider.next().await;
    if !next.body.to_string().contains("Show a preview instead.") {
        next.text("The write was denied.").await;
        next = provider.next().await;
    }
    assert!(next.body.to_string().contains("Show a preview instead."));
    chat_reply(next, &mut reply, "No file was written.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn scheduled_read_sharing_the_chat_origin_has_its_own_review_and_no_root_blocker() {
    use super::scheduled_tasks::{chat_tool, webhooks::Webhook};
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    for path in ["now.txt", "build.txt"] {
        fs::write(work.join(path), "fixture").unwrap();
    }
    let text = "Read now.txt now. On each webhook read build.txt.";
    let (_chat, call, saved) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        text,
        json!({"action":"create", "name":"Build", "instructions":"Read build.txt.",
            "trigger":{"kind":"webhook"}, "evidence":text, "permissionMode":"normal"}),
    )
    .await;
    let webhook = Webhook::from_plan(&daemon, &client, id, &saved["plan"]).await;
    let call = load_native(&mut provider, call, "read").await;
    tool(
        call,
        1,
        "read",
        json!({"target":"bot_computer", "path":"now.txt"}),
    )
    .await;
    let foreground = review(&mut provider, NO_MATCH).await;
    assert_eq!(foreground["original_authorization_basis"][0]["text"], text);
    let root = approval(&mut events).await;
    assert_eq!(root["status"], "pending");
    webhook.accept(&daemon, &client, &json!({"build":1})).await;
    let run = provider.next().await;
    let run = load_native(&mut provider, run, "read").await;
    tool(
        run,
        2,
        "read",
        json!({"target":"bot_computer", "path":"build.txt"}),
    )
    .await;
    let scheduled = review(&mut provider, NO_MATCH).await;
    assert_eq!(scheduled["request"], text);
    assert!(
        scheduled.get("original_authorization_basis").is_none(),
        "{scheduled}"
    );
    assert!(scheduled.get("subsequent_messages").is_none());
    let background = approval(&mut events).await;
    assert_eq!(background["status"], "pending");
    assert_ne!(root["id"], background["id"]);
    let _correction = send(&daemon, &client, &bot, "Skip the immediate read.").await;
    let wait = events.until("chat_wait").await;
    assert_eq!(
        wait["rootBlockers"],
        json!([{"kind":"approval", "requestId":root["id"]}])
    );
    assert_eq!(daemon.snapshot(&client, id).await["chatWait"], wait);
    daemon.stop().await;
}

#[tokio::test]
async fn paired_desktops_share_approval_work_cursors_and_chat_wait() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    let client = unauthenticated_client();
    let token = pair(&daemon, &client, "Review desktop").await;
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let url = format!("{}/bots/{id}", daemon.url);
    let get = |path: &str, version: u32| {
        client
            .get(format!("{url}{path}"))
            .bearer_auth(&token)
            .header(PROTOCOL_VERSION_HEADER, version)
    };
    for path in ["", "/events"] {
        let response = get(path, PROTOCOL_VERSION - 1).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let problem = response.json::<Value>().await.unwrap();
        assert_eq!(problem["code"], "protocol_version_mismatch");
        assert_eq!(problem["protocolVersion"], PROTOCOL_VERSION);
    }

    let mut live = daemon.events(&client, id, 0).await;
    let mut reply = send(&daemon, &client, &bot, "Prepare a note.").await;
    tool(
        provider.next().await,
        1,
        "write",
        json!({"target":"bot_computer", "path":"note.txt", "content":"draft"}),
    )
    .await;
    review(&mut provider, NO_MATCH).await;
    let pending = approval(&mut live).await;
    assert_eq!(pending["status"], "pending");
    let _follow_up = send(&daemon, &client, &bot, "Show me the draft first.").await;
    let wait = live.until("chat_wait").await;
    assert_eq!(live.cursor, None);
    assert_eq!(wait["messageCount"], 1);
    assert_eq!(
        wait["rootBlockers"],
        json!([{"kind":"approval", "requestId":pending["id"]}])
    );

    let snapshot = daemon.snapshot(&client, id).await;
    assert_eq!(snapshot["chatWait"], wait);
    assert_eq!(snapshot["provisional"], json!([]));
    let cursor = snapshot["cursor"].as_str().unwrap();
    let mut streams = Vec::new();
    for path in ["", "/events"] {
        let response = get(path, PROTOCOL_VERSION + 1).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }
    let paired = get("", PROTOCOL_VERSION)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(paired, snapshot);
    let mut stream = ReplyStream::new(
        get("/events", PROTOCOL_VERSION)
            .header(metheus_protocol::conversation::CATCH_UP_HEADER, "1")
            .header("Last-Event-ID", cursor)
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(stream.expect("chat_wait").await, wait);
    assert_eq!(stream.cursor, None);
    assert_eq!(stream.expect("caught_up").await, Value::Null);
    assert_eq!(stream.cursor, None);
    streams.push(stream);
    let decision = client
        .post(format!(
            "{url}/approvals/{}",
            pending["id"].as_str().unwrap()
        ))
        .bearer_auth(&token)
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .json(&json!({"decision":"deny"}))
        .send()
        .await
        .unwrap();
    assert_eq!(decision.status(), StatusCode::ACCEPTED);
    let next = provider.next().await;
    assert!(next.body.to_string().contains("Show me the draft first."));
    chat_reply(next, &mut reply, "No file was written.").await;
    let mut expected = None;
    for mut stream in streams {
        let denied = stream.expect("approval").await;
        assert_eq!(denied["id"], pending["id"]);
        assert_eq!(denied["status"], "denied");
        let denied_cursor = stream.cursor.unwrap();
        assert!(denied_cursor > cursor.parse::<i64>().unwrap());
        let mut numbered = vec![denied_cursor];
        let mut cleared = false;
        let mut committed = false;
        while !committed || !cleared {
            let (event, data) = stream.next().await.unwrap();
            if event == "chat_wait" {
                assert_eq!(stream.cursor, None);
                cleared = data.is_null();
            } else if !committed {
                numbered.push(stream.cursor.unwrap());
                committed = event == "committed";
            }
        }
        assert_eq!(&numbered, expected.get_or_insert_with(|| numbered.clone()));
    }
    assert!(!work.join("note.txt").exists());
    daemon.stop().await;
}

#[tokio::test]
async fn unified_review_requires_a_valid_conflict_check_for_ordered_chat() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut reply = send(&daemon, &client, &bot, "Write alpha").await;
    let held = provider.next().await;
    let _second = send(&daemon, &client, &bot, "beta should be a preview only.").await;
    held.text("Checking.").await;
    for (index, response, reason) in [
        (
            1,
            r#"{"rule":"no_match","request_authorization":"authorized","later_instruction":"explicit_conflict"}"#,
            "approval_request_unverified",
        ),
        (2, AUTHORIZED, "approval_review_unavailable"),
        (
            3,
            r#"{"rule":"no_match","request_authorization":"authorized","later_instruction":"no_conflict"}"#,
            "approval_request_authorized",
        ),
    ] {
        let path = format!("ordered-{index}.txt");
        let content = if index == 3 { "alpha" } else { "alphabeta" };
        tool(
            provider.next().await,
            index,
            "write",
            json!({"target":"bot_computer", "path":path, "content":content}),
        )
        .await;
        let input = review(&mut provider, response).await;
        let original = input["original_authorization_basis"].as_array().unwrap();
        assert_eq!(original.len(), 2);
        assert_eq!(original[0]["text"], "Write alpha");
        assert_eq!(original[1]["text"], "beta should be a preview only.");
        assert_eq!(input["subsequent_messages"], json!([]));
        let event = approval(&mut events).await;
        assert_eq!(event["reason"]["code"], reason);
        if index == 3 {
            assert_eq!(event["status"], "allowed");
            assert_eq!(input["proposed_call"]["arguments"]["content"], "alpha");
        } else {
            assert_eq!(input["proposed_call"]["arguments"]["content_omitted"], true);
            assert_eq!(event["status"], "pending");
            let decision = client
                .post(format!(
                    "{}/bots/{id}/approvals/{}",
                    daemon.url,
                    event["id"].as_str().unwrap()
                ))
                .bearer_auth(SETTINGS_TOKEN)
                .json(&json!({"decision":"deny"}))
                .send()
                .await
                .unwrap();
            assert_eq!(decision.status(), StatusCode::ACCEPTED);
            assert_eq!(approval(&mut events).await["status"], "denied");
            assert!(!work.join(path).exists());
        }
    }
    chat_reply(provider.next().await, &mut reply, "Wrote only alpha.").await;
    assert_eq!(
        fs::read_to_string(work.join("ordered-3.txt")).unwrap(),
        "alpha"
    );
    daemon.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_approval_cannot_dispatch_after_the_workspace_path_changes() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    let first = work.join("first.txt");
    let second = work.join("second.txt");
    fs::write(&first, "fixture").unwrap();
    fs::write(&second, "fixture").unwrap();
    let alias = work.join("alias.txt");
    std::os::unix::fs::symlink(&first, &alias).unwrap();
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let mut events = daemon.events(&client, bot_id(&bot), 0).await;
    let mut reply = send(&daemon, &client, &bot, "Edit the first fixture.").await;
    tool(
        provider.next().await,
        1,
        "edit",
        json!({"target":"bot_computer", "path": "alias.txt", "edits": [
            {"old_text": "fixture", "new_text": "changed"}
        ]}),
    )
    .await;
    review(&mut provider, NO_MATCH).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert!(pending["operation"].as_str().unwrap().contains("first.txt"));
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&second, &alias).unwrap();
    let response = client
        .post(format!(
            "{}/bots/{}/approvals/{}",
            daemon.url,
            bot_id(&bot),
            pending["id"].as_str().unwrap()
        ))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision": "approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let stale = approval(&mut events).await;
    assert_eq!(stale["id"], pending["id"]);
    assert_eq!(stale["status"], "stale");
    let continued = provider.next().await;
    assert_eq!(fs::read_to_string(first).unwrap(), "fixture");
    assert_eq!(fs::read_to_string(second).unwrap(), "fixture");
    chat_reply(continued, &mut reply, "The file selection changed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn pending_approval_expires_after_restart() {
    check_expired_approval(false).await;
}

#[tokio::test]
async fn a_pending_approval_for_a_retired_operation_cannot_be_approved_after_upgrade() {
    check_expired_approval(true).await;
}

async fn check_expired_approval(retired: bool) {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let _reply = send(&daemon, &client, &bot, "Write a fixture note.").await;
    tool(
        provider.next().await,
        1,
        "write",
        json!({"target":"bot_computer", "path": "note.txt", "content": "fixture"}),
    )
    .await;
    review(&mut provider, NO_MATCH).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    let cursor = events.cursor.unwrap();
    daemon.stop().await;

    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    if retired {
        let connection = rusqlite::Connection::open(&db).unwrap();
        assert_eq!(connection.execute(
            "UPDATE pending_bot_approvals SET event = json_set(event, '$.tool', 'retired_write', '$.target', 'Laptop')", []
        ).unwrap(), 1);
    }
    let daemon = Daemon::launch(settings_command(&db, &provider)).await;
    let mut events = daemon.events(&client, id, cursor).await;
    let stale = approval(&mut events).await;
    if retired {
        assert_eq!(stale["tool"], "retired_write");
    }
    assert_eq!(stale["id"], pending["id"]);
    assert_eq!(stale["status"], "stale");
    assert_eq!(
        stale["resolution"]["code"],
        "approval_interrupted_by_restart"
    );
    let call = pending["id"].as_str().unwrap();
    let response = client
        .post(format!("{}/bots/{id}/approvals/{call}", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision": "approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(!work.join("note.txt").exists());
    daemon.stop().await;
}

#[tokio::test]
async fn timeline_pages_without_gaps_and_surfaces_an_older_pending_approval() {
    const PAGE_SIZE: usize = 30;
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let _reply = daemon.send(&client, id, "Write the sample note.").await;
    tool(
        provider.next().await,
        1,
        "write",
        json!({"target":"bot_computer", "path": "note.txt", "content": "sample"}),
    )
    .await;
    review(&mut provider, NO_MATCH).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    let initial = daemon.snapshot(&client, id).await;
    let older = timeline_items(&initial);
    let approval_item = older
        .iter()
        .find(|item| item["kind"] == "approval")
        .expect("approval is initially in the newest page");
    assert_eq!(approval_item["approval"], pending);
    assert_eq!(approval_item["settled"], false);

    // Keep the approval pending while new user messages are admitted behind it.
    let messages: Vec<_> = (1..=PAGE_SIZE + 2)
        .map(|n| format!("Sample note {n}."))
        .collect();
    for text in &messages {
        assert_eq!(
            daemon.send(&client, id, text).await.status(),
            StatusCode::OK
        );
    }
    let snapshot = daemon.snapshot(&client, id).await;
    let newest = timeline_items(&snapshot);
    assert_eq!(newest.len(), PAGE_SIZE);
    assert_eq!(snapshot["hasEarlier"], true);
    assert!(
        snapshot["unsettled"]
            .as_array()
            .unwrap()
            .contains(approval_item)
    );
    let before = newest[0]["position"].as_str().unwrap();
    let page: Value = client
        .get(format!(
            "{}/bots/{id}/timeline?before={before}&limit={PAGE_SIZE}",
            daemon.url
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["hasEarlier"], false);
    let earlier = timeline_items(&page);
    assert_eq!(&earlier[..older.len()], older);
    let ordered: Vec<_> = earlier
        .iter()
        .chain(newest)
        .map(timeline_position)
        .collect();
    assert!(
        ordered.windows(2).all(|pair| pair[0] < pair[1]),
        "positions are strictly increasing across both pages: {ordered:?}"
    );
    let history: Vec<_> = earlier[older.len()..]
        .iter()
        .chain(newest)
        .map(|item| item["message"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(history, messages);
    daemon.stop().await;
}

fn assert_shell_card(card: &Value, command: &str, timeout_secs: u64) {
    let (header, script) = card["operation"]
        .as_str()
        .unwrap()
        .split_once('\n')
        .unwrap();
    assert!(!header.contains("(timeout "), "{header}");
    assert_eq!(
        card["display"],
        json!({"kind":"host_shell", "timeoutSecs":timeout_secs})
    );
    assert_eq!(script, command);
}

#[tokio::test]
async fn root_host_shell_refuses_long_commands_before_dispatch_and_accepts_the_limit() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let mut reply = send(&daemon, &client, &bot, "Append a marker.").await;
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "shell").await;
    let mut input =
        json!({"target":"bot_computer", "command":APPEND_FIXTURE, "timeout_secs":601.0});
    tool(call, 1, "shell", input.clone()).await;
    let refused = provider.next().await;
    let feedback = latest_result(&refused);
    assert!(
        feedback.contains("600") && feedback.contains("Subagent"),
        "{feedback}"
    );
    assert!(!work.join("report.txt").exists());

    input["timeout_secs"] = json!(600);
    tool(refused, 2, "shell", input).await;
    let completed = provider.next().await;
    assert_eq!(fs::read_to_string(work.join("report.txt")).unwrap(), "x");
    chat_reply(completed, &mut reply, "Appended.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn scheduled_host_shell_can_extend_the_default_to_two_hours() {
    use super::scheduled_tasks::webhooks::Webhook;

    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let webhook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let mut events = daemon.events(&client, id, 0).await;
    webhook.accept(&daemon, &client, &json!({"build":5})).await;
    let first = provider.next().await;
    let mut call = load_native(&mut provider, first, "shell").await;
    for (index, (requested, expected)) in [(None, 600), (Some(7200), 7200)].into_iter().enumerate()
    {
        let mut input = json!({"target":"bot_computer", "command":APPEND_FIXTURE});
        if let Some(seconds) = requested {
            input["timeout_secs"] = json!(seconds);
        }
        tool(call, index, "shell", input).await;
        call = provider.next().await;
        assert_shell_card(&approval(&mut events).await, APPEND_FIXTURE, expected);
    }
    assert_eq!(fs::read_to_string(work.join("report.txt")).unwrap(), "xx");
    call.text("Build recorded.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn host_shell_review_and_approval_show_the_execution_timeout() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let mut events = daemon.events(&client, bot_id(&bot), 0).await;
    let mut reply = send(&daemon, &client, &bot, "Append two markers.").await;
    let first = provider.next().await;
    let mut call = load_native(&mut provider, first, "shell").await;
    for (index, (requested, expected)) in [(None, 600), (Some(15), 15)].into_iter().enumerate() {
        let mut input = json!({"target":"bot_computer", "command":APPEND_FIXTURE});
        if let Some(seconds) = requested {
            input["timeout_secs"] = json!(seconds);
        }
        tool(call, index, "shell", input).await;
        let review = review(&mut provider, AUTHORIZED).await;
        assert_eq!(
            review["proposed_call"]["arguments"]["timeout_secs"],
            expected
        );
        assert_shell_card(&approval(&mut events).await, APPEND_FIXTURE, expected);
        call = provider.next().await;
    }
    chat_reply(call, &mut reply, "Appended.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn invalid_writes_and_shell_calls_never_reach_approval_or_block_a_corrected_write() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let mut reply = send(&daemon, &client, &bot, "Write the report.").await;
    let mut call = provider.next().await;
    for (index, (name, input)) in [
        (
            "write",
            json!({"target":"bot_computer", "path":"", "content":"draft"}),
        ),
        (
            "write",
            json!({"target":"bot_computer", "path":"report\0.txt", "content":"draft"}),
        ),
        (
            "write",
            json!({"target":"bot_computer", "path":"report.txt", "content":42}),
        ),
        (
            "shell",
            json!({"target":"bot_computer", "command":APPEND_FIXTURE, "timeout_secs":0}),
        ),
        (
            "shell",
            json!({"target":"bot_computer", "command":APPEND_FIXTURE, "timeout_secs":1.5}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        tool(call, index, name, input).await;
        call = provider.next().await;
        assert!(!latest_result(&call).contains("outcome_unknown"));
    }
    let snapshot = daemon.snapshot(&client, bot_id(&bot)).await;
    assert!(
        timeline_items(&snapshot)
            .iter()
            .all(|item| item["kind"] != "approval")
    );
    assert!(!work.join("report.txt").exists());
    tool(
        call,
        6,
        "write",
        json!({"target":"bot_computer", "path":"report.txt", "content":"draft"}),
    )
    .await;
    chat_reply(provider.next().await, &mut reply, "Written.").await;
    assert_eq!(
        fs::read_to_string(work.join("report.txt")).unwrap(),
        "draft"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn invalid_edits_never_reach_approval_or_block_a_corrected_batch() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let report = work.join("report.txt");
    fs::write(&report, "draft\n").unwrap();
    let mut reply = send(&daemon, &client, &bot, "Publish the report.").await;
    let first = json!({"old_text": "draft", "new_text": "reviewed"});
    let invalid = [
        json!([first, {"old_text":"x\r\n", "new_text":"x\n"}]),
        json!([{"old_text":"", "new_text":"added"}]),
        json!([]),
        json!([{"old_text":"draft", "new_text":"published", "replace_all":"false"}]),
    ];
    let mut call = provider.next().await;
    for (index, edits) in invalid.into_iter().enumerate() {
        tool(
            call,
            index,
            "edit",
            json!({"target":"bot_computer", "path":"report.txt", "edits":edits}),
        )
        .await;
        call = provider.next().await;
        assert!(!latest_result(&call).contains("outcome_unknown"));
        assert_eq!(fs::read_to_string(&report).unwrap(), "draft\n");
    }
    let snapshot = daemon.snapshot(&client, bot_id(&bot)).await;
    assert!(
        timeline_items(&snapshot)
            .iter()
            .all(|item| item["kind"] != "approval")
    );
    tool(
        call,
        5,
        "edit",
        json!({"target":"bot_computer", "path":"report.txt", "edits":[
            first, {"old_text":"reviewed", "new_text":"published"}
        ]}),
    )
    .await;
    chat_reply(provider.next().await, &mut reply, "Published.").await;
    assert_eq!(fs::read_to_string(&report).unwrap(), "published\n");
    daemon.stop().await;
}

#[tokio::test]
async fn a_fresh_turn_selects_which_failed_host_operation_to_try_again() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let mut reply = send(&daemon, &client, &bot, "Update the calibration files.").await;
    let first = provider.next().await;
    let guidance = first.body["messages"][0]["content"][0]["text"]
        .as_str()
        .expect("provider receives Bot guidance");
    assert!(
        guidance.contains("verify external state or consult the user in Chat"),
        "{guidance}"
    );
    first
        .tools(&[
            (
                "write_sibling",
                "write",
                json!({"target":"bot_computer", "path": "sibling.txt", "content": "original write"}),
            ),
            (
                "edit_selected",
                "edit",
                json!({"target":"bot_computer", "path": "selected.txt", "edits": [
                    {"old_text": "old", "new_text": "draft"},
                    {"old_text": "draft", "new_text": "new", "replace_all": false}
                ]}),
            ),
        ])
        .await;
    provider
        .next()
        .await
        .tools(&[(
            "edit_other",
            "edit",
            json!({"target":"bot_computer", "path": "other.txt", "edits": [{"old_text": "old", "new_text": "new"}]}),
        )])
        .await;
    let continued = provider.next().await;
    chat_reply(
        continued,
        &mut reply,
        "Some calibration files were unavailable.",
    )
    .await;
    assert_eq!(
        fs::read_to_string(work.join("sibling.txt")).unwrap(),
        "original write"
    );
    let before_restart = daemon.snapshot(&client, id).await;
    assert!(timeline_items(&before_restart).iter().all(|item| matches!(
        item["kind"].as_str(),
        Some("message" | "approval" | "credential_request")
    )));
    daemon.stop().await;

    for name in ["selected.txt", "other.txt"] {
        fs::write(work.join(name), "old").unwrap();
    }
    fs::write(work.join("sibling.txt"), "keep me").unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let daemon = Daemon::start(&db, &provider).await;
    let restored = daemon.snapshot(&client, id).await;
    assert_eq!(timeline_items(&restored), timeline_items(&before_restart));
    let mut reply = send(&daemon, &client, &bot, "Update selected.txt only.").await;
    let edit = json!({"target":"bot_computer", "path":"selected.txt", "edits":[
        {"old_text":"old", "new_text":"draft", "replace_all":false},
        {"old_text":"draft", "new_text":"new"}
    ]});
    tool(provider.next().await, 4, "edit", edit.clone()).await;
    let refused = provider.next().await;
    assert!(latest_result(&refused).contains("outcome_unknown"));
    let mut events = daemon
        .events(
            &client,
            id,
            restored["cursor"].as_str().unwrap().parse().unwrap(),
        )
        .await;
    tool(refused, 5, "edit", edit).await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["outcomeUnknown"], true);
    assert_eq!(
        fs::read_to_string(work.join("selected.txt")).unwrap(),
        "old"
    );
    let approval_id = pending["id"].as_str().unwrap();
    let response = client
        .post(format!("{}/bots/{id}/approvals/{approval_id}", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision": "approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let continued = provider.next().await;
    assert_eq!(
        fs::read_to_string(work.join("selected.txt")).unwrap(),
        "new",
        "{}",
        latest_result(&continued)
    );
    chat_reply(continued, &mut reply, "The selected file is updated.").await;
    assert_eq!(fs::read_to_string(work.join("other.txt")).unwrap(), "old");
    assert_eq!(
        fs::read_to_string(work.join("sibling.txt")).unwrap(),
        "keep me"
    );
    daemon.stop().await;
}

async fn create_bot(daemon: &Daemon, client: &Client) -> Value {
    let created = client
        .post(format!("{}/bots", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"name": "Fixture"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    created.json().await.unwrap()
}

async fn send(daemon: &Daemon, client: &Client, bot: &Value, text: &str) -> ReplyStream {
    ReplyStream::new(
        client
            .post(format!("{}/bots/{}/messages", daemon.url, bot_id(bot)))
            .bearer_auth(SETTINGS_TOKEN)
            .json(&json!({"text": text}))
            .send()
            .await
            .unwrap(),
    )
}

#[tokio::test]
async fn host_tools_require_bearer_on_all_conversation_routes() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, _) = start(directory.path(), &provider).await;
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let id = bot_id(&bot);
    let bot_url = format!("{}/bots/{id}", daemon.url);
    let unauthenticated = unauthenticated_client();
    for (method, url, body) in [
        (
            Method::POST,
            format!("{}/bots", daemon.url),
            json!({"name": "Other"}),
        ),
        (Method::GET, bot_url.clone(), Value::Null),
        (Method::PATCH, bot_url.clone(), json!({"name": "Other"})),
        (
            Method::POST,
            format!("{bot_url}/messages"),
            json!({"text": "Create a fixture file."}),
        ),
        (
            Method::GET,
            format!("{bot_url}/attachments/{}", uuid::Uuid::nil()),
            Value::Null,
        ),
    ] {
        for token in [None, Some("incorrect-fixture-bearer")] {
            let mut request = unauthenticated.request(method.clone(), &url).json(&body);
            if let Some(token) = token {
                request = request.bearer_auth(token);
            }
            let response = request.send().await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {url}"
            );
            assert_eq!(response.headers()["www-authenticate"], "Bearer");
            assert_eq!(
                response.json::<Value>().await.unwrap()["code"],
                "device_pairing_required"
            );
        }
    }
    let conversation: Value = client
        .get(bot_url)
        .bearer_auth(SETTINGS_TOKEN)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conversation["bot"]["name"], "Fixture");
    assert_eq!(conversation["items"], json!([]));
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn host_tools_refuse_startup_with_a_corrupt_operator_token() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let mut command = Daemon::command(&db, &provider);
    let root = daemon_home(&db);
    fs::write(
        root.join("config.toml"),
        "listen_port = 0\nhost_tools_enabled = true\n",
    )
    .unwrap();
    fs::write(root.join("settings-token"), []).unwrap();
    let output = tokio::time::timeout(
        super::DEADLINE,
        tokio::task::spawn_blocking(move || command.output()),
    )
    .await
    .expect("daemon exits before listening")
    .unwrap()
    .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("settings_token_invalid"));
}

fn stable_target_from_live_prompt(call: &ProviderCall, name: &str) -> Option<String> {
    let body = call.body.to_string();
    let marker = format!(r#""name":"{name}""#);
    let escaped_marker = format!(r#"\"name\":\"{name}\""#);
    let (name_start, target_marker) = if let Some(start) = body.find(&marker) {
        (start, r#""target":""#)
    } else {
        (body.find(&escaped_marker)?, r#"\"target\":\""#)
    };
    let target_start = body[name_start..].find(target_marker)? + name_start + target_marker.len();
    let target_end = body[target_start..].find('"')? + target_start;
    let target = body[target_start..target_end].trim_end_matches('\\');
    Uuid::parse_str(target).ok().map(|_| target.to_owned())
}

pub(super) async fn tool(call: ProviderCall, index: usize, name: &str, mut args: Value) {
    if let Some(target) = args.get("target").and_then(Value::as_str)
        && !matches!(target, "bot_computer" | "bot-computer")
        && Uuid::parse_str(target).is_err()
        && let Some(stable_target) = stable_target_from_live_prompt(&call, target)
    {
        args["target"] = stable_target.into();
    }
    call.tools(&[(&format!("call_fixture_{index}"), name, args)])
        .await;
}

pub(super) fn latest_result(call: &ProviderCall) -> &str {
    call.chat_messages()
        .iter()
        .rfind(|message| message["role"] == "tool")
        .and_then(|message| message["content"].as_str())
        .expect("provider receives the latest Rig tool result")
}

#[cfg(unix)]
const SHELL_COMMAND: &str = "cat result.txt; printf 'stderr-marker\\n' >&2; exit 7";
#[cfg(windows)]
const SHELL_COMMAND: &str = "Get-Content -Raw -LiteralPath 'result.txt'; [Console]::Error.WriteLine('stderr-marker'); exit 7";
#[cfg(unix)]
const TIMEOUT_COMMAND: &str = "printf 'before-timeout\\n'; sleep 10";
#[cfg(windows)]
const TIMEOUT_COMMAND: &str = "[Console]::WriteLine('before-timeout'); Start-Sleep -Seconds 10";

#[cfg(unix)]
pub(super) const APPEND_FIXTURE: &str = "printf x >> report.txt";
#[cfg(windows)]
pub(super) const APPEND_FIXTURE: &str = "Add-Content -LiteralPath report.txt -Value x -NoNewline";

#[tokio::test]
async fn message_retry_continues_after_interim_reply_and_requires_confirmation_for_completed_write()
{
    let write = json!({"target":"bot_computer", "path":"report.txt", "content":"seedx"});
    let shell = json!({"target":"bot_computer", "command": APPEND_FIXTURE});
    let float_timeout = json!({"target":"bot_computer", "command": APPEND_FIXTURE, "timeout_secs": 30.0, "cwd":"./"});
    let integer_timeout =
        json!({"target":"bot_computer", "command": APPEND_FIXTURE, "timeout_secs": 30});
    let explicit_shell = json!({"target":"bot_computer", "command": APPEND_FIXTURE, "cwd": ".", "credentials": [], "timeout_secs": null, "purpose":"Recording the result"});
    let edit = json!({"target":"bot_computer", "path":"report.txt", "edits":[
        {"old_text":"seed", "new_text":"draft"},
        {"old_text":"draft", "new_text":"seedx"}
    ]});
    let explicit_edit = json!({"target":"bot_computer", "path":"report.txt", "edits":[
        {"old_text":"seed", "new_text":"draft", "replace_all":false},
        {"old_text":"draft", "new_text":"seedx", "replace_all":false}
    ]});
    for (restart, name, original, repeated) in [
        (true, "shell", &float_timeout, &integer_timeout),
        (true, "write", &write, &write),
        (false, "shell", &shell, &explicit_shell),
        (true, "shell", &explicit_shell, &shell),
        (false, "edit", &edit, &explicit_edit),
        (true, "edit", &explicit_edit, &edit),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let db = directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3");
        let mut provider = Provider::start().await;
        let (mut daemon, work) = start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
        let client = http_client();
        let bot = create_bot(&daemon, &client).await;
        let id = bot_id(&bot);
        let text = "Add the marker to the report.";
        let interim = "I’m adding the marker.";
        let report = work.join("report.txt");
        if name != "write" {
            fs::write(&report, "seed").unwrap();
        }
        let mut stream = send(&daemon, &client, &bot, text).await;
        let first = provider.next().await;
        first
            .text_and_tools(interim, &[("call_fixture_1", name, original.clone())])
            .await;
        let published = stream.expect("committed").await;
        assert_eq!(published["interim"], true);
        let held = provider.next().await;
        assert_eq!(fs::read_to_string(&report).unwrap(), "seedx");
        let message_id = daemon.read(&client, id).await["messages"][0]["id"]
            .as_i64()
            .unwrap();

        let expected = if restart {
            daemon.stop().await;
            drop((held, stream));
            let mut command = settings_command(&db, &provider);
            command
                .env("METHEUS_AGENT_MODEL", "gpt-4.1-mini")
                .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY);
            daemon = Daemon::launch(command).await;
            "turn_daemon_interrupted"
        } else {
            held.exhaust_retries(&mut provider).await;
            assert_eq!(
                stream.expect("error").await["code"],
                "turn_provider_unavailable"
            );
            "turn_provider_unavailable"
        };
        let snapshot = daemon.snapshot(&client, id).await;
        assert_eq!(
            timeline_items(&snapshot)[0]["work"]["problem"]["code"],
            expected
        );
        let retry = || {
            client
                .post(format!("{}/bots/{id}/work/{message_id}/retry", daemon.url))
                .bearer_auth(SETTINGS_TOKEN)
                .send()
        };
        let (one, two) = tokio::join!(retry(), retry());
        let mut statuses = [one.unwrap().status(), two.unwrap().status()];
        statuses.sort_unstable();
        assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);

        let call = provider.next().await;
        let history = call.chat_messages();
        assert_eq!(
            history
                .iter()
                .filter(|item| item["content"] == format!("[Input to resume]\n{text}"))
                .count(),
            1
        );
        assert_eq!(
            history
                .iter()
                .filter(|item| item["content"] == interim)
                .count(),
            1
        );
        let brief = call.last_message()["content"].as_str().unwrap();
        assert!(brief.contains("Continue the interrupted work"));
        assert!(brief.contains(&format!(
            "Completed external operations: {name} (Agent Daemon)"
        )));
        assert!(!brief.contains(APPEND_FIXTURE));
        assert!(!brief.contains("seedx"));
        let mut events = daemon.events(&client, id, 0).await;
        tool(call, 2, name, repeated.clone()).await;
        let pending = loop {
            let item = tokio::select! {
                item = events.until("item") => item,
                _ = provider.next() => panic!("repeated {name} continued without confirmation"),
            };
            let approval = &item["approval"];
            if approval["tool"] == name && approval["status"] == "pending" {
                break approval.clone();
            }
        };
        assert_eq!(pending["outcomeUnknown"], true);
        assert_eq!(fs::read_to_string(&report).unwrap(), "seedx");
        let approval = pending["id"].as_str().unwrap();
        let response = client
            .post(format!("{}/bots/{id}/approvals/{approval}", daemon.url))
            .bearer_auth(SETTINGS_TOKEN)
            .json(&json!({"decision": "deny"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let call = provider.next().await;
        call.text("The marker was already added.").await;
        loop {
            if events.until("committed").await["text"] == "The marker was already added." {
                break;
            }
        }
        assert_eq!(fs::read_to_string(&report).unwrap(), "seedx");
        assert_eq!(
            super::transcript(&daemon.read(&client, id).await),
            [
                ("user", text),
                ("assistant", interim),
                ("assistant", "The marker was already added."),
            ]
        );
        daemon.stop().await;
    }
}

#[tokio::test]
async fn host_tools_complete_a_confined_file_and_shell_workflow() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_for_model(directory.path(), &provider, "gpt-4.1-mini").await;
    let sample = work.join("sample.txt");
    fs::write(&sample, "initial sample\n").unwrap();
    let outside = directory.path().join("outside.txt");
    let client = http_client();
    let bot = create_bot(&daemon, &client).await;
    let mut reply = send(&daemon, &client, &bot, "Update the calibration samples.").await;
    let mut first = provider.next().await;
    for name in TOOLS {
        first = load_native(&mut provider, first, name).await;
    }

    tool(
        first,
        1,
        "read",
        json!({"target":"bot_computer", "path": "sample.txt"}),
    )
    .await;
    let read = provider.next().await;
    assert!(latest_result(&read).contains("initial sample"));
    tool(
        read,
        2,
        "edit",
        json!({"target":"bot_computer", "path": "sample.txt", "edits": [
            {"old_text": "initial sample", "new_text": "edited sample"}
        ]}),
    )
    .await;
    let edit = provider.next().await;
    assert_eq!(fs::read_to_string(&sample).unwrap(), "edited sample\n");
    tool(
        edit,
        3,
        "write",
        json!({"target":"bot_computer", "path": "sample.txt", "content": "replacement sample\n"}),
    )
    .await;
    let replaced = provider.next().await;
    assert_eq!(fs::read_to_string(&sample).unwrap(), "replacement sample\n");

    fs::write(&sample, "external update\n").unwrap();
    tool(
        replaced,
        4,
        "write",
        json!({"target":"bot_computer", "path": "sample.txt", "content": "stale replacement\n"}),
    )
    .await;
    let stale = provider.next().await;
    assert!(latest_result(&stale).contains("changed since"));
    assert_eq!(fs::read_to_string(&sample).unwrap(), "external update\n");
    tool(
        stale,
        5,
        "write",
        json!({"target":"bot_computer", "path": "sub/result.txt", "content": "command fixture\n"}),
    )
    .await;
    let created = provider.next().await;
    assert_eq!(
        fs::read_to_string(work.join("sub/result.txt")).unwrap(),
        "command fixture\n"
    );
    tool(
        created,
        6,
        "write",
        json!({"target":"bot_computer", "path": "../outside.txt", "content": "unauthorized creation\n"}),
    )
    .await;
    let outside_write = provider.next().await;
    assert!(latest_result(&outside_write).contains("is outside"));
    assert!(!outside.exists());
    fs::write(&outside, "outside Workspace").unwrap();
    #[cfg(unix)]
    let outside_path = {
        std::os::unix::fs::symlink(&outside, work.join("outside-link.txt")).unwrap();
        "outside-link.txt"
    };
    #[cfg(not(unix))]
    let outside_path = "../outside.txt";
    tool(
        outside_write,
        10,
        "read",
        json!({"target":"bot_computer", "path": outside_path}),
    )
    .await;
    let outside_read = provider.next().await;
    assert!(latest_result(&outside_read).contains("is outside"));
    tool(
        outside_read,
        11,
        "edit",
        json!({"target":"bot_computer", "path": outside_path, "edits": [
            {"old_text": "outside Workspace", "new_text": "updated"}
        ]}),
    )
    .await;
    let outside_edit = provider.next().await;
    assert!(latest_result(&outside_edit).contains("is outside"));
    assert_eq!(fs::read_to_string(outside).unwrap(), "outside Workspace");

    tool(
        outside_edit,
        7,
        "shell",
        json!({"target":"bot_computer", "command": require_filtered_environment(SHELL_COMMAND), "cwd": "sub", "credentials": []}),
    )
    .await;
    let ran = provider.next().await;
    let output = latest_result(&ran);
    assert_eq!(output.lines().last(), Some("[exit code 7]"));
    for expected in ["command fixture", "stderr-marker"] {
        assert!(
            output.contains(expected),
            "Missing {expected:?} in {output:?}"
        );
    }
    tool(
        ran,
        8,
        "shell",
        json!({"target":"bot_computer", "command": SHELL_COMMAND, "cwd": ".."}),
    )
    .await;
    let outside_cwd = provider.next().await;
    assert!(latest_result(&outside_cwd).contains("is outside"));
    tool(
        outside_cwd,
        9,
        "shell",
        json!({"target":"bot_computer", "command": TIMEOUT_COMMAND, "timeout_secs": 1}),
    )
    .await;
    let timed_out = provider.next().await;
    let output = latest_result(&timed_out);
    assert!(output.contains("before-timeout"), "{output:?}");
    assert!(output.contains("[timed out after 1s"), "{output:?}");
    chat_reply(timed_out, &mut reply, "Calibration checked.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn host_tools_read_forwards_the_image_as_a_multimodal_result() {
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
    use base64::{Engine, engine::general_purpose::STANDARD};

    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, work) = start_automatic(directory.path(), &provider, super::MODEL).await;
    set_permissions(
        &daemon,
        json!({"version": 1, "rules": ["Ask before every operation."]}),
    )
    .await;
    fs::write(work.join("pixel.png"), STANDARD.decode(PNG).unwrap()).unwrap();
    let client = http_client();
    put_settings(
        &client,
        &daemon,
        json!({
            "provider": "anthropic", "model": "claude-haiku-4-5", "apiKey": super::ANTHROPIC_KEY
        }),
        StatusCode::OK,
    )
    .await;
    let bot = create_bot(&daemon, &client).await;
    let mut reply = send(
        &daemon,
        &client,
        &bot,
        "Find the color of the fixture pixel.",
    )
    .await;
    let call = provider.next().await;
    call.assert_request(
        super::MESSAGES_PATH,
        "claude-haiku-4-5",
        super::ANTHROPIC_KEY,
    );
    assert!(super::scheduled_tasks::tool_definition(&call, "read").is_none());
    call.tools(&[(
        "toolu_fixture_read",
        "read",
        json!({"target":"bot_computer", "path":"pixel.png"}),
    )])
    .await;

    let reviewer = provider.next().await;
    reviewer.assert_request(
        super::MESSAGES_PATH,
        "claude-haiku-4-5",
        super::ANTHROPIC_KEY,
    );
    assert!(reviewer.body.to_string().contains("Bot approval reviewer"));
    reviewer.messages_reply(AUTHORIZED).await;
    let continued = provider.next().await;
    let result = continued.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|block| block["type"] == "tool_result")
        .expect("Anthropic receives the image read result");
    assert!(result.get("is_error").is_none());
    assert!(result["content"].as_array().unwrap().contains(&json!({
        "type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG}
    })));
    continued.messages_reply("Red.").await;

    assert_eq!(reply.expect("committed").await["text"], "Red.");
    daemon.stop().await;
}

pub(super) fn write_pixel(path: &Path) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let pixel = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
    fs::write(path, STANDARD.decode(pixel).unwrap()).unwrap();
}

pub(super) async fn decide_attachments(
    daemon: &Daemon,
    id: &str,
    events: &mut ReplyStream,
    paths: &Value,
    decision: &str,
) {
    let pending = approval(events).await;
    assert_eq!(pending["status"], "pending", "{pending}");
    assert_eq!(pending["target"]["kind"], "bot_computer");
    assert_eq!(
        pending["display"],
        json!({"kind":"workspace_attach", "paths":paths})
    );
    let approval_id = pending["id"].as_str().unwrap();
    let response = http_client()
        .post(format!("{}/bots/{id}/approvals/{approval_id}", daemon.url))
        .bearer_auth(SETTINGS_TOKEN)
        .json(&json!({"decision": decision}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(approval(events).await["id"], pending["id"]);
}

#[tokio::test]
async fn workspace_files_require_explicit_approval_and_replay_with_the_reply() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let workspace = workspace(directory.path());
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut command = settings_command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", super::MODEL)
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY)
        .env("METHEUS_HOST_TOOLS", "true")
        .arg("--workspace")
        .arg(&workspace);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    write_pixel(&workspace.join("first.png"));
    fs::write(workspace.join("cities.csv"), "city\n東京\n").unwrap();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut reply = ReplyStream::new(daemon.send(&client, id, "Attach both files.").await);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "attach_images").await;
    tool(
        call,
        1,
        "attach_images",
        json!({"paths": ["first.png", "cities.csv"]}),
    )
    .await;
    decide_attachments(
        &daemon,
        id,
        &mut events,
        &json!(["first.png", "cities.csv"]),
        "approve",
    )
    .await;
    let final_call = provider.next().await;
    assert!(latest_result(&final_call).contains("2 files"));
    let knowledge = rusqlite::Connection::open(db.with_file_name("knowledge.db")).unwrap();
    let snapshots = || {
        knowledge
            .query_row(
                "SELECT count(*) FROM documents JOIN document_messages USING(document_id)
             WHERE origin = 'bot_reply' AND storage_mode = 'private_asset'",
                [],
                |row| row.get::<_, usize>(0),
            )
            .unwrap()
    };
    assert_eq!(snapshots(), 0);
    fs::write(workspace.join("cities.csv"), "edited after approval").unwrap();
    fs::write(workspace.join("scratch.txt"), "unattached").unwrap();
    assert_eq!(
        super::transcript(&daemon.read(&client, id).await),
        [("user", "Attach both files.")]
    );
    final_call
        .chat(
            json!({"role": "assistant", "reasoning_content": "Both files are attached."}),
            "stop",
        )
        .await;
    let committed = reply.expect("committed").await;
    assert_eq!(committed["text"], "");
    let images = committed["attachments"].as_array().unwrap();
    let names: Vec<_> = images
        .iter()
        .map(|image| image["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["first.png", "cities.csv"]);
    assert_eq!(snapshots(), 2);
    assert_eq!(
        knowledge
            .query_row("SELECT count(*) FROM documents", [], |row| row
                .get::<_, usize>(0))
            .unwrap(),
        2,
        "scratch files never enter the Library"
    );
    fs::remove_file(workspace.join("cities.csv")).unwrap();
    assert_eq!(images[1]["mediaType"], "text/csv");
    let before_commit = reply.cursor.unwrap() - 1;
    let mut replay = daemon.events(&client, id, before_commit).await;
    assert_eq!(replay.expect("committed").await, committed);
    let message = super::committed_message(&committed);
    let item = replay.expect("item").await;
    assert_eq!(item["kind"], "message");
    assert_eq!(item["message"], message);
    assert_eq!(daemon.read(&client, id).await["messages"][1], message);

    let other = daemon.create(&client).await;
    for (file, mime) in images.iter().zip(["image/png", "text/csv"]) {
        let attachment = file["id"].as_str().unwrap();
        let other_id = bot_id(&other);
        assert_eq!(
            client
                .get(format!(
                    "{}/bots/{other_id}/attachments/{attachment}",
                    daemon.url
                ))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let response = client
            .get(format!("{}/bots/{id}/attachments/{attachment}", daemon.url))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(
            response.bytes().await.unwrap().as_ref(),
            if file["name"] == "cities.csv" {
                "city\n東京\n".as_bytes().to_vec()
            } else {
                fs::read(workspace.join("first.png")).unwrap()
            }
        );
    }
    client
        .delete(format!("{}/bots/{id}", daemon.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(snapshots(), 0);
    assert_eq!(
        knowledge
            .query_row("SELECT count(*) FROM library_assets", [], |row| row
                .get::<_, usize>(0))
            .unwrap(),
        0
    );
    assert!(workspace.join("first.png").is_file());
    assert!(workspace.join("scratch.txt").is_file());
    daemon.stop().await;
}

#[tokio::test]
async fn attach_images_rejects_unsafe_and_invalid_batches_and_enforces_the_reply_limit() {
    use super::scheduled_tasks::tool_definition;

    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let client = http_client();
    let disabled = Daemon::start(
        &directory.path().join("disabled/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = disabled.create(&client).await;
    let mut stream = ReplyStream::new(
        disabled
            .send(&client, bot_id(&bot), "Attach a chart.")
            .await,
    );
    let call = provider.next().await;
    assert!(tool_definition(&call, "read").is_none());
    let (call, result) = super::scheduled_tasks::discovery::search(
        &mut provider,
        call,
        "images",
        json!({"query":"attach_images"}),
    )
    .await;
    assert_eq!(result["status"], "no_match");
    assert!(tool_definition(&call, "attach_images").is_none());
    let call = load_native(&mut provider, call, "library_save").await;
    tool(call, 1, "attach_images", json!({"paths":["first.png"]})).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("attach_images"));
    chat_reply(call, &mut stream, "Workspace access is disabled.").await;
    disabled.stop().await;

    let (daemon, workspace) = start(directory.path(), &provider).await;
    let outside = directory.path().join("outside.png");
    write_pixel(&outside);
    write_pixel(&workspace.join("first.png"));
    write_pixel(&workspace.join("last.png"));
    fs::write(workspace.join("invalid.png"), "not an image").unwrap();
    let large = workspace.join("large.png");
    write_pixel(&large);
    fs::OpenOptions::new()
        .write(true)
        .open(large)
        .unwrap()
        .set_len(metheus_protocol::library::MAX_IMAGE_BYTES as u64 + 1)
        .unwrap();
    image::RgbImage::new(4097, 1)
        .save(workspace.join("wide.png"))
        .unwrap();
    let mut invalid = vec![
        (json!(["../outside.png"]), "relative file path"),
        (json!([outside]), "relative file path"),
        (
            json!(["https://images.example/chart.png"]),
            "relative file path",
        ),
        (
            json!(["first.png", "invalid.png"]),
            "invalid or unsupported",
        ),
        (json!(["large.png"]), "size limit"),
        (json!(["wide.png"]), "invalid or unsupported"),
    ];
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&outside, workspace.join("linked.png")).unwrap();
        symlink(directory.path(), workspace.join("linked-directory")).unwrap();
        invalid.extend([
            (json!(["linked.png"]), "without symlinks"),
            (json!(["linked-directory/outside.png"]), "without symlinks"),
        ]);
    }
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Attach local charts.").await);
    let mut call = provider.next().await;
    invalid.push((json!(["last.png"]), "denied"));
    for (index, (paths, error)) in invalid.into_iter().enumerate() {
        tool(call, index + 1, "attach_images", json!({"paths": paths})).await;
        if error != "relative file path" {
            let decision = if error == "denied" { "deny" } else { "approve" };
            decide_attachments(&daemon, id, &mut events, &paths, decision).await;
        }
        call = provider.next().await;
        assert!(
            latest_result(&call).contains(error),
            "{}",
            latest_result(&call)
        );
    }
    call.tools(&[
        (
            "batch",
            "attach_images",
            json!({"paths": vec!["first.png"; 19]}),
        ),
        ("last", "attach_images", json!({"paths": ["last.png"]})),
    ])
    .await;
    for paths in [json!(vec!["first.png"; 19]), json!(["last.png"])] {
        decide_attachments(&daemon, id, &mut events, &paths, "approve").await;
    }
    let call = provider.next().await;
    tool(call, 12, "attach_images", json!({"paths":["first.png"]})).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("at most 20"));
    let markdown = "![Remote chart](https://images.example/chart.png)";
    call.text(markdown).await;

    let committed = stream.expect("committed").await;
    assert_eq!(committed["text"], markdown);
    let attachments = committed["attachments"].as_array().unwrap();
    let names: Vec<_> = attachments
        .iter()
        .map(|image| image["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, [vec!["first.png"; 19], vec!["last.png"]].concat());
    let mut follow_up = ReplyStream::new(
        daemon
            .send(&client, id, "Which charts did you share?")
            .await,
    );
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "recall").await;
    call.tools(&[(
        "charts",
        "recall",
        json!({"message_id": committed["id"], "context_window": 0}),
    )])
    .await;
    let call = provider.next().await;
    let recalled: Value = serde_json::from_str(latest_result(&call)).unwrap();
    let links = recalled["messages"][0]["attachments"].as_array().unwrap();
    assert_eq!(links.len(), 20);
    assert!(links.iter().any(|link| link["title"] == "last.png"));
    chat_reply(call, &mut follow_up, "I shared twenty charts.").await;
    // The first file in a rejected batch was valid. It must not survive.
    let knowledge =
        rusqlite::Connection::open(directory.path().join("conversation/.metheus/knowledge.db"))
            .unwrap();
    assert_eq!(
        knowledge
            .query_row("SELECT count(*) FROM library_assets", [], |row| row
                .get::<_, usize>(0))
            .unwrap(),
        20
    );
    assert_eq!(
        knowledge
            .query_row("SELECT count(*) FROM documents", [], |row| row
                .get::<_, usize>(0))
            .unwrap(),
        20
    );
    daemon.stop().await;
}
