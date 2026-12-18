use super::super::super::{DEADLINE, FULL_CONTEXT_MODEL, subagent_reports};
use super::*;

#[tokio::test]
async fn cancelling_or_losing_a_reserved_report_preserves_delivery_without_resending()
-> anyhow::Result<()> {
    for reason in ["cancelled", "source_unavailable", "uncertain"] {
        let dir = tempfile::tempdir()?;
        let mut provider = Provider::start().await;
        let (daemon, _) =
            host_tools::start_for_model(dir.path(), &provider, FULL_CONTEXT_MODEL).await;
        let client = http_client();
        let token = host_tools::pair(&daemon, &client, "Approver").await;
        let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
        let b = daemon.create(&client).await;
        let a = bot_id(&a);
        let mut chat = ReplyStream::new(
            daemon
                .send_as(&client, a, "How do ballots work?", &token)
                .await,
        );
        provider
            .next()
            .await
            .tools(&[(
                "proposal",
                "ask_bot",
                json!({"recipient":bot_id(&b), "task":"Explain ballots", "output":"answer"}),
            )])
            .await;
        let review = provider.next().await;
        review_input(&review);
        review.text(&assessment("proposal").to_string()).await;
        chat_reply(provider.next().await, &mut chat, "Review the request.").await;
        let proposal = cards(&daemon, a).await.pop().unwrap();
        decide(&daemon, &proposal, &token, "approve").await?;
        let answer = provider.next().await;
        isolated_input(&answer, 1536);
        let text = "A ballot records the voter's choice.";
        answer
            .text(&json!({"answer":text,"references":[]}).to_string())
            .await;
        let report = provider.next().await;
        assert_eq!(isolated_input(&report, 768)["answer"], text);
        match reason {
            "cancelled" => {
                let item = cards(&daemon, a).await.pop().unwrap();
                decide(&daemon, &item, &token, "cancel").await?;
                report.cancelled().await;
            }
            "source_unavailable" => {
                host_tools::set_permissions(
                    &daemon,
                    json!({"mode":"automatic_review", "alwaysAsk":[], "allowWithoutAsking":[]}),
                )
                .await;
                report.cancelled().await;
                for bot in [a, bot_id(&b)] {
                    let item = cards(&daemon, bot).await.pop().unwrap();
                    assert_eq!(item["referencesUnavailable"], true);
                }
            }
            _ => {} // Simulate a crash with the reserved report still in flight.
        }
        daemon.stop().await;
        let daemon = Daemon::start_with_model(
            &dir.path().join("conversation/.metheus/metheus.sqlite3"),
            &provider,
            FULL_CONTEXT_MODEL,
        )
        .await;
        let result = wait_for_report(&daemon, a, &proposal["id"], "stopped").await;
        assert_eq!(result["text"], text);
        assert_eq!(result["status"], "completed");
        assert_eq!(result["report"]["reason"], reason);
        let mut next = ReplyStream::new(daemon.send(&client, a, "Change topic.").await);
        let call = provider.next().await;
        assert!(!call.body.to_string().contains(text));
        chat_reply(call, &mut next, "OK.").await;
        daemon.stop().await;
        assert!(provider.calls.try_recv().is_err());
    }
    Ok(())
}

#[tokio::test]
async fn either_card_can_stop_a_group_including_the_running_follow_up() -> anyhow::Result<()> {
    for initiator in [0, 1] {
        let dir = tempfile::tempdir()?;
        let mut provider = Provider::start().await;
        let (daemon, _) =
            host_tools::start_for_model(dir.path(), &provider, FULL_CONTEXT_MODEL).await;
        let client = http_client();
        let first = host_tools::pair(&daemon, &client, "First").await;
        let second = host_tools::pair(&daemon, &client, "Second").await;
        let origin = daemon.create_with(&client, json!({"name":"Atlas"})).await;
        let a = bot_id(&origin);
        let mut chat = ReplyStream::new(
            daemon
                .send_as(&client, a, "Compare ballot options.", &first)
                .await,
        );
        let mut root = provider.next().await;
        for name in ["Birch", "Cedar"] {
            let bot = daemon.create_with(&client, json!({"name":name})).await;
            root.tools(&[(name, "ask_bot", json!({"recipient":bot_id(&bot), "task":"Explain ballot options", "output":"answer"}))]).await;
            let review = provider.next().await;
            assert_eq!(review_input(&review)["recipient"]["id"], bot_id(&bot));
            review.text(&assessment("proposal").to_string()).await;
            root = provider.next().await;
        }
        chat_reply(root, &mut chat, "Please review both requests.").await;
        let proposals = cards(&daemon, a).await;
        assert_eq!(proposals.len(), 2);
        decide(&daemon, &proposals[0], &first, "approve").await?;
        let answer = provider.next().await;
        isolated_input(&answer, 1536);
        answer
            .text(r#"{"answer":"Use a paper ballot.","references":[]}"#)
            .await;
        let report = provider.next().await;
        assert_eq!(
            isolated_input(&report, 768)["answer"],
            "Use a paper ballot."
        );
        decide(&daemon, &proposals[1], &second, "approve").await?;
        let sibling = provider.next().await;
        isolated_input(&sibling, 1536);
        let active = cards(&daemon, a).await;
        assert_eq!(active[0]["progress"]["report"]["status"], "running");
        let card = &active[initiator];
        decide(&daemon, card, &first, "cancel_group").await?;
        decide(&daemon, card, &second, "cancel_group").await?;
        let stopped = cards(&daemon, a).await;
        assert_eq!(stopped[0]["progress"]["status"], "completed");
        assert_eq!(stopped[0]["progress"]["text"], "Use a paper ballot.");
        let cancelled = json!({"status":"stopped", "reason":"cancelled"});
        assert_eq!(stopped[0]["progress"]["report"], cancelled);
        assert_eq!(stopped[1]["progress"], cancelled);
        for (old, new) in active.iter().zip(&stopped) {
            assert_eq!(new["version"], old["version"].as_i64().unwrap() + 1);
        }
        report.cancelled().await;
        sibling.cancelled().await;
        daemon.stop().await;
        let daemon = Daemon::start_with_model(
            &dir.path().join("conversation/.metheus/metheus.sqlite3"),
            &provider,
            FULL_CONTEXT_MODEL,
        )
        .await;
        decide(&daemon, card, &second, "cancel_group").await?;
        assert_eq!(cards(&daemon, a).await, stopped);
        daemon.stop().await;
        assert!(provider.calls.try_recv().is_err());
    }
    Ok(())
}

#[tokio::test]
async fn three_targets_keep_independent_outcomes_and_one_report_across_restart()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(dir.path(), &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Approver").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let a = bot_id(&a);
    let mut chat = ReplyStream::new(
        daemon
            .send_as(
                &client,
                a,
                "What are my voting options? Private-root-81",
                &token,
            )
            .await,
    );
    let mut root = provider.next().await;
    let mut counts = [0; 3];
    for (name, tool) in [("Birch", "first"), ("Cedar", "second"), ("Dawn", "third")] {
        let bot = daemon.create_with(&client, json!({"name":name})).await;
        root.tools(&[(
            tool,
            "ask_bot",
            json!({"recipient":bot_id(&bot), "task":"Describe a voting option", "output":"answer"}),
        )])
        .await;
        let review = provider.next().await;
        counts[0] += 1;
        assert_eq!(review_input(&review)["recipient"]["id"], bot_id(&bot));
        review.text(&assessment("proposal").to_string()).await;
        root = provider.next().await;
        assert_eq!(
            serde_json::from_str::<Value>(&output(&root, tool))?["status"],
            "awaiting_approval"
        );
    }
    chat_reply(root, &mut chat, "Please review these requests.").await;
    let requests = cards(&daemon, a).await;
    assert_eq!(requests.len(), 3);
    let mut calls = Vec::new();
    for proposal in &requests {
        assert_eq!(
            proposal["originatingMessage"],
            requests[0]["originatingMessage"]
        );
        decide(&daemon, proposal, &token, "approve").await?;
        let call = provider.next().await;
        counts[1] += 1;
        assert_eq!(isolated_input(&call, 1536)["sender"], a);
        assert!(!call.body.to_string().contains("Private-root-81"));
        calls.push(call);
    }
    let cancelled = calls.pop().unwrap();
    let active = cards(&daemon, a).await;
    let last = active
        .iter()
        .find(|c| c["id"] == requests[2]["id"])
        .unwrap();
    decide(&daemon, last, &token, "cancel").await?;
    cancelled.cancelled().await;
    calls
        .pop()
        .unwrap()
        .text(r#"{"answer":"Made up","references":[5]}"#)
        .await;
    let answer = "An independent second round is possible. Hidden-input-27";
    calls
        .pop()
        .unwrap()
        .text(&json!({"answer":answer,"references":[]}).to_string())
        .await;
    let report = provider.next().await;
    counts[2] += 1;
    let input = isolated_input(&report, 768);
    assert_eq!(input["answer"], answer);
    assert_eq!(input["recipient"], requests[0]["recipient"]);
    assert!(!report.body.to_string().contains("Private-root-81"));
    let published = "A runoff is an option.";
    report.text(published).await;
    wait_for_report(&daemon, a, &requests[0]["id"], "reported").await;
    let results = tokio::time::timeout(DEADLINE, async {
        loop {
            let items = cards(&daemon, a).await;
            if items
                .iter()
                .filter(|item| item["progress"]["status"] == "stopped")
                .count()
                == 2
            {
                break items;
            }
            tokio::task::yield_now().await;
        }
    })
    .await?;
    for (index, reason) in [(1, "failed"), (2, "cancelled")] {
        let result = results
            .iter()
            .find(|item| item["id"] == requests[index]["id"])
            .unwrap();
        assert_eq!(
            result["progress"],
            json!({"status":"stopped", "reason":reason})
        );
    }
    daemon.stop().await;
    let daemon = Daemon::start_with_model(
        &dir.path().join("conversation/.metheus/metheus.sqlite3"),
        &provider,
        FULL_CONTEXT_MODEL,
    )
    .await;
    assert_eq!(cards(&daemon, a).await, results);
    for request in &requests {
        let incoming = cards(&daemon, request["recipient"].as_str().unwrap()).await;
        assert_eq!(incoming.len(), 1);
        let other = results
            .iter()
            .find(|item| item["id"] == request["id"])
            .unwrap();
        assert_eq!(incoming[0]["progress"], other["progress"]);
    }
    let mut next = ReplyStream::new(daemon.send(&client, a, "Any updates?").await);
    let call = provider.next().await;
    subagent_reports::assert_collaboration_separate(
        &daemon.snapshot(&client, a).await,
        &call,
        "Hidden-input-27",
        published,
    );
    chat_reply(call, &mut next, "Done.").await;
    daemon.stop().await;
    assert_eq!(counts, [3, 3, 1]);
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}
