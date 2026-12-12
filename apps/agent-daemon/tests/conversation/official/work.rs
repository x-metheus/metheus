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
    call.text("Here is the result.").await;
    call.finish().await;
    let committed = events.until("committed").await;
    assert_eq!(committed["text"], "Here is the result.");
    let conversation = daemon.read(&client, id).await;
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
    assert!(!pending.to_string().contains("workspace only"));
    let end = provider.next().await;
    assert!(latest_result(&end).contains("denied"));
    assert!(executor.actions.lock().unwrap().is_empty());
    chat_reply(end, &mut stream, "Transfer was denied.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_runtime_default_needs_explicit_approval_even_in_run_all() {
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
        json!({"mode":"run_all","alwaysAsk":[],"allowWithoutAsking":[]}),
    )
    .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Run mise use -g node@lts on the Bot Computer")
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, SHELL).await;
    tool(
        call,
        1,
        SHELL,
        json!({"command":"mise use -g node@lts", "cwd":"."}),
    )
    .await;
    let pending = decide(&daemon, id, &mut events, SHELL, "deny").await;
    assert_eq!(pending["target"], "bot_computer");
    assert!(
        pending["operation"]
            .as_str()
            .unwrap()
            .contains("mise use -g node@lts")
    );
    let call = provider.next().await;
    assert!(latest_result(&call).contains("Bot Computer"));
    assert!(executor.actions.lock().unwrap().is_empty());
    chat_reply(call, &mut stream, "The command was refused.").await;
    daemon.stop().await;
}
