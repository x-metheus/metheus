use super::super::super::{DEADLINE, FULL_CONTEXT_MODEL, assert_secret_free};
use super::*;

const TASK: &str = "Explain the Kestrel ballot procedure";
const ANSWER: &str = "Kestrel requires a second vote.";
const REPORT: &str = "A runoff is required.";

pub(super) async fn replay(daemon: &Daemon, bot: &str, token: &str) -> anyhow::Result<Value> {
    let response = http_client()
        .get(format!("{}/bots/{bot}/events", daemon.url))
        .bearer_auth(token)
        .header("Last-Event-ID", 0)
        .header("x-metheus-catch-up", "1")
        .send()
        .await?
        .error_for_status()?;
    let mut stream = ReplyStream::new(response);
    let mut events = Vec::new();
    tokio::time::timeout(DEADLINE, async {
        loop {
            let (name, data) = stream.next().await.unwrap();
            if name == "caught_up" {
                break;
            }
            events.push(data);
        }
    })
    .await?;
    Ok(Value::Array(events))
}

async fn check_logs(mut daemon: Daemon) -> anyhow::Result<()> {
    daemon.child.kill()?;
    for bytes in [daemon.stdout.await?, daemon.stderr.await?] {
        assert_secret_free(&bytes);
        for text in [TASK, ANSWER, REPORT] {
            assert!(!String::from_utf8_lossy(&bytes).contains(text));
        }
    }
    Ok(())
}

#[tokio::test]
async fn deleting_during_review_closes_the_provider_without_dispatching_a_proposal()
-> anyhow::Result<()> {
    for delete_sender in [true, false] {
        let dir = tempfile::tempdir()?;
        let mut provider = Provider::start().await;
        let (daemon, _) =
            host_tools::start_for_model(dir.path(), &provider, FULL_CONTEXT_MODEL).await;
        let client = http_client();
        let token = host_tools::pair(&daemon, &client, "Reviewer").await;
        let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
        let b = daemon.create(&client).await;
        let (a, b) = (bot_id(&a), bot_id(&b));
        let mut chat =
            ReplyStream::new(daemon.send_as(&client, a, "Explain voting.", &token).await);
        provider
            .next()
            .await
            .tools(&[(
                "ask",
                "ask_bot",
                json!({"recipient":b,"task":TASK,"output":"answer"}),
            )])
            .await;
        let review = provider.next().await;
        assert_eq!(review_input(&review)["task"], TASK);
        let deleted = if delete_sender { a } else { b };
        client
            .delete(format!("{}/bots/{deleted}", daemon.url))
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?;
        review.cancelled().await;
        if delete_sender {
            assert!(cards(&daemon, b).await.is_empty());
        } else {
            let call = provider.next().await;
            assert!(!output(&call, "ask").contains("accepted"));
            chat_reply(call, &mut chat, "Could not send.").await;
            assert_eq!(
                cards(&daemon, a).await[0]["progress"]["reason"],
                "source_unavailable"
            );
            assert!(!replay(&daemon, a, &token).await?.to_string().contains(TASK));
        }
        check_logs(daemon).await?;
        assert!(provider.calls.try_recv().is_err());
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Stage {
    Proposed,
    Queued,
    Answering,
    PendingDelivery,
    Reporting,
    Reported,
}

#[tokio::test]
async fn deleting_either_participant_fences_dispatch_and_recovery() -> anyhow::Result<()> {
    for stage in [
        Stage::Proposed,
        Stage::Queued,
        Stage::Answering,
        Stage::PendingDelivery,
        Stage::Reporting,
        Stage::Reported,
    ] {
        for sender in [false, true] {
            eprintln!("deleting sender={sender} at {stage:?}");
            deletion(stage, sender).await?;
        }
    }
    Ok(())
}

async fn deletion(stage: Stage, delete_sender: bool) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Approver").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let b = daemon.create(&client).await;
    let (a, b) = (bot_id(&a), bot_id(&b));
    let (deleted, survivor) = if delete_sender { (a, b) } else { (b, a) };
    let mut chat = ReplyStream::new(
        daemon
            .send_as(&client, a, "How does voting work?", &token)
            .await,
    );
    provider
        .next()
        .await
        .tools(&[(
            "proposal",
            "ask_bot",
            json!({"recipient":b,"task":TASK,"output":"answer"}),
        )])
        .await;
    let review = provider.next().await;
    assert_eq!(review_input(&review)["task"], TASK);
    review.text(&assessment("proposal").to_string()).await;
    chat_reply(provider.next().await, &mut chat, "Review the request.").await;
    let proposal = cards(&daemon, a).await.pop().unwrap();
    let busy = if stage == Stage::Queued {
        let stream = ReplyStream::new(daemon.send(&client, b, "Finish another job first.").await);
        Some((stream, provider.next().await))
    } else {
        None
    };
    if stage != Stage::Proposed {
        decide(&daemon, &proposal, &token, "approve").await?;
    }
    let main = rusqlite::Connection::open(&db)?;
    main.busy_timeout(DEADLINE)?;
    let held = match stage {
        Stage::Proposed => None,
        Stage::Queued => {
            assert_eq!(cards(&daemon, b).await[0]["progress"]["status"], "queued");
            None
        }
        _ => {
            let answer = provider.next().await;
            isolated_input(&answer, 1536);
            if stage == Stage::Answering {
                Some(answer)
            } else {
                if stage == Stage::PendingDelivery {
                    // Let acceptance commit. Hold only the subsequent delivery transaction.
                    main.execute_batch(
                        "CREATE TRIGGER hold_delivery BEFORE UPDATE ON collaboration_requests
                        WHEN json_extract(OLD.progress,'$.state.kind')='pending_delivery'
                        BEGIN SELECT RAISE(ABORT,'injected delivery fault'); END;",
                    )?;
                }
                answer
                    .text(&json!({"answer":ANSWER,"references":[]}).to_string())
                    .await;
                if stage == Stage::PendingDelivery {
                    tokio::time::timeout(DEADLINE, async {
                        while cards(&daemon, a).await[0]["progress"]["status"] != "pending_delivery"
                        {
                            tokio::task::yield_now().await;
                        }
                    })
                    .await?;
                    None
                } else {
                    let report = provider.next().await;
                    assert_eq!(isolated_input(&report, 768)["answer"], ANSWER);
                    if stage == Stage::Reported {
                        report.text(REPORT).await;
                        wait_for_report(&daemon, a, &proposal["id"], "reported").await;
                        None
                    } else {
                        Some(report)
                    }
                }
            }
        }
    };
    let delete = || {
        client
            .delete(format!("{}/bots/{deleted}", daemon.url))
            .bearer_auth(&token)
            .send()
    };
    if stage == Stage::Answering {
        main.execute_batch("CREATE TRIGGER reject_marker BEFORE INSERT ON pending_library_deletions BEGIN SELECT RAISE(ABORT,'injected'); END;")?;
        assert!(delete().await?.status().is_server_error());
        assert_eq!(cards(&daemon, b).await[0]["progress"]["status"], "running");
        main.execute_batch("DROP TRIGGER reject_marker")?;
    }
    assert_eq!(delete().await?.status(), reqwest::StatusCode::NO_CONTENT);
    if let Some(call) = held {
        call.cancelled().await;
    }
    if let Some((mut stream, call)) = busy {
        if delete_sender {
            chat_reply(call, &mut stream, "Finished.").await;
        } else {
            call.cancelled().await;
        }
    }
    if stage == Stage::PendingDelivery {
        main.execute_batch("DROP TRIGGER hold_delivery")?;
    }
    drop(main);
    let before = cards(&daemon, survivor).await;
    check_logs(daemon).await?;
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    assert_eq!(cards(&daemon, survivor).await, before);
    assert_eq!(
        client
            .get(format!("{}/bots/{deleted}", daemon.url))
            .bearer_auth(&token)
            .send()
            .await?
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    let delivered = matches!(stage, Stage::Reporting | Stage::Reported);
    if delete_sender && stage == Stage::Proposed {
        assert!(before.is_empty());
    } else {
        assert_eq!(before.len(), 1);
        assert_eq!(before[0]["referencesUnavailable"], true);
        let progress = &before[0]["progress"];
        if delivered {
            assert_eq!(progress["status"], "completed");
            assert_eq!(
                progress["report"]["status"],
                if stage == Stage::Reported {
                    "reported"
                } else {
                    "stopped"
                }
            );
        } else {
            assert_eq!(progress["reason"], "source_unavailable");
        }
    }
    let reported = stage == Stage::Reported && !delete_sender;
    for view in [
        daemon.snapshot(&client, survivor).await,
        replay(&daemon, survivor, &token).await?,
    ] {
        let wire = view.to_string();
        assert_eq!(wire.contains(ANSWER), delivered);
        assert_eq!(wire.contains(REPORT), reported);
        assert_eq!(wire.contains(TASK), delivered);
    }
    let history = daemon.read(&client, survivor).await.to_string();
    assert!(!history.contains(TASK) && !history.contains(ANSWER));
    assert_eq!(history.contains(REPORT), reported);
    let mut next = ReplyStream::new(daemon.send(&client, survivor, "Let's change topics.").await);
    let call = provider.next().await;
    assert!(!call.body.to_string().contains(TASK) && !call.body.to_string().contains(ANSWER));
    if stage == Stage::PendingDelivery {
        let call = load_native(&mut provider, call, "library_search").await;
        call.tools(&[
            (
                "look",
                "recall",
                json!({"query":"Kestrel","scope":"source_bot"}),
            ),
            (
                "find",
                "library_search",
                json!({"query":"Kestrel","scope":"source_bot"}),
            ),
        ])
        .await;
        let call = provider.next().await;
        for (tool, key) in [("look", "messages"), ("find", "hits")] {
            let result: Value = serde_json::from_str(&output(&call, tool))?;
            assert_eq!(result[key], json!([]));
        }
        chat_reply(call, &mut next, "No matches.").await;
    } else {
        chat_reply(call, &mut next, "OK.").await;
    }
    check_logs(daemon).await?;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}
