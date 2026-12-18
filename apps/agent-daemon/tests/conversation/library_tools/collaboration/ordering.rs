use super::super::super::{DEADLINE, FULL_CONTEXT_MODEL};
use super::*;
use reqwest::StatusCode;

#[tokio::test]
async fn chat_retry_and_answer_follow_admission_order_when_the_recipient_becomes_idle()
-> anyhow::Result<()> {
    for retry_first in [false, true] {
        admission_order(retry_first, false).await?;
    }
    Ok(())
}

#[tokio::test]
async fn chat_retry_and_answer_follow_admission_order_after_restart() -> anyhow::Result<()> {
    for retry_first in [false, true] {
        admission_order(retry_first, true).await?;
    }
    Ok(())
}

async fn admission_order(retry_first: bool, restart: bool) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Approver").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let b = daemon.create(&client).await;
    let (a, b) = (bot_id(&a), bot_id(&b));
    let original = "Describe the amber sample.";
    let mut failed = ReplyStream::new(daemon.send(&client, b, original).await);
    provider.next().await.exhaust_retries(&mut provider).await;
    assert_eq!(
        failed.expect("error").await["code"],
        "turn_provider_unavailable"
    );
    let id = daemon.read(&client, b).await["messages"][0]["id"]
        .as_i64()
        .unwrap();
    let mut busy = ReplyStream::new(daemon.send(&client, b, "Check another sample.").await);
    let held = provider.next().await;

    let mut chat = ReplyStream::new(daemon.send(&client, a, "Explain a tie vote.").await);
    provider
        .next()
        .await
        .tools(&[(
            "offer",
            "ask_bot",
            json!({"recipient":b, "task":"Describe tie breakers", "output":"answer"}),
        )])
        .await;
    let review = provider.next().await;
    review_input(&review);
    review.text(&assessment("proposal").to_string()).await;
    chat_reply(provider.next().await, &mut chat, "Please review.").await;
    let card = cards(&daemon, a).await.pop().unwrap();
    if retry_first {
        assert_eq!(
            daemon.retry_work(&client, b, id).await,
            StatusCode::ACCEPTED
        );
    }
    decide(&daemon, &card, &token, "approve").await?;
    if !retry_first {
        assert_eq!(
            daemon.retry_work(&client, b, id).await,
            StatusCode::ACCEPTED
        );
    }
    assert_eq!(
        daemon.retry_work(&client, b, id).await,
        StatusCode::CONFLICT
    );
    assert_eq!(cards(&daemon, b).await[0]["progress"]["status"], "queued");
    assert!(provider.calls.try_recv().is_err());
    let daemon = if restart {
        daemon.stop().await;
        Daemon::start_with_model(
            &dir.path().join("conversation/.metheus/metheus.sqlite3"),
            &provider,
            FULL_CONTEXT_MODEL,
        )
        .await
    } else {
        chat_reply(held, &mut busy, "Checked.").await;
        daemon
    };

    // A's report can run in parallel with B's retry after the answer commits.
    let mut calls = Vec::new();
    for _ in 0..3 {
        let call = provider.next().await;
        let tokens = call.body["max_tokens"]
            .as_u64()
            .or_else(|| call.body["max_completion_tokens"].as_u64());
        match tokens {
            Some(1536) => {
                assert_eq!(isolated_input(&call, 1536)["sender"], a);
                calls.push("answer");
                call.text(r#"{"answer":"Hold a runoff.","references":[]}"#)
                    .await;
            }
            Some(768) => {
                assert_eq!(isolated_input(&call, 768)["answer"], "Hold a runoff.");
                calls.push("report");
                call.text("A runoff is possible.").await;
            }
            _ => {
                assert!(
                    call.last_message()["content"]
                        .to_string()
                        .contains(original)
                );
                calls.push("retry");
                call.text("It is amber.").await;
            }
        }
    }
    assert_eq!(calls[0], if retry_first { "retry" } else { "answer" });
    calls.sort_unstable();
    assert_eq!(calls, ["answer", "report", "retry"]);
    wait_for_report(&daemon, a, &card["id"], "reported").await;
    tokio::time::timeout(DEADLINE, async {
        loop {
            let snapshot = daemon.snapshot(&client, b).await;
            let original = &snapshot["items"][0];
            assert_eq!(original["message"]["id"], id);
            if original["work"]["status"] == "completed" {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}
