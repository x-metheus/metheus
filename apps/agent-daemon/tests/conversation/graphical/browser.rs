mod scheduled;

use super::*;
use crate::host_tools::{approval, latest_result};

const OPEN: &str = "bot_computer_browser_open";
const READ: &str = "bot_computer_browser_read";
const CLICK: &str = "bot_computer_browser_click";
const URL: &str = "https://supplier.test/report";

#[tokio::test]
async fn a_lost_submission_cannot_be_repeated_by_refreshing_page_and_element_handles() {
    guarded_submission(None).await;
}

#[tokio::test]
async fn a_dialog_after_dispatch_keeps_the_submission_guard_until_reconciliation() {
    guarded_submission(Some(json!({"effect":"uncertain"}))).await;
}

async fn guarded_submission(output: Option<Value>) {
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    executor.reply.lock().unwrap()["browser_actions"] = json!(true);
    if let Some(output) = output {
        executor.reply.lock().unwrap()["web"] = output;
    }
    let daemon = start(
        &directory
            .path()
            .join("conversation/.metheus/metheus.sqlite3"),
        &provider,
        &socket,
    )
    .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    for (attempt, expected) in ["uncertain", "may have taken effect", "denied"]
        .into_iter()
        .enumerate()
    {
        let mut stream = ReplyStream::new(
            daemon
                .send(&client, id, "Submit this browser form on the Bot Computer.")
                .await,
        );
        let first = provider.next().await;
        let call = load_native(&mut provider, first, CLICK).await;
        call.tools(&[("submit",CLICK,json!({"page":Uuid::new_v4(),"element":Uuid::new_v4(),"url":URL,"account":"demo","identity_path":"/account"}))]).await;
        let call = match attempt {
            0 => {
                decide(&daemon, id, &mut events, CLICK, "approve").await;
                provider.next().await
            }
            1 => loop {
                tokio::select! {
                    event = approval(&mut events) => assert_ne!(event["status"], "pending", "the first repeat must stop for reconciliation"),
                    call = provider.next() => break call,
                }
            },
            _ => {
                let repeat = decide(&daemon, id, &mut events, CLICK, "deny").await;
                assert_eq!(repeat["outcomeUnknown"], true);
                provider.next().await
            }
        };
        assert!(
            latest_result(&call).contains(expected),
            "{}",
            latest_result(&call)
        );
        chat_reply(call, &mut stream, "Check the submission status.").await;
    }
    assert_eq!(executor.actions.lock().unwrap().len(), 1);
    daemon.stop().await;
}

#[tokio::test]
async fn browser_text_requires_transfer_consent_before_a_host_write() {
    use crate::{desktop_tools::pair, host_tools::tool};
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = routing::with_screen(directory.path(), &provider).await;
    {
        let mut state = executor.reply.lock().unwrap();
        state["screen"] = json!("active");
        state["browser_actions"] = json!(true);
        state["web"] = json!({"text":"Private notice", "elements":[]});
    }
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = routing::send(
        &daemon,
        id,
        &sender,
        "Read the page on the Bot Computer, then write notice.txt in the Agent Workspace.",
    )
    .await;
    let first = provider.next().await;
    let call = load_native(&mut provider, first, READ).await;
    tool(call, 0, READ, json!({"page":Uuid::new_v4(), "url":URL})).await;
    decide(&daemon, id, &mut events, READ, "approve").await;
    let call = provider.next().await;
    assert!(
        latest_result(&call).contains("Private notice"),
        "{}",
        latest_result(&call)
    );
    tool(
        call,
        1,
        "write",
        json!({"target":"host", "path":"notice.txt", "content":"Private notice"}),
    )
    .await;
    let event = tokio::select! {
        event = decide(&daemon, id, &mut events, "transfer", "deny") => event,
        next = provider.next() => panic!("missing browser transfer consent: {}", latest_result(&next)),
    };
    assert_eq!(event["target"], "Bot Computer → Agent Workspace");
    assert!(!event.to_string().contains("Private notice"));
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));
    assert!(!directory.path().join("workspace/notice.txt").exists());
    chat_reply(call, &mut stream, "No file was written.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_workspace_read_does_not_authorize_a_browser_form_transfer() {
    use crate::{desktop_tools::pair, host_tools::tool};
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let (daemon, executor) = routing::with_screen(directory.path(), &provider).await;
    executor.reply.lock().unwrap()["browser_actions"] = json!(true);
    let client = http_client();
    let sender = pair(&daemon, &client, "Laptop").await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = routing::send(
        &daemon,
        id,
        &sender,
        "Read private.txt in the Agent Workspace, then fill the form on the Bot Computer.",
    )
    .await;
    let first = provider.next().await;
    let fill = "bot_computer_browser_fill";
    let call = load_native(&mut provider, first, fill).await;
    tool(
        call,
        0,
        "read",
        json!({"target":"host", "path":"private.txt"}),
    )
    .await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("workspace only"));
    tool(call,1,fill,json!({"page":Uuid::new_v4(),"element":Uuid::new_v4(),"url":URL,"account":"demo","identity_path":"/identity","text":"workspace only"})).await;
    let event = loop {
        let event = tokio::select! {
            event = approval(&mut events) => event,
            _ = provider.next() => panic!("browser continued before transfer approval"),
        };
        if event["status"] == "pending" {
            break event;
        }
    };
    assert_eq!(event["tool"], "transfer");
    assert_eq!(event["target"], "Agent Workspace → Bot Computer");
    assert!(
        event["operation"]
            .as_str()
            .unwrap()
            .contains("https://supplier.test"),
        "{event}"
    );
    assert!(!event.to_string().contains("workspace only"));
    let approval = event["id"].as_str().unwrap();
    client
        .post(format!("{}/bots/{id}/approvals/{approval}", daemon.url))
        .bearer_auth(crate::SETTINGS_TOKEN)
        .json(&json!({"decision":"deny"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));
    assert!(executor.actions.lock().unwrap().is_empty());
    chat_reply(call, &mut stream, "Nothing was entered.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_text_model_needs_separate_approval_for_public_text_and_signed_in_project_uploads() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("executor.sock");
    let executor = Executor::start(&socket);
    *executor.reply.lock().unwrap() = json!({"status":"available", "screen":"active", "revision":Uuid::new_v4(), "browser_actions":true});
    access(&socket, Some(&executor)).await;
}

async fn access(socket: &Path, executor: Option<&Executor>) {
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let daemon = text_browser(&directory, &provider, socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Read the public notice on the Bot Computer, then upload projects/demo/docs/invoice.txt for demo to orders after approval.")
            .await,
    );
    let base = "http://127.0.0.1:8703";
    let url = format!("{base}/orders");
    let upload = "bot_computer_browser_upload";
    let path = "projects/demo/docs/invoice.txt";
    let mut page = json!(Uuid::new_v4());
    let mut element = json!(Uuid::new_v4());
    let mut call = provider.next().await;
    for (index, name) in [OPEN, READ, OPEN, OPEN, READ, upload, READ, upload]
        .into_iter()
        .enumerate()
    {
        let mut document =
            json!({"page":page,"url":url,"account":"demo","identity_path":"/settings"});
        let (args, output) = match index {
            0 | 2 | 3 => {
                let route = match index {
                    0 => "notice",
                    2 => "auth/demo",
                    _ => "orders",
                };
                let target = format!("{base}/{route}");
                (
                    json!({"url":target}),
                    json!({"page":Uuid::new_v4(),"url":target}),
                )
            }
            1 => (
                json!({"page":page,"url":format!("{base}/notice")}),
                json!({"text":"Public notice", "elements":[]}),
            ),
            4 | 6 => (
                document,
                json!({"text":if index == 4 {"Contact demo"} else {"Invoice 14"}, "elements":[{"kind":"file","label":"","element":Uuid::new_v4()}]}),
            ),
            _ => {
                document["element"] = element.clone();
                document["path"] = json!(path);
                (document, json!({"effect":"verified"}))
            }
        };
        if let Some(executor) = executor {
            executor.reply.lock().unwrap()["web"] = output;
        }
        if matches!(index, 0 | 1 | 5) {
            call = load_native(&mut provider, call, name).await;
        }
        crate::host_tools::tool(call, index, name, args).await;
        let decision = if index == 7 { "deny" } else { "approve" };
        let event = tokio::select! {
            event = decide(&daemon, id, &mut events, name, decision) => event,
            response = provider.next() => panic!("{name} continued without approval: {}", response.last_message()),
        };
        call = provider.next().await;
        let result = latest_result(&call);
        let field =
            || serde_json::from_str::<Value>(result).unwrap_or_else(|_| panic!("{name}: {result}"));
        let operation = event["operation"].as_str().unwrap();
        match index {
            0 | 2 | 3 => page = field()["page"].clone(),
            1 => {
                assert!(operation.contains("anonymous"), "{event}");
                assert!(result.contains("Public notice"), "{result}");
            }
            4 | 6 => {
                if index == 6 {
                    assert!(result.contains("Invoice 14"), "{result}");
                }
                element = field()["elements"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|node| node["kind"] == "file")
                    .unwrap()["element"]
                    .clone()
            }
            _ => {
                assert!(
                    operation.contains(path) && operation.contains(&url),
                    "{event}"
                );
                if index == 7 {
                    assert!(result.contains("denied"), "{result}");
                } else {
                    assert_eq!(field()["effect"], "verified");
                }
            }
        }
    }
    if let Some(executor) = executor {
        assert_eq!(
            executor
                .actions
                .lock()
                .unwrap()
                .iter()
                .filter(|op| op["op"] == "web_upload")
                .count(),
            1
        );
    }
    chat_reply(call, &mut stream, "The site received the invoice.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn browser_download_returns_the_path_and_guides_the_bot_to_workspace_tools() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("executor.sock");
    let executor = Executor::start(&socket);
    *executor.reply.lock().unwrap() = json!({"status":"available", "screen":"active", "revision":Uuid::new_v4(), "browser_actions":true});
    download(&socket, Some(&executor)).await;
}

#[tokio::test]
#[ignore = "run test_browser_actions.py FIXTURE --conversation against the offline fixture"]
async fn linux_browser_download() {
    let socket = std::env::var_os("METHEUS_TEST_BROWSER_EXECUTOR").unwrap();
    access(Path::new(&socket), None).await;
    download(Path::new(&socket), None).await;
    scheduled::unattended(Path::new(&socket), None).await;
}

#[tokio::test]
#[ignore = "run test_browser_actions.py FIXTURE --conversation against the offline fixture"]
async fn linux_browser_verification() {
    let socket = std::env::var_os("METHEUS_TEST_BROWSER_EXECUTOR").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let daemon = text_browser(&directory, &provider, Path::new(&socket)).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                id,
                "Open the supplier verification page on the Bot Computer.",
            )
            .await,
    );
    let url = "http://127.0.0.1:8703/verify";
    let first = provider.next().await;
    let call = load_native(&mut provider, first, OPEN).await;
    call.tools(&[("open", OPEN, json!({"url":url}))]).await;
    decide(&daemon, id, &mut events, OPEN, "approve").await;
    let call = provider.next().await;
    let page: Value = serde_json::from_str(latest_result(&call)).unwrap();
    let call = load_native(&mut provider, call, READ).await;
    call.tools(&[("inspect", READ, json!({"page":page["page"],"url":url}))])
        .await;
    decide(&daemon, id, &mut events, READ, "approve").await;
    let help = pending_verification(&mut events, &mut provider).await;
    crate::computer_control::help::complete_linux_verification(&daemon, id, &help["id"]).await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("handback"));
    let call = load_native(&mut provider, call, "bot_computer_windows").await;
    call.tools(&[("fresh", "bot_computer_windows", json!({}))])
        .await;
    review(
        &mut provider,
        r#"{"always_ask":"no_match","allow_without_asking":"no_match"}"#,
    )
    .await;
    let call = provider.next().await;
    let titles = latest_result(&call);
    assert!(titles.contains("Checked-synthetic"), "{titles}");
    chat_reply(call, &mut stream, "Checked the current window.").await;
    daemon.stop().await;
}

async fn text_browser(directory: &tempfile::TempDir, provider: &Provider, socket: &Path) -> Daemon {
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut command = Daemon::command(&db, provider);
    command
        .env("METHEUS_AGENT_MODEL", "gpt-4-0125-preview")
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_BOT_SCREEN_EXECUTOR", socket);
    Daemon::launch(command).await
}

async fn download(socket: &Path, executor: Option<&Executor>) {
    use crate::host_tools::tool;
    let directory = tempfile::tempdir().unwrap();
    let mut provider = Provider::start().await;
    let daemon = text_browser(&directory, &provider, socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let _stream = daemon
        .send(
            &client,
            id,
            "On the Bot Computer, download report.txt in Chromium for demo.",
        )
        .await;
    let url = "http://127.0.0.1:8703/report";
    let mut page = json!(Uuid::new_v4());
    let mut element = json!(Uuid::new_v4());
    let path = format!("Downloads/{id}/report.txt");
    let first = provider.next().await;
    let (mut call, shot) = search(
        &mut provider,
        first,
        "vision",
        json!({"query":"bot_computer_screenshot","source":"builtin"}),
    )
    .await;
    assert_eq!(shot["status"], "no_match");
    for (index, name) in [OPEN, READ, "bot_computer_browser_download"]
        .into_iter()
        .enumerate()
    {
        let mut document =
            json!({"page":page,"url":url,"account":"demo","identity_path":"/identity"});
        let (args, output) = match index {
            0 => (json!({"url":url}), json!({"page":page,"url":url})),
            1 => (
                document,
                json!({"text":"Report", "elements":[{"kind":"a","label":"Report","element":element}]}),
            ),
            2 => {
                document["element"] = element.clone();
                (document, json!({"path":path}))
            }
            _ => unreachable!(),
        };
        if let Some(executor) = executor {
            executor.reply.lock().unwrap()["web"] = output;
        }
        call = load_native(&mut provider, call, name).await;
        if index == 2 {
            let definition = crate::scheduled_tasks::tool_definition(&call, name).unwrap();
            let guidance = definition["description"].as_str().unwrap();
            assert!(guidance.contains("target host") && guidance.contains("attach_images"));
        }
        tool(call, index, name, args).await;
        tokio::select! {
            _ = decide(&daemon, id, &mut events, name, "approve") => (),
            response = provider.next() => panic!("{name} continued without its approval: {}", response.last_message()),
        }
        call = provider.next().await;
        let result = latest_result(&call);
        let field =
            || serde_json::from_str::<Value>(result).unwrap_or_else(|_| panic!("{name}: {result}"));
        match index {
            0 => page = field()["page"].clone(),
            1 => element = field()["elements"][0]["element"].clone(),
            _ => assert_eq!(field()["path"], path),
        }
    }
    call.text("The report is downloaded.").await;
    call.finish().await;
    events.until("committed").await;
    daemon.stop().await;
}

async fn pending_verification(events: &mut ReplyStream, provider: &mut Provider) -> Value {
    let help = loop {
        tokio::select! {
            item = events.until("item") => if item["kind"] == "computer_help" { break item["help"].clone() },
            _ = provider.next() => panic!("verification must pause before the next model request"),
        }
    };
    assert_eq!(help["reason"]["kind"], "verification");
    assert_eq!(help["status"], "pending");
    help
}

#[tokio::test]
async fn browser_steps_need_separate_approval_and_explain_human_verification() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let socket = directory.path().join("executor.sock");
    let mut provider = Provider::start().await;
    let executor = Executor::start(&socket);
    let page = Uuid::new_v4();
    let revision = Uuid::new_v4();
    *executor.reply.lock().unwrap() = json!({"status":"available", "screen":"active", "revision":revision,
        "browser_actions":true, "web":{"page":page, "url":URL}});
    let daemon = start(&db, &provider, &socket).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                id,
                "Open the supplier in the Bot Computer browser and inspect the statement.",
            )
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, OPEN).await;
    call.tools(&[("open", OPEN, json!({"url":URL}))]).await;
    decide(&daemon, id, &mut events, OPEN, "approve").await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains(&page.to_string()));
    let args = json!({"page":page,"url":URL,"account":"demo","identity_path":"/identity"});
    let mut click = args.clone();
    click["element"] = json!(Uuid::new_v4());
    let call = load_native(&mut provider, call, CLICK).await;
    call.tools(&[("submit", CLICK, click)]).await;
    decide(&daemon, id, &mut events, CLICK, "deny").await;
    let call = provider.next().await;
    assert!(latest_result(&call).contains("denied"));
    executor.reply.lock().unwrap()["web"] = json!({"effect":"human"});
    let call = load_native(&mut provider, call, READ).await;
    call.tools(&[("inspect", READ, args)]).await;
    decide(&daemon, id, &mut events, READ, "approve").await;
    let help = pending_verification(&mut events, &mut provider).await;
    let token = crate::host_tools::pair(&daemon, &client, "helper").await;
    let cancelled = client
        .post(format!("{}/bots/{id}/computer/cancel", daemon.url))
        .bearer_auth(token)
        .json(&json!({"request":help["id"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), reqwest::StatusCode::NO_CONTENT);
    stream.until("settled").await;
    {
        let actions = executor.actions.lock().unwrap();
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[1]["op"], "web_read");
        assert_eq!(actions[2]["op"], "retain");
        assert_eq!(actions[2]["kind"], "help");
        assert_eq!(actions[2]["revision"], revision.to_string());
    }
    assert_eq!(
        executor.actions.lock().unwrap()[0],
        json!({"op":"web_open","url":URL,"bot":id,"revision":revision,"version":1})
    );
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}
