//! Exercise the worker that owns the claim, including its next Conversation turn.
use super::super::super::{DEADLINE, FULL_CONTEXT_MODEL};
use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    Review,
    Claim,
    Reserve,
    Answer,
    Delivery,
    Report,
}

#[tokio::test]
async fn failed_review_never_authorizes_after_an_uncertain_receipt() -> anyhow::Result<()> {
    exercise(Fault::Review).await
}

#[tokio::test]
async fn failed_claim_keeps_its_queue_position_and_retries_before_spending() -> anyhow::Result<()> {
    exercise(Fault::Claim).await
}

#[tokio::test]
async fn failed_delivery_retries_without_resending_the_answer() -> anyhow::Result<()> {
    exercise(Fault::Delivery).await
}

#[tokio::test]
async fn failed_reservation_releases_chat_without_spending() -> anyhow::Result<()> {
    exercise(Fault::Reserve).await
}

#[tokio::test]
async fn failed_answer_acceptance_releases_chat_without_resending() -> anyhow::Result<()> {
    exercise(Fault::Answer).await
}

#[tokio::test]
async fn failed_publication_preserves_delivery_and_releases_chat() -> anyhow::Result<()> {
    exercise(Fault::Report).await
}

async fn exercise(fault: Fault) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Approver").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let b = daemon.create(&client).await;
    let (a, b) = (bot_id(&a), bot_id(&b));
    let mut chat = ReplyStream::new(
        daemon
            .send_as(&client, a, "How do tides work?", &token)
            .await,
    );
    provider
        .next()
        .await
        .tools(&[(
            "ask",
            "ask_bot",
            json!({"recipient":b,"task":"Explain tides", "output":"answer"}),
        )])
        .await;
    let review = provider.next().await;
    review_input(&review);
    let connection = rusqlite::Connection::open(&db)?;
    connection.busy_timeout(DEADLINE)?;
    let mut diagnostics = daemon.diagnostics.subscribe();
    let condition = match fault {
        Fault::Review => "json_extract(NEW.progress,'$.state.kind')='proposed'",
        Fault::Claim => {
            "json_extract(OLD.progress,'$.state.kind')='queued' AND json_extract(NEW.progress,'$.state.kind')='claimed'"
        }
        Fault::Delivery => {
            "json_extract(OLD.progress,'$.state.kind')='pending_delivery' AND json_extract(NEW.progress,'$.state.kind')='queued' AND json_extract(NEW.progress,'$.delivered_at') IS NOT NULL"
        }
        Fault::Reserve => {
            "json_array_length(NEW.progress,'$.calls') > json_array_length(OLD.progress,'$.calls')"
        }
        Fault::Answer => "json_extract(NEW.progress,'$.state.kind')='pending_delivery'",
        Fault::Report => "json_extract(NEW.progress,'$.state.kind')='reported'",
    };
    // SQLite reports RAISE(ABORT) as SQLITE_CONSTRAINT. Give abandonment a
    // distinct cause (abs(i64::MIN) raises SQLITE_ERROR) so its retries can
    // never be mistaken for the target write. Neither error can commit.
    connection.execute_batch(&format!(
        "CREATE TRIGGER refuse_write BEFORE UPDATE ON collaboration_requests
        BEGIN SELECT CASE
            WHEN {condition} THEN RAISE(ABORT,'temporary storage failure')
            WHEN json_extract(NEW.progress,'$.state.kind')='stopped' THEN abs(-9223372036854775808)
        END; END;"
    ))?;
    review.text(&assessment("proposal").to_string()).await;
    let reply = provider.next().await;
    let receipt: Value = serde_json::from_str(&output(&reply, "ask"))?;
    chat_reply(reply, &mut chat, "Checked.").await;
    let answer_text = "The moon attracts water.";
    if fault == Fault::Review {
        assert_eq!(receipt["status"], "uncertain");
    } else {
        assert_eq!(receipt["status"], "awaiting_approval");
        decide(&daemon, &cards(&daemon, a).await[0], &token, "approve").await?;
        if !matches!(fault, Fault::Reserve | Fault::Claim) {
            let answer = provider.next().await;
            isolated_input(&answer, 1536);
            answer
                .text(&json!({"answer":answer_text,"references":[]}).to_string())
                .await;
            if fault == Fault::Report {
                let report = provider.next().await;
                assert_eq!(isolated_input(&report, 768)["answer"], answer_text);
                report.text("The moon causes tides.").await;
            }
        }
    }
    // Only this request has a constraint trigger. Expect the target failure
    // and its retry, or the failure followed by abandonment and its retry.
    let required: &[&str] = match fault {
        Fault::Claim | Fault::Delivery => &["ConstraintViolation", "ConstraintViolation"],
        _ => &["ConstraintViolation", "Unknown", "Unknown"],
    };
    let mut failures = 0;
    tokio::time::timeout(DEADLINE, async {
        while failures < required.len() {
            let line = diagnostics.recv().await.expect("daemon diagnostics");
            let message = String::from_utf8_lossy(&line);
            if message.contains("storage_failed") {
                assert!(
                    message.contains(required[failures]),
                    "unexpected storage error: {message}"
                );
                failures += 1;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{fault:?} observed {failures} of {required:?} write failures"));
    let (affected, other) = match fault {
        Fault::Review | Fault::Delivery | Fault::Report => (a, b),
        Fault::Claim | Fault::Reserve | Fault::Answer => (b, a),
    };
    let mut unrelated = ReplyStream::new(daemon.send(&client, other, "A separate question.").await);
    chat_reply(provider.next().await, &mut unrelated, "Still available.").await;
    let before = cards(&daemon, a).await;
    let progress = &before[0]["progress"];
    match fault {
        Fault::Review => assert_eq!(progress["status"], "reviewing"),
        Fault::Claim => assert_eq!(progress["status"], "queued"),
        Fault::Delivery => assert_eq!(progress["status"], "pending_delivery"),
        Fault::Report => assert_eq!(progress["report"]["status"], "running"),
        _ => assert_eq!(progress["status"], "running"),
    }
    let mut next = ReplyStream::new(daemon.send(&client, affected, "Can we continue?").await);
    if fault == Fault::Delivery {
        // Pending delivery has no foreground slot on A yet.
        chat_reply(provider.next().await, &mut next, "Yes.").await;
    }
    let mut events = daemon.events(&client, a, 0).await;
    connection.execute_batch("DROP TRIGGER refuse_write")?;
    if fault == Fault::Claim {
        let answer = provider.next().await;
        isolated_input(&answer, 1536);
        answer
            .text(&json!({"answer":answer_text,"references":[]}).to_string())
            .await;
        // The separate report on A may race B's newly released chat.
        let first = provider.next().await;
        let second = provider.next().await;
        let (report, chat) =
            if first.body["max_tokens"] == 768 || first.body["max_completion_tokens"] == 768 {
                (first, second)
            } else {
                (second, first)
            };
        assert_eq!(isolated_input(&report, 768)["answer"], answer_text);
        report.text("The moon causes tides.").await;
        chat_reply(chat, &mut next, "Yes.").await;
    } else if fault == Fault::Delivery {
        let report = provider.next().await;
        assert_eq!(isolated_input(&report, 768)["answer"], answer_text);
        report.text("The moon causes tides.").await;
    }
    // Chat can leave the failed write on its longest backoff before the
    // trigger is removed. Bound the actual terminal event by the harness deadline.
    let settled = tokio::time::timeout(DEADLINE, async {
        loop {
            let event = events.until("item").await;
            let progress = &event["collaboration"]["progress"];
            let done = match fault {
                Fault::Claim | Fault::Delivery => progress["report"]["status"] == "reported",
                Fault::Report => progress["report"]["status"] == "stopped",
                _ => progress["status"] == "stopped",
            };
            if done {
                break cards(&daemon, a).await;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{fault:?} remained claimed after storage recovered"));
    if !matches!(fault, Fault::Claim | Fault::Delivery) {
        chat_reply(provider.next().await, &mut next, "Yes.").await;
    }
    let progress = &settled[0]["progress"];
    match fault {
        Fault::Review | Fault::Answer => assert_eq!(progress["reason"], "uncertain"),
        Fault::Reserve => assert_eq!(progress["reason"], "failed"),
        Fault::Report => {
            assert_eq!(progress["text"], answer_text);
            assert_eq!(progress["report"]["reason"], "uncertain");
        }
        Fault::Claim | Fault::Delivery => assert_eq!(progress["text"], answer_text),
    }
    if fault == Fault::Review {
        assert!(cards(&daemon, b).await.is_empty());
    }
    drop(connection);
    daemon.stop().await;
    let daemon = Daemon::start_with_model(&db, &provider, FULL_CONTEXT_MODEL).await;
    assert_eq!(cards(&daemon, a).await, settled);
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}
