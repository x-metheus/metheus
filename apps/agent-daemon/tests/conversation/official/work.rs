use super::*;
use crate::host_tools::{approval, latest_result, set_permissions, tool};

const SHELL: &str = "bot_computer_shell";
const READ: &str = "bot_computer_read";
const WRITE: &str = "bot_computer_write";
const ATTACH: &str = "bot_computer_attach";
const NO_MATCH: &str = r#"{"always_ask":"no_match","allow_without_asking":"no_match"}"#;

#[tokio::test]
async fn approved_work_returns_the_artifact_only_to_the_originating_conversation() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let executor = Executor::start(&socket);
    artifact_flow(&db, &socket, Some(&executor)).await;
}

#[tokio::test]
#[ignore = "run deploy/agent-daemon/test_work.py IMAGE --conversation with an isolated image"]
async fn linux_executor_artifact() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = std::env::var_os("METHEUS_TEST_WORK_SOCKET").unwrap();
    artifact_flow(&db, Path::new(&socket), None).await;
}

#[tokio::test]
async fn loopback_commands_require_individual_approval_and_never_dispatch_a_shell_to_serve() {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("executor.sock");
    let executor = Executor::start(&socket);
    loopback_flow(&socket, Some(&executor)).await;
}

#[tokio::test]
#[ignore = "run deploy/agent-daemon/test_work.py IMAGE --conversation with an isolated image"]
async fn linux_executor_loopback() {
    let socket = std::env::var_os("METHEUS_TEST_WORK_SOCKET").unwrap();
    loopback_flow(Path::new(&socket), None).await;
}

async fn loopback_flow(socket: &Path, executor: Option<&Executor>) {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let fetch = "python -c 'import urllib.request; print(urllib.request.urlopen(\"http://127.0.0.1:18081/\", timeout=2).read().decode())'";
    for (command, decision, expected) in [
        ("http.server --version", "deny", "denied"),
        ("http.server start 18081", "approve", "127.0.0.1:18081"),
        ("http.server stop 18081", "deny", "denied"),
        (fetch, "approve", "Friday report"),
        ("http.server stop 18081", "approve", "Stopped"),
        ("http.server wsgi 18081", "deny", "denied"),
        ("http.server wsgi 18081", "approve", "127.0.0.1:18081"),
        (fetch, "approve", "visit 1"),
        (fetch, "approve", "visit 2"),
        ("http.server stop 18081", "approve", "Stopped"),
    ] {
        let request = format!("On the Bot Computer run {command} in projects/public.");
        let mut stream = ReplyStream::new(daemon.send(&client, id, &request).await);
        let first = provider.next().await;
        let call = load_native(&mut provider, first, SHELL).await;
        if let Some(executor) = executor {
            executor.reply.lock().unwrap()["result"] =
                json!({"kind":"shell","exit_code":0,"output":expected});
        }
        tool(
            call,
            1,
            SHELL,
            json!({"command":command,"cwd":"projects/public"}),
        )
        .await;
        let pending = decide(&daemon, id, &mut events, SHELL, decision).await;
        assert_eq!(pending["target"], "bot_computer");
        if command.ends_with("18081") {
            let description = pending["operation"].as_str().unwrap();
            assert!(description.contains("127.0.0.1:18081"), "{description}");
            if command.starts_with("http.server wsgi ") {
                assert!(description.contains("projects/public") && description.contains("wsgi.py"));
            }
        }
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains(expected),
            "{}",
            latest_result(&call)
        );
        chat_reply(call, &mut stream, "Checked the result.").await;
    }
    if let Some(executor) = executor {
        let actions = executor.actions.lock().unwrap();
        assert_eq!(actions.len(), 7);
        assert_eq!(actions[0]["op"], "serve");
        assert_eq!(actions[0]["cwd"], "projects/public");
        assert_eq!(actions[0]["port"], 18081);
        assert!(actions[0].get("command").is_none());
        assert_eq!(actions[1]["command"], fetch);
        assert_eq!(actions[2]["op"], "unserve");
        assert_eq!(actions[2]["port"], 18081);
        assert_eq!(actions[3]["op"], "wsgi");
        assert_eq!(actions[3]["cwd"], "projects/public");
        assert_eq!(actions[3]["port"], 18081);
        assert!(actions[3].get("command").is_none());
        assert_eq!(actions[6]["op"], "unserve");
    }
    daemon.stop().await;
}

#[tokio::test]
#[ignore = "run deploy/agent-daemon/test_work.py IMAGE --conversation with an isolated image"]
async fn linux_shared_login_keeps_project_work_in_its_own_conversation() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = std::env::var_os("METHEUS_TEST_WORK_SOCKET").unwrap();
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, Path::new(&socket)).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let b = daemon.create(&client).await;
    for (bot, project, task, other) in [
        (&a, "A", "invoice-381", "receipt-927"),
        (&b, "B", "receipt-927", "invoice-381"),
    ] {
        let id = bot_id(bot);
        let mut events = daemon.events(&client, id, 0).await;
        let request =
            format!("Run deskcheck task for {task} in projects/{project} on the Bot Computer.");
        let mut stream = ReplyStream::new(daemon.send(&client, id, &request).await);
        let first = provider.next().await;
        let loaded = load_native(&mut provider, first, SHELL).await;
        let args = json!({"command":"deskcheck task", "cwd":format!("projects/{project}")});
        tool(loaded, 1, SHELL, args).await;
        decide(&daemon, id, &mut events, SHELL, "approve").await;
        let call = provider.next().await;
        assert!(latest_result(&call).contains(&format!("alex compact {project} fresh")));
        let messages = call.body["messages"].to_string();
        assert!(messages.contains(task));
        assert!(!messages.contains(other));
        assert!(!messages.contains("deskcheck-secret-"));
        chat_reply(call, &mut stream, task).await;
    }
    let first = daemon.read(&client, bot_id(&a)).await;
    assert!(!first["messages"].to_string().contains("receipt-927"));
    daemon.stop().await;
}

async fn artifact_flow(db: &Path, socket: &Path, executor: Option<&Executor>) {
    let mut provider = Provider::start().await;
    let daemon = start(db, &provider, socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let stream = ReplyStream::new(daemon.send(&client, id, "Read statement.txt, write job.py, run python job.py and attach result.txt on the Bot Computer.").await);
    // The initiating client disconnects. A second paired stream can authorize
    // each step and receive the completed artifact on the same Conversation.
    drop(stream);
    let script = "open('result.txt','w').write('Friday')";
    let mut call = provider.next().await;
    for (index, (name, args, output, expected)) in [
        (
            READ,
            json!({"path":"statement.txt"}),
            json!({"kind":"read","content":"Invoice 14"}),
            "Invoice 14",
        ),
        (
            WRITE,
            json!({"path":"job.py","content":script}),
            json!({"kind":"write","bytes":script.len()}),
            "bytes",
        ),
        (
            SHELL,
            json!({"command":"python job.py","cwd":"."}),
            json!({"kind":"shell","exit_code":0,"output":""}),
            "exit_code",
        ),
        (
            ATTACH,
            json!({"path":"result.txt"}),
            json!({"kind":"attach","data":"RnJpZGF5"}),
            "Attached",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(executor) = executor {
            executor.reply.lock().unwrap()["result"] = output;
        }
        let loaded = load_native(&mut provider, call, name).await;
        if name == SHELL {
            let instructions = tool_definition(&loaded, SHELL).unwrap()["description"]
                .as_str()
                .unwrap();
            assert!(instructions.contains("CLI sign-ins"));
            assert!(instructions.contains("Verify the account"));
            assert!(instructions.contains("Takeover"));
            assert!(instructions.contains("fresh session"));
        }
        tool(loaded, index + 1, name, args.clone()).await;
        let event = if name == READ {
            let input = tokio::select! {
                input = review(&mut provider, NO_MATCH) => input,
                event = approval(&mut events) => panic!("read skipped review: {event}"),
            };
            assert_eq!(
                input["request"],
                "Read statement.txt, write job.py, run python job.py and attach result.txt on the Bot Computer."
            );
            assert_eq!(input["proposed_call"]["target"], "bot_computer");
            assert_eq!(input["proposed_call"]["tool"], READ);
            assert_eq!(input["proposed_call"]["arguments"], args);
            let event = approval(&mut events).await;
            assert_eq!(event["status"], "allowed", "{event}");
            event
        } else {
            decide(&daemon, id, &mut events, name, "approve").await
        };
        assert!(!event.to_string().contains("Friday"));
        call = provider.next().await;
        assert!(
            latest_result(&call).contains(expected),
            "{}",
            latest_result(&call)
        );
        assert!(!call.body.to_string().contains("RnJpZGF5"));
        let Some(executor) = executor else { continue };
        let actions = executor.actions.lock().unwrap();
        assert_eq!(actions.len(), index + 1);
        assert_eq!(actions[index]["bot"], id);
        for (key, value) in args.as_object().unwrap() {
            assert_eq!(&actions[index][key], value);
        }
    }
    // Staging a card must retain the approved file in the same reply.
    let call = load_native(&mut provider, call, "show_card").await;
    call.tools(&[("report", "show_card", json!({
        "summary": "Report ready", "data": {},
        "components": [{"id": "root", "component": "Text", "properties": {"text": "Report ready"}}]
    }))]).await;
    let call = provider.next().await;
    call.text("Here is the result.").await;
    call.finish().await;
    let committed = events.until("committed").await;
    assert_eq!(committed["text"], "Here is the result.");
    assert_eq!(committed["cards"][0]["summary"], "Report ready");
    assert_eq!(committed["attachments"][0]["name"], "result.txt");
    let conversation = daemon.read(&client, id).await;
    assert_eq!(conversation["messages"][1]["cards"], committed["cards"]);
    let file = &conversation["messages"][1]["attachments"][0];
    assert_eq!(file["name"], "result.txt");
    let attachment = file["id"].as_str().unwrap();
    let response = client
        .get(format!("{}/bots/{id}/attachments/{attachment}", daemon.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "Friday");
    let other = daemon.create(&client).await;
    let other_id = bot_id(&other);
    let denied = client
        .get(format!(
            "{}/bots/{other_id}/attachments/{attachment}",
            daemon.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    daemon.stop().await;
}

async fn decide(
    daemon: &Daemon,
    bot: &str,
    events: &mut ReplyStream,
    name: &str,
    decision: &str,
) -> Value {
    let event = loop {
        let event = approval(events).await;
        if event["status"] == "pending" {
            break event;
        }
    };
    assert_eq!(event["tool"], name, "{event}");
    assert_eq!(event["status"], "pending");
    let id = event["id"].as_str().unwrap();
    let response = http_client()
        .post(format!("{}/bots/{bot}/approvals/{id}", daemon.url))
        .json(&json!({"decision":decision}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    event
}

#[tokio::test]
async fn an_unverified_result_never_supplies_data_for_the_model() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    let daemon = start(&db, &provider, &socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Read invoice.txt on the Bot Computer")
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, READ).await;
    executor.reply.lock().unwrap()["result"] =
        json!({"kind":"shell","exit_code":0,"output":"private-result"});
    tool(call, 1, READ, json!({"path":"invoice.txt"})).await;
    review(&mut provider, NO_MATCH).await;
    assert_eq!(approval(&mut events).await["status"], "allowed");
    let end = provider.next().await;
    assert!(!end.body.to_string().contains("private-result"));
    assert!(latest_result(&end).contains("could not be verified"));
    chat_reply(end, &mut stream, "The Bot Computer read failed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn mixed_operations_bind_the_command_and_require_a_separate_transfer() {
    for request in [
        "Read private.txt in the Agent Workspace, then run python job.py on the Bot Computer.",
        "在工作区读取private.txt，然后在Bot电脑上运行python job.py。",
    ] {
        mixed_transfer(request).await;
    }
}

async fn mixed_transfer(request: &str) {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = super::routing::container(directory.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, request).await);
    let first = provider.next().await;
    let call = load_native(&mut provider, first, SHELL).await;
    tool(call, 1, SHELL, json!({"command":"cat private.txt"})).await;
    let partial = provider.next().await;
    assert!(latest_result(&partial).contains("separate"));
    tool(partial, 2, SHELL, json!({"command":"job.py"})).await;
    let read = provider.next().await;
    assert!(latest_result(&read).contains("separate"));
    tool(read, 3, "read", json!({"path":"private.txt"})).await;
    let run = provider.next().await;
    assert!(
        latest_result(&run).contains("workspace only"),
        "{request}: {}",
        latest_result(&run)
    );
    tool(run, 4, SHELL, json!({"command":"python job.py"})).await;
    let pending = decide(&daemon, id, &mut events, "transfer", "deny").await;
    assert_eq!(pending["target"], "Agent Workspace → Bot Computer");
    assert_eq!(
        pending["display"],
        json!({"kind":"transfer","sources":[{"kind":"workspace"}],"destination":{"kind":"computer"}})
    );
    assert!(!pending.to_string().contains("workspace only"));
    let end = provider.next().await;
    assert!(latest_result(&end).contains("denied"));
    assert!(executor.actions.lock().unwrap().is_empty());
    chat_reply(end, &mut stream, "Transfer was denied.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn project_file_rules_apply_to_the_current_request_even_in_run_all() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = super::routing::container(directory.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let request = "Write and edit projects/demo/report.txt on the Bot Computer, then read it.";
    let path = "projects/demo/report.txt";
    set_permissions(&daemon, json!({"mode":"run_all", "alwaysAsk":["Read a report"], "allowWithoutAsking":["Write and edit project reports"]})).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, request).await);
    let mut call = provider.next().await;
    for (index, (name, args, expected, output)) in [
        (
            WRITE,
            json!({"path":path,"content":"private"}),
            json!({"path":path,"content_omitted":true}),
            json!({"kind":"write","bytes":7}),
        ),
        (
            "bot_computer_edit",
            json!({"path":path,"old_text":"private","new_text":"revised"}),
            json!({"path":path,"old_text_omitted":true,"new_text_omitted":true}),
            json!({"kind":"edit","bytes":7}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        executor.reply.lock().unwrap()["result"] = output;
        let loaded = load_native(&mut provider, call, name).await;
        tool(loaded, index + 1, name, args).await;
        let input = tokio::select! {
            input = review(&mut provider, r#"{"always_ask":"no_match","allow_without_asking":"match"}"#) => input,
            event = approval(&mut events) => panic!("project operation skipped review: {event}"),
        };
        assert_eq!(input["request"], request);
        assert_eq!(input["proposed_call"]["arguments"], expected);
        assert!(!input.to_string().contains("private"));
        let event = approval(&mut events).await;
        assert_eq!(event["reason"]["code"], "approval_allow_without_asking");
        assert_eq!(event["target"], "bot_computer");
        call = provider.next().await;
        assert!(latest_result(&call).contains("bytes"));
    }
    let loaded = load_native(&mut provider, call, READ).await;
    tool(loaded, 3, READ, json!({"path":path})).await;
    review(
        &mut provider,
        r#"{"always_ask":"match","allow_without_asking":"no_match"}"#,
    )
    .await;
    let denied = decide(&daemon, id, &mut events, READ, "deny").await;
    assert_eq!(denied["reason"]["code"], "approval_always_ask");
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));
    assert_eq!(executor.actions.lock().unwrap().len(), 2);
    chat_reply(call, &mut stream, "Read denied.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_project_dependency_uses_command_rules_and_rechecks_control_before_installing() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = super::routing::container(directory.path(), &provider).await;
    set_permissions(&daemon, json!({"mode":"automatic_review", "alwaysAsk":[], "allowWithoutAsking":["Install Python wheels in the demo project"]})).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    for (index, package) in ["demo-1.0-py3-none-any.whl", "idna==3.10"]
        .into_iter()
        .enumerate()
    {
        let command = format!("uv pip install --target .packages {package}");
        let request = format!("Run {command} in projects/demo on the Bot Computer.");
        let mut stream = ReplyStream::new(daemon.send(&client, id, &request).await);
        let first = provider.next().await;
        let call = load_native(&mut provider, first, SHELL).await;
        executor.reply.lock().unwrap()["result"] =
            json!({"kind":"shell", "exit_code":0, "output":"Installed"});
        let args = json!({"cwd":"projects/demo", "command":command});
        tool(call, 1, SHELL, args.clone()).await;
        let reviewer = tokio::select! {
            call = provider.next() => call,
            event = approval(&mut events) => panic!("install skipped review: {event}"),
        };
        let content = &reviewer.last_message()["content"];
        let input: Value = serde_json::from_str(
            content
                .as_str()
                .or_else(|| content[0]["text"].as_str())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(input["request"], request);
        assert_eq!(input["proposed_call"]["arguments"], args);
        if index == 1 {
            executor.reply.lock().unwrap()["revision"] = json!(Uuid::new_v4());
        }
        reviewer
            .text(r#"{"always_ask":"no_match","allow_without_asking":"match"}"#)
            .await;
        reviewer.finish().await;
        assert_eq!(
            approval(&mut events).await["reason"]["code"],
            "approval_allow_without_asking"
        );
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains(if index == 0 {
                "Installed"
            } else {
                "session changed"
            }),
            "{}",
            latest_result(&call)
        );
        chat_reply(call, &mut stream, "Checked installation.").await;
    }
    let actions = executor.actions.lock().unwrap().clone();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["op"], "install");
    assert_eq!(actions[0]["cwd"], "projects/demo");
    assert_eq!(actions[0]["package"], "demo-1.0-py3-none-any.whl");
    assert!(actions[0].get("command").is_none());
    daemon.stop().await;
}

#[tokio::test]
async fn a_lost_project_write_acknowledgement_cannot_be_retried_by_rule() {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = super::routing::container(directory.path(), &provider).await;
    set_permissions(&daemon, json!({"mode":"automatic_review", "alwaysAsk":[], "allowWithoutAsking":["Write project reports"]})).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    for (attempt, expected) in ["could not be verified", "may have taken effect", "denied"]
        .into_iter()
        .enumerate()
    {
        let mut stream = ReplyStream::new(
            daemon
                .send(
                    &client,
                    id,
                    "Write projects/demo/report on the Bot Computer.",
                )
                .await,
        );
        let first = provider.next().await;
        let call = load_native(&mut provider, first, WRITE).await;
        tool(
            call,
            1,
            WRITE,
            json!({"path":"projects/demo/report", "content":"checked"}),
        )
        .await;
        if attempt == 0 {
            review(
                &mut provider,
                r#"{"always_ask":"no_match","allow_without_asking":"match"}"#,
            )
            .await;
            assert_eq!(approval(&mut events).await["status"], "allowed");
        } else if attempt == 2 {
            let event = decide(&daemon, id, &mut events, WRITE, "deny").await;
            assert_eq!(event["outcomeUnknown"], true);
        }
        let call = provider.next().await;
        assert!(
            latest_result(&call).contains(expected),
            "{}",
            latest_result(&call)
        );
        chat_reply(call, &mut stream, "Check the file before repeating.").await;
    }
    assert_eq!(executor.actions.lock().unwrap().len(), 1);
    daemon.stop().await;
}

#[tokio::test]
async fn shared_defaults_and_arbitrary_project_scripts_need_explicit_consent_even_in_run_all() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    let daemon = start(&db, &provider, &socket).await;
    set_permissions(
        &daemon,
        json!({"mode":"run_all","alwaysAsk":[],"allowWithoutAsking":["Allow all project work"]}),
    )
    .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    for (name, args, operation) in [
        (
            SHELL,
            json!({"command":"mise use -g node@lts", "cwd":"."}),
            "mise use -g node@lts",
        ),
        (
            SHELL,
            json!({"command":"python install.py", "cwd":"projects/demo"}),
            "python install.py",
        ),
        (
            SHELL,
            json!({"command":"uv pip install --target .packages demo && python job.py", "cwd":"projects/demo"}),
            "&& python job.py",
        ),
        (
            WRITE,
            json!({"path":".config/mise/config.toml", "content":"[tools]"}),
            ".config/mise/config.toml",
        ),
        (
            READ,
            json!({"path":".config/mise/config.toml"}),
            ".config/mise/config.toml",
        ),
        (
            ATTACH,
            json!({"path":"projects/demo/report.txt"}),
            "projects/demo/report.txt",
        ),
    ] {
        let mut stream = ReplyStream::new(
            daemon
                .send(
                    &client,
                    id,
                    &format!("Use the Bot Computer for this project operation {operation}."),
                )
                .await,
        );
        let first = provider.next().await;
        let call = load_native(&mut provider, first, name).await;
        tool(call, 1, name, args).await;
        let pending = decide(&daemon, id, &mut events, name, "deny").await;
        assert_eq!(pending["target"], "bot_computer");
        assert_eq!(pending["reason"]["code"], "approval_request_unverified");
        assert!(pending["operation"].as_str().unwrap().contains(operation));
        match name {
            WRITE => assert_eq!(
                pending["display"],
                json!({"kind":"write","path":operation,"bytes":7})
            ),
            SHELL => {
                assert_eq!(pending["display"]["kind"], "shell");
                assert!(
                    pending["display"]["command"]
                        .as_str()
                        .unwrap()
                        .contains(operation)
                );
            }
            _ => assert_eq!(pending["display"]["path"], operation),
        }
        let call = provider.next().await;
        assert!(latest_result(&call).contains("denied"));
        assert!(executor.actions.lock().unwrap().is_empty());
        chat_reply(call, &mut stream, "The operation was refused.").await;
    }
    daemon.stop().await;
}
