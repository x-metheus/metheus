use super::browser_control::{decide, pending};
use super::*;
use crate::{
    ProviderCall, chat_reply,
    mcp::{Mcp, app},
    scheduled_tasks::{
        brief_data, chat_tool, create, interval, occurrence, plans, scheduled_result, time_trigger,
        webhooks::Webhook,
    },
    tool_discovery_search::load_native,
};

#[tokio::test]
async fn disabling_cancels_the_active_run_and_clears_its_overlap_before_handback() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let task = &plans(&daemon, &client, id).await[0];
    let route = format!(
        "{}/bots/{id}/scheduled-tasks/{}",
        daemon.url,
        task["id"].as_str().unwrap()
    );
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    hook.accept(&daemon, &client, &json!(1)).await;
    let active = provider.next().await;
    control.takeover(&mut executor, id).await;
    hook.accept(&daemon, &client, &json!(2)).await;
    for enabled in [false, true] {
        assert_eq!(
            client
                .patch(&route)
                .json(&json!({"enabled":enabled}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    timeout(DEADLINE, active.frames.closed()).await.unwrap();
    hook.accept(&daemon, &client, &json!(3)).await;
    let mut events = daemon.events(&client, id, 0).await;
    control.handback(&mut executor, id).await;
    let run = provider.next().await;
    assert_eq!(brief_data(&run), json!([3]));
    run.text("New delivery only.").await;
    run.finish().await;
    scheduled_result(&mut events).await;
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn only_an_accepted_uncancelled_one_time_trigger_survives_downtime() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    control.takeover(&mut executor, id).await;
    let mut tasks = Vec::new();
    for (parcel, seconds) in [("Alder", 2), ("Birch", 2), ("Cedar", 8)] {
        let request = format!("Check parcel {parcel} once in {seconds} seconds in Etc/UTC.");
        let mut args = create(&request, seconds);
        args["name"] = json!(parcel);
        args["instructions"] = json!(format!("Check parcel {parcel}."));
        let (mut stream, call, saved) =
            chat_tool(&daemon, &client, id, &mut provider, &request, args).await;
        chat_reply(call, &mut stream, "Scheduled.").await;
        tasks.push(saved["plan"].clone());
    }
    // The periodic alarm's next occurrence is the public acknowledgement
    // that this daemon has processed alarms after the first two deadlines.
    let request = "Check parcels every three seconds in Etc/UTC.";
    let (mut stream, call, saved) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        interval(request, 3),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled.").await;
    let periodic = &saved["plan"];
    timeout(DEADLINE, async {
        loop {
            let tasks = plans(&daemon, &client, id).await;
            if tasks
                .iter()
                .any(|p| p["id"] == periodic["id"] && occurrence(p) > occurrence(periodic))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    for task in [&tasks[1], periodic] {
        let route = format!(
            "{}/bots/{id}/scheduled-tasks/{}",
            daemon.url,
            task["id"].as_str().unwrap()
        );
        assert_eq!(
            client.delete(route).send().await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
    }
    daemon.stop().await;
    crate::scheduled_tasks::wait_for_occurrence(occurrence(&tasks[2])).await;
    let daemon = start(dir.path(), &provider).await;
    let stop = executor.expect(id, "stop").await;
    let mut control = Control::open(&daemon, id, &token).await;
    stop.stopped().await;
    control.expect("paused").await;
    let restored = plans(&daemon, &client, id).await;
    assert_eq!(restored.len(), 1, "{restored:?}");
    assert_eq!(restored[0]["id"], tasks[0]["id"]);
    assert!(!restored[0]["running"].as_bool().unwrap());
    let mut events = daemon.events(&client, id, 0).await;
    control.handback(&mut executor, id).await;
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("parcel Alder"));
    call.text("Alder checked.").await;
    call.finish().await;
    scheduled_result(&mut events).await;
    assert!(plans(&daemon, &client, id).await.is_empty());
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn a_queued_resource_event_cannot_outlive_its_connection_authority() {
    resource_overlap(RevokeAt::Pause).await;
}

#[tokio::test]
async fn a_revoked_resource_behind_an_interrupted_rerun_never_reaches_the_model() {
    resource_overlap(RevokeAt::Rerun).await;
}

#[tokio::test]
async fn a_reauthorized_resource_still_rechecks_access_at_delayed_browser_approval() {
    resource_overlap(RevokeAt::Approval).await;
}

enum RevokeAt {
    Pause,
    Rerun,
    Approval,
}

async fn block_inventory(daemon: &Daemon, server: &Mcp, path: &str) {
    let mut draft = server.draft();
    draft["permission"] = json!("blocked");
    let blocked = app(daemon, reqwest::Method::PUT, path, Some(draft)).await;
    assert_eq!(blocked["permission"], "blocked");
}

async fn resource_overlap(revoke: RevokeAt) {
    use reqwest::Method;
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let mut daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let b = daemon.create(&client).await;
    let id = bot_id(&a);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let server = Mcp::start("find_item").await;
    let connection = app(&daemon, Method::POST, "", Some(server.draft())).await;
    let request = "Watch inventory://warehouse/status for stock changes.";
    let mut active = None;
    for bot in [id, bot_id(&b)] {
        let (mut stream,call,saved) = chat_tool(&daemon,&client,bot,&mut provider,request,json!({
            "action":"create","name":"Stock","instructions":request,"evidence":request,
            "trigger":{"kind":"mcp_resource","connection":connection["id"],"uri":"inventory://warehouse/status"}
        })).await;
        assert!(saved["plan"]["id"].is_string(), "{saved}");
        chat_reply(call, &mut stream, "Watching.").await;
        server.subscribed().await;
        if bot == id && matches!(revoke, RevokeAt::Rerun) {
            server.update_inventory();
            let call = provider.next().await;
            assert_eq!(brief_data(&call)["kind"], "mcp_resource");
            active = Some(call);
        }
    }
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    control.takeover(&mut executor, id).await;
    let mut events = daemon.events(&client, bot_id(&b), 0).await;
    server.update_inventory();
    let call = provider.next().await;
    assert_eq!(brief_data(&call)["kind"], "mcp_resource");
    call.text("Stock changed.").await;
    call.finish().await;
    scheduled_result(&mut events).await;
    let path = format!("/{}", connection["id"].as_str().unwrap());
    if matches!(revoke, RevokeAt::Approval) {
        // Reconnect to the same account. Its accepted event is still eligible.
        app(&daemon, Method::PUT, &path, Some(server.draft())).await;
        let mut events = daemon.events(&client, id, 0).await;
        control.handback(&mut executor, id).await;
        let run = provider.next().await;
        assert_eq!(brief_data(&run)["kind"], "mcp_resource");
        let read = "bot_computer_browser_read";
        load_native(&mut provider, run, read).await.tools(&[(
            "inspect", read, json!({"page":Uuid::new_v4(), "url":"https://supplier.test/form", "account":"demo", "identity_path":"/account"}),
        )]).await;
        let approval = pending(&mut events).await;
        assert_eq!(approval["tool"], read);
        block_inventory(&daemon, &server, &path).await;
        let response = client
            .post(format!(
                "{}/bots/{id}/approvals/{}",
                daemon.url,
                approval["id"].as_str().unwrap()
            ))
            .json(&json!({"decision":"approve"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let denied = tokio::select! {
            _ = executor.incoming.recv() => panic!("revoked approval reached the browser"),
            call = provider.next() => call,
        };
        assert!(denied.last_message().to_string().contains("denied"));
        denied.text("No browser access.").await;
        denied.finish().await;
        scheduled_result(&mut events).await;
        assert!(executor.incoming.try_recv().is_err());
        assert!(provider.calls.try_recv().is_err());
        daemon.stop().await;
        return;
    }
    let expected = if let Some(active) = active {
        daemon.stop().await;
        drop(active);
        daemon = start(dir.path(), &provider).await;
        let stop = executor.expect(id, "stop").await;
        control = Control::open(&daemon, id, &token).await;
        stop.stopped().await;
        control.expect("paused").await;
        assert!(provider.calls.try_recv().is_err());
        control.handback(&mut executor, id).await;
        let rerun = provider.next().await;
        assert_eq!(brief_data(&rerun)["kind"], "mcp_resource");
        assert!(
            rerun
                .last_message()
                .to_string()
                .contains("rerun after an Agent Daemon restart")
        );
        block_inventory(&daemon, &server, &path).await;
        daemon.stop().await;
        drop(rerun);
        daemon = start(dir.path(), &provider).await;
        hook.accept(&daemon, &client, &json!(42)).await;
        json!({"kind":"webhook","payload":42})
    } else {
        block_inventory(&daemon, &server, &path).await;
        hook.accept(&daemon, &client, &json!(42)).await;
        control.handback(&mut executor, id).await;
        json!([42])
    };
    let mut events = daemon.events(&client, id, 0).await;
    let run = provider.next().await;
    assert_eq!(brief_data(&run), expected);
    assert_eq!(
        plans(&daemon, &client, id)
            .await
            .iter()
            .filter(|plan| plan["running"] == true)
            .count(),
        1
    );
    run.text("Webhook received.").await;
    run.finish().await;
    scheduled_result(&mut events).await;
    assert!(executor.incoming.try_recv().is_err());
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn file_events_keep_only_the_latest_change_through_a_paused_restart() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    crate::provision_settings(&db);
    std::fs::write(
        crate::daemon_home(&db).join("config.toml"),
        format!(
            "listen_port = 0\nworkspace = {}\nhost_tools_enabled = true\n{}",
            json!(workspace),
            crate::VAULT_FIXTURE_CONFIG
        ),
    )
    .unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let b = daemon.create(&client).await;
    let id = bot_id(&a);
    let request = "Report changes to report.txt in my Agent Workspace.";
    for bot in [id, bot_id(&b)] {
        let (mut stream, call, saved) = chat_tool(
            &daemon,
            &client,
            bot,
            &mut provider,
            request,
            json!({
                "action":"create", "name":"File change", "instructions":request, "evidence":request,
                "trigger":{"kind":"file_change", "path":"report.txt"}
            }),
        )
        .await;
        assert!(saved["plan"]["id"].is_string(), "{saved}");
        chat_reply(call, &mut stream, "Watching.").await;
    }
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    control.takeover(&mut executor, id).await;
    let file = workspace.join("report.txt");
    let mut events = daemon.events(&client, bot_id(&b), 0).await;
    // B's committed reports synchronize the two real watcher samples.
    for change in ["created", "removed"] {
        if change == "created" {
            std::fs::write(&file, "Report").unwrap();
        } else {
            std::fs::remove_file(&file).unwrap();
        }
        let call = provider.next().await;
        assert_eq!(brief_data(&call)["change"], change);
        call.text(change).await;
        call.finish().await;
        assert_eq!(scheduled_result(&mut events).await["text"], change);
        assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    }
    daemon.stop().await;
    let daemon = start(dir.path(), &provider).await;
    let stop = executor.expect(id, "stop").await;
    let mut control = Control::open(&daemon, id, &token).await;
    stop.stopped().await;
    control.expect("paused").await;
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    assert!(provider.calls.try_recv().is_err());
    let mut events = daemon.events(&client, id, 0).await;
    control.handback(&mut executor, id).await;
    let call = provider.next().await;
    assert_eq!(
        brief_data(&call),
        json!({"kind":"file_change","path":"report.txt","change":"removed"})
    );
    call.text("Removed.").await;
    call.finish().await;
    scheduled_result(&mut events).await;
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn a_recovered_run_reconciles_a_completed_submission_before_repeating() {
    submission(true).await;
}

#[tokio::test]
async fn an_active_run_requires_confirmation_after_losing_the_submission_ack() {
    submission(false).await;
}

async fn submission(acknowledged: bool) {
    const READ: &str = "bot_computer_browser_read";
    let action = if acknowledged {
        "bot_computer_browser_upload"
    } else {
        "bot_computer_browser_click"
    };
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let mut daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let request =
        "Submit the supplier form once in the Bot Computer browser when the webhook arrives.";
    let (mut stream, call, saved) = chat_tool(&daemon, &client, id, &mut provider, request, json!({"action":"create", "name":"Supplier", "trigger":{"kind":"webhook"},"instructions":request,"evidence":request})).await;
    chat_reply(call, &mut stream, "Submission scheduled.").await;
    let hook = Webhook::from_plan(&daemon, &client, id, &saved["plan"]).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    let mut events = daemon.events(&client, id, 0).await;
    hook.accept(&daemon, &client, &json!({"order":1})).await;
    let mut args = json!({"page":Uuid::new_v4(),"element":Uuid::new_v4(),"url":"https://supplier.test/form","account":"demo","identity_path":"/account"});
    let call = provider.next().await;
    if acknowledged {
        args["path"] = json!("projects/demo/invoice.txt");
    }
    load_native(&mut provider, call, action)
        .await
        .tools(&[("submit", action, args.clone())])
        .await;
    decide(&daemon, id, &pending(&mut events).await, "approve").await;
    let click = executor
        .expect(
            id,
            if acknowledged {
                "web_upload"
            } else {
                "web_click"
            },
        )
        .await;
    assert_eq!(executor.submissions.lock().unwrap().len(), 1);
    if acknowledged {
        let revision = click.0["revision"].clone();
        click.reply(json!({"status":"available","revision":revision,"screen":"active","browser_actions":true,"web":{"effect":"verified"}})).await;
        let active = provider.next().await;
        assert!(active.last_message().to_string().contains("verified"));
        control.takeover(&mut executor, id).await;
        daemon.stop().await;
        drop(active);
        daemon = start(dir.path(), &provider).await;
        let stop = executor.expect(id, "stop").await;
        control = Control::open(&daemon, id, &token).await;
        stop.stopped().await;
        control.expect("paused").await;
        events = daemon.events(&client, id, events.cursor.unwrap()).await;
    } else {
        control.takeover(&mut executor, id).await;
        drop(click);
    }
    assert_eq!(capability(&daemon, id).await, "paused");
    assert!(provider.calls.try_recv().is_err());
    assert!(executor.incoming.try_recv().is_err());
    control.handback(&mut executor, id).await;
    let call = provider.next().await;
    let message = call.last_message().to_string();
    assert!(
        message.contains(if acknowledged {
            "Completed external operations for this Run"
        } else {
            "interrupted"
        }),
        "{message}"
    );
    args["page"] = json!(Uuid::new_v4());
    args["element"] = json!(Uuid::new_v4());
    load_native(&mut provider, call, action)
        .await
        .tools(&[("blind", action, args.clone())])
        .await;
    let call = tokio::select! {
        approval = pending(&mut events) => panic!("rediscovery cannot replace inspection: {approval}"),
        call = provider.next() => call,
    };
    assert!(
        call.last_message().to_string().contains("Inspect"),
        "{}",
        call.last_message()
    );
    let mut document = args.clone();
    document.as_object_mut().unwrap().remove("path");
    let element = document.as_object_mut().unwrap().remove("element").unwrap();
    load_native(&mut provider, call, READ)
        .await
        .tools(&[("inspect", READ, document)])
        .await;
    let inspection = pending(&mut events).await;
    assert_eq!(inspection["tool"], READ);
    decide(&daemon, id, &inspection, "approve").await;
    let read = executor.expect(id, "web_read").await;
    let revision = read.0["revision"].clone();
    let receipt = if acknowledged {
        "Order 1 received"
    } else {
        "Order status unknown"
    };
    let kind = if acknowledged { "file" } else { "button" };
    read.reply(json!({"status":"available","revision":revision,"screen":"active","browser_actions":true,"web":{"text":receipt,"elements":[{"kind":kind,"label":"Submit","element":element}]}})).await;
    let mut call = provider.next().await;
    assert!(call.last_message().to_string().contains(receipt));
    for (key, value) in [("account", "other"), ("url", "https://other.test/form")] {
        let mut wrong = args.clone();
        wrong[key] = json!(value);
        call.tools(&[(key, action, wrong)]).await;
        call = tokio::select! {
            _ = pending(&mut events) => panic!("the inspected {key} changed"),
            call = provider.next() => call,
        };
        assert!(call.last_message().to_string().contains("Inspect"));
    }
    if !acknowledged {
        call.tools(&[("uncertain", action, args.clone())]).await;
        call = provider.next().await;
        assert!(
            call.last_message()
                .to_string()
                .contains("may have taken effect")
        );
        call = load_native(&mut provider, call, action).await;
    }
    call.tools(&[("repeat", action, args)]).await;
    let repeat = pending(&mut events).await;
    assert_eq!(repeat["outcomeUnknown"], true, "{repeat}");
    decide(&daemon, id, &repeat, "deny").await;
    let call = provider.next().await;
    call.text("No repeat.").await;
    call.finish().await;
    assert_eq!(scheduled_result(&mut events).await["text"], "No repeat.");
    assert_eq!(executor.submissions.lock().unwrap().len(), 1);
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn handback_cannot_use_a_superseded_authorization_or_a_late_browser_observation() {
    const READ: &str = "bot_computer_browser_read";
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    let mut events = daemon.events(&client, id, 0).await;
    hook.accept(&daemon, &client, &json!(1)).await;
    let args = json!({"page":Uuid::new_v4(),"url":"https://supplier.test/form","account":"demo","identity_path":"/account"});
    let first = provider.next().await;
    load_native(&mut provider, first, READ)
        .await
        .tools(&[("inspect", READ, args.clone())])
        .await;
    decide(&daemon, id, &pending(&mut events).await, "approve").await;
    let late = executor.expect(id, "web_read").await;
    control.takeover(&mut executor, id).await;
    let revision = late.0["revision"].clone();
    late.reply(json!({"status":"available","revision":revision,"screen":"active","browser_actions":true,"web":{"text":"Private late statement","elements":[]}})).await;
    let task = &plans(&daemon, &client, id).await[0];
    assert_eq!(task["running"], true);
    let request = "Change the webhook to read only the local build report in my Agent Workspace.";
    let (mut stream, call, edited) = chat_tool(&daemon, &client, id, &mut provider, request, json!({"action":"edit","id":task["id"], "instructions":request,"permissionMode":"read_only", "evidence":request})).await;
    assert_eq!(edited["plan"]["permissionMode"], "read_only", "{edited}");
    chat_reply(call, &mut stream, "Changed.").await;
    assert!(executor.incoming.try_recv().is_err());
    control.handback(&mut executor, id).await;
    let next = provider.next().await;
    assert!(next.last_message().to_string().contains("interrupted"));
    assert!(!next.body.to_string().contains("Private late statement"));
    load_native(&mut provider, next, READ)
        .await
        .tools(&[("again", READ, args)])
        .await;
    let call = tokio::select! {
        _ = pending(&mut events) => panic!("stale task authority reached approval"),
        call = provider.next() => call,
    };
    assert!(
        call.last_message().to_string().contains("denied"),
        "{}",
        call.last_message()
    );
    call.text("Stopped at the previous target.").await;
    call.finish().await;
    scheduled_result(&mut events).await;
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn handback_preserves_one_time_intent_and_only_the_latest_periodic_occurrence() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    control.takeover(&mut executor, id).await;
    let request = "Check the parcel once in two seconds in Etc/UTC.";
    let mut once = create(request, 2);
    once["instructions"] = json!("Check the parcel once.");
    let (mut stream, call, saved) =
        chat_tool(&daemon, &client, id, &mut provider, request, once).await;
    assert!(saved["plan"]["id"].is_string(), "{saved}");
    chat_reply(call, &mut stream, "Scheduled once.").await;
    let request = "Check the parcel every three seconds in Etc/UTC.";
    let (mut stream, call, saved) = chat_tool(
        &daemon,
        &client,
        id,
        &mut provider,
        request,
        interval(request, 3),
    )
    .await;
    chat_reply(call, &mut stream, "Scheduled every three seconds.").await;
    let first = occurrence(&saved["plan"]);
    let latest = timeout(DEADLINE, async {
        loop {
            let tasks = plans(&daemon, &client, id).await;
            let periodic = tasks
                .iter()
                .find(|plan| plan["id"] == saved["plan"]["id"])
                .unwrap();
            if occurrence(periodic) >= first + 6000 {
                assert!(tasks.iter().all(|task| task["running"] == false));
                break occurrence(periodic) - 3000;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert!(provider.calls.try_recv().is_err());
    let mut events = daemon.events(&client, id, 0).await;
    control.handback(&mut executor, id).await;
    let (one, two) = (provider.next().await, provider.next().await);
    let (once, periodic) = if one.last_message().to_string().contains("parcel once.") {
        (one, two)
    } else {
        (two, one)
    };
    assert!(once.last_message().to_string().contains("parcel once."));
    assert_eq!(brief_data(&periodic), time_trigger(latest));
    once.text("Checked once.").await;
    once.finish().await;
    assert_eq!(scheduled_result(&mut events).await["text"], "Checked once.");
    periodic.text("Latest check.").await;
    periodic.finish().await;
    assert_eq!(scheduled_result(&mut events).await["text"], "Latest check.");
    assert_eq!(plans(&daemon, &client, id).await.len(), 1);
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn a_run_already_in_the_model_must_inspect_before_its_first_click_after_handback() {
    first_click_after_handback(ActionAttempt::Original).await;
}

#[tokio::test]
async fn an_action_retry_in_the_same_live_run_still_requires_inspection() {
    first_click_after_handback(ActionAttempt::Retry).await;
}

enum ActionAttempt {
    Original,
    Retry,
}

const CLICK: &str = "bot_computer_browser_click";

async fn request_click(provider: &mut Provider, call: ProviderCall) {
    load_native(provider, call, CLICK)
        .await
        .tools(&[(
            "submit",
            CLICK,
            json!({
                "page":Uuid::new_v4(), "element":Uuid::new_v4(), "url":"https://supplier.test/form",
                "account":"demo", "identity_path":"/account"
            }),
        )])
        .await;
}

async fn first_click_after_handback(attempt: ActionAttempt) {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    let mut events = daemon.events(&client, id, 0).await;
    hook.accept(&daemon, &client, &json!(1)).await;
    let active = provider.next().await;
    control.takeover(&mut executor, id).await;
    control.handback(&mut executor, id).await;
    let active = match attempt {
        ActionAttempt::Original => active,
        ActionAttempt::Retry => {
            active.text("Partial Action output").await;
            drop(active);
            let retry = provider.next().await;
            assert!(
                retry
                    .last_message()
                    .to_string()
                    .contains("Retry this Action")
            );
            retry
        }
    };

    request_click(&mut provider, active).await;
    let call = tokio::select! {
        _ = pending(&mut events) => panic!("discovery alone cannot authorize the first click"),
        call = provider.next() => call,
    };
    assert!(call.last_message().to_string().contains("Inspect"));
    call.text("Waiting for inspection.").await;
    call.finish().await;
    scheduled_result(&mut events).await;
    assert!(executor.incoming.try_recv().is_err());
    daemon.stop().await;
}

fn block_run_admission(dir: &Path) -> rusqlite::Connection {
    let db = rusqlite::Connection::open(dir.join("conversation/.metheus/metheus.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER block_admission BEFORE UPDATE OF active_run ON scheduled_tasks
         BEGIN SELECT RAISE(ABORT, 'admission unavailable'); END;",
    )
    .unwrap();
    db
}

#[tokio::test]
async fn handback_retries_a_failed_admission_without_another_notification() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let mut launch = command(dir.path(), &provider);
    launch.arg("--file-logs");
    let daemon = Daemon::launch(launch).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    control.takeover(&mut executor, id).await;
    hook.accept(&daemon, &client, &json!(42)).await;
    let db = block_run_admission(dir.path());
    control.handback(&mut executor, id).await;
    let log = dir
        .path()
        .join("conversation/.metheus/logs/agent-daemon.log");
    timeout(DEADLINE, async {
        while !std::fs::read_to_string(&log)
            .unwrap()
            .contains("storage_failed")
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first admission must have failed");
    db.execute_batch("DROP TRIGGER block_admission").unwrap();
    let run = provider.next().await;
    assert_eq!(brief_data(&run), json!([42]));
    run.text("Recovered.").await;
    run.finish().await;
}

#[tokio::test]
async fn restarting_before_writer_admission_preserves_handback_for_idle_and_interrupted_tasks() {
    for interrupted in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut executor = Executor::start(&dir.path().join("executor.sock"));
        let mut provider = Provider::start().await;
        let mut daemon = start(dir.path(), &provider).await;
        let client = http_client();
        let bot = daemon.create(&client).await;
        let id = bot_id(&bot);
        let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
        let token = pair(&daemon, &client, "controller").await;
        let mut control = Control::open(&daemon, id, &token).await;
        if interrupted {
            hook.accept(&daemon, &client, &json!(1)).await;
            let active = provider.next().await;
            control.takeover(&mut executor, id).await;
            daemon.stop().await;
            drop(active);
            daemon = start(dir.path(), &provider).await;
            executor.expect(id, "stop").await.stopped().await;
            control = Control::open(&daemon, id, &token).await;
            if control.state["status"] == "stopping" {
                control.expect("paused").await;
            }
        } else {
            control.takeover(&mut executor, id).await;
        }
        hook.accept(&daemon, &client, &json!(2)).await;
        let db = block_run_admission(dir.path());
        control.handback(&mut executor, id).await;
        daemon.stop().await;
        db.execute_batch("DROP TRIGGER block_admission").unwrap();
        daemon = start(dir.path(), &provider).await;
        let mut events = daemon.events(&client, id, 0).await;
        for _ in 0..=usize::from(interrupted) {
            let run = provider.next().await;
            request_click(&mut provider, run).await;
            let inspected = tokio::select! {
                _ = pending(&mut events) => panic!("handback inspection was skipped after restart"),
                call = provider.next() => call,
            };
            assert!(inspected.last_message().to_string().contains("Inspect"));
            inspected.text("Checked.").await;
            inspected.finish().await;
            scheduled_result(&mut events).await;
        }
    }
}

#[tokio::test]
async fn paused_restarts_do_not_spend_the_rerun_or_admit_its_overlap() {
    webhook_overlap(Rerun::Complete).await;
}

#[tokio::test]
async fn a_batch_behind_an_interrupted_rerun_still_requires_inspection() {
    webhook_overlap(Rerun::Interrupt).await;
}

enum Rerun {
    Complete,
    Interrupt,
}

async fn webhook_overlap(outcome: Rerun) {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let mut daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    hook.accept(&daemon, &client, &json!(1)).await;
    let active = provider.next().await;
    control.takeover(&mut executor, id).await;
    hook.accept(&daemon, &client, &json!(2)).await;
    for payload in [3, 4] {
        daemon.stop().await;
        daemon = start(dir.path(), &provider).await;
        let stop = executor.expect(id, "stop").await;
        control = Control::open(&daemon, id, &token).await;
        assert_eq!(control.state["status"], "stopping");
        hook.accept(&daemon, &client, &json!(payload)).await;
        stop.stopped().await;
        control.expect("paused").await;
        assert_eq!(plans(&daemon, &client, id).await[0]["running"], true);
        assert!(
            provider.calls.try_recv().is_err(),
            "a paused rerun was dispatched"
        );
    }
    drop(active);
    let mut events = daemon.events(&client, id, 0).await;
    control.handback(&mut executor, id).await;
    let rerun = provider.next().await;
    assert!(
        rerun
            .last_message()
            .to_string()
            .contains("rerun after an Agent Daemon restart")
    );
    assert_eq!(brief_data(&rerun), json!({"kind":"webhook","payload":1}));
    match outcome {
        Rerun::Complete => {
            rerun.text("First recovered.").await;
            rerun.finish().await;
            assert_eq!(
                scheduled_result(&mut events).await["text"],
                "First recovered."
            );
        }
        Rerun::Interrupt => {
            daemon.stop().await;
            drop(rerun);
            daemon = start(dir.path(), &provider).await;
            let failures = crate::scheduled_tasks::wait_for_failures(&daemon, &client, id, 1).await;
            assert_eq!(failures[0]["problem"]["code"], "scheduled_run_interrupted");
            events = daemon.events(&client, id, 0).await;
        }
    }
    let batch = provider.next().await;
    assert_eq!(brief_data(&batch), json!([2, 3, 4]));
    // This batch waited behind the recovered Run. It still crossed handback.
    request_click(&mut provider, batch).await;
    let batch = tokio::select! {
        _ = pending(&mut events) => panic!("a queued batch must inspect the current account too"),
        call = provider.next() => call,
    };
    assert!(batch.last_message().to_string().contains("Inspect"));
    assert!(executor.incoming.try_recv().is_err());
    // A new overlap accepted only after handback does not inherit the old batch's restriction.
    hook.accept(&daemon, &client, &json!(5)).await;
    batch.text("Batch finished.").await;
    batch.finish().await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "Batch finished."
    );
    let next = provider.next().await;
    assert_eq!(brief_data(&next), json!([5]));
    request_click(&mut provider, next).await;
    let approval = pending(&mut events).await;
    assert_eq!(approval["tool"], CLICK);
    decide(&daemon, id, &approval, "deny").await;
    let refused = provider.next().await;
    refused.text("No submission.").await;
    refused.finish().await;
    scheduled_result(&mut events).await;
    assert!(executor.incoming.try_recv().is_err());
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}

#[tokio::test]
async fn reopening_without_an_executor_preserves_the_bot_and_holds_runs_until_handback() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    control.takeover(&mut executor, id).await;
    daemon.stop().await;

    let mut offline = command(dir.path(), &provider);
    offline.env_remove("METHEUS_BOT_SCREEN_EXECUTOR");
    let daemon = Daemon::launch(offline).await;
    assert_eq!(capability(&daemon, id).await, "unsupported");
    assert_eq!(daemon.read(&client, id).await["bot"], bot);
    hook.accept(&daemon, &client, &json!({"build":42})).await;
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    daemon.stop().await;
    assert!(executor.incoming.try_recv().is_err());
    assert!(provider.calls.try_recv().is_err());

    let daemon = start(dir.path(), &provider).await;
    let stop = executor.expect(id, "stop").await;
    let mut control = Control::open(&daemon, id, &token).await;
    stop.stopped().await;
    control.expect("paused").await;
    let mut events = daemon.events(&client, id, 0).await;
    control.handback(&mut executor, id).await;
    let run = provider.next().await;
    assert_eq!(brief_data(&run), json!([{"build":42}]));
    run.text("Resumed.").await;
    run.finish().await;
    scheduled_result(&mut events).await;
    daemon.stop().await;
}

#[tokio::test]
async fn paused_webhooks_share_one_bounded_batch_and_other_bots_keep_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let b = daemon.create(&client).await;
    let id = bot_id(&a);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let other = Webhook::create(&daemon, &client, bot_id(&b), &mut provider).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    control.takeover(&mut executor, id).await;
    let batch = ["a", "b", "c", "d"].map(|letter| json!(letter.repeat(16 * 1024 - 2)));
    for payload in &batch {
        hook.accept(&daemon, &client, payload).await;
    }
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    let full = hook.deliver(&daemon, &client, &json!(1)).await;
    assert_eq!(full.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(full.headers()["retry-after"], "60");
    let mut events = daemon.events(&client, bot_id(&b), 0).await;
    other.accept(&daemon, &client, &json!({"build":5})).await;
    let run = provider.next().await;
    assert!(run.last_message().to_string().contains("build"));
    run.text("B finished.").await;
    run.finish().await;
    assert_eq!(scheduled_result(&mut events).await["text"], "B finished.");
    assert!(provider.calls.try_recv().is_err());
    assert!(executor.incoming.try_recv().is_err());
    let mut events = daemon.events(&client, id, 0).await;
    control.handback(&mut executor, id).await;
    let run = provider.next().await;
    assert_eq!(brief_data(&run), json!(batch));
    run.text("A finished.").await;
    run.finish().await;
    assert_eq!(scheduled_result(&mut events).await["text"], "A finished.");
    assert_eq!(plans(&daemon, &client, id).await[0]["running"], false);
    assert!(provider.calls.try_recv().is_err());
    daemon.stop().await;
}
