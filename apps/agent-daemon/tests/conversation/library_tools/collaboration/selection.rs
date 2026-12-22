//! A source marker selects an observation. Only the user's action can resolve a tie.
use super::super::{ProviderCall, attachments};
use super::*;
use uuid::Uuid;

async fn upload(daemon: &Daemon, token: &str, bot: &str, name: &str) -> anyhow::Result<()> {
    let url = format!("{}/bots/{bot}", daemon.url);
    let client = http_client();
    let receipt: Value = attachments::upload(&client, &url, token, "library", Uuid::new_v4(), name)
        .body(format!("Voting closes at noon. Record {}.", Uuid::new_v4()))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let doc = serde_json::from_value(receipt["document_id"].clone())?;
    attachments::wait_for_parse(&client, token, &url, doc, "ready").await?;
    Ok(())
}

pub(super) async fn search(
    provider: &mut Provider,
    query: &str,
) -> anyhow::Result<(ProviderCall, Vec<Value>)> {
    let first = provider.next().await;
    let call = load_native(provider, first, "library_search").await;
    call.tools(&[(
        "find",
        "library_search",
        json!({"scope":"source_bot", "query":query}),
    )])
    .await;
    let root = provider.next().await;
    let hits = serde_json::from_str::<Value>(&output(&root, "find"))?["hits"].take();
    Ok((root, serde_json::from_value(hits)?))
}

pub(super) fn ask(hit: &Value, task: &str) -> Value {
    json!({"recipient":hit["bot_id"], "source_link":hit["source_link"], "output":"summary", "task":task})
}

async fn check_document_tasks(
    file: &str,
    refused: &[(&str, &str)],
    allowed: &str,
) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(
        dir.path(),
        &provider,
        super::super::super::FULL_CONTEXT_MODEL,
    )
    .await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let b = daemon.create(&client).await;
    let (a, b) = (bot_id(&a), bot_id(&b));
    upload(&daemon, &token, b, file).await?;
    let question = format!("Ask Lumen to summarize {file}.");
    let mut chat = ReplyStream::new(daemon.send_as(&client, a, &question, &token).await);
    let (mut root, hits) = search(&mut provider, file).await?;
    let hit = &hits[0];
    assert_eq!(hit["title"], file);
    for &(id, task) in refused {
        root.tools(&[(id, "ask_bot", ask(hit, task))]).await;
        root = provider.next().await;
        assert_ne!(root.body["max_tokens"], 256, "spent a review on {id}");
        assert_eq!(
            serde_json::from_str::<Value>(&output(&root, id))?["status"],
            "refused",
            "{id}"
        );
    }
    for bot in [a, b] {
        assert!(cards(&daemon, bot).await.is_empty());
    }
    root.tools(&[("offer", "ask_bot", ask(hit, allowed))]).await;
    let review = provider.next().await;
    assert_eq!(review_input(&review)["task"], allowed);
    review.text(&assessment("proposal").to_string()).await;
    let receipt = provider.next().await;
    assert_eq!(
        serde_json::from_str::<Value>(&output(&receipt, "offer"))?["status"],
        "awaiting_approval"
    );
    chat_reply(receipt, &mut chat, "Please confirm.").await;
    assert_eq!(cards(&daemon, a).await.len(), 1);
    assert!(cards(&daemon, b).await.is_empty());
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn explicit_paths_cannot_start_review_or_propose_contact() -> anyhow::Result<()> {
    check_document_tasks(
        "ballot.md",
        &[
            ("absolute", r#"Summarize "/home/user/ballot.md"."#),
            ("parent", "Résumé de «../ballot.md»"),
            ("current", "请总结：./ballot.md。"),
            ("home", "「~/ballot.md」を要約して"),
            ("drive", r"Summarize C:\Work\ballot.md"),
            ("nested", "Summarize private/board/ballot.md."),
            ("tail", "See board/annual general ballot.md."),
            (
                "nested_tail",
                "When does voting end in minutes/board/annual general ballot.md?",
            ),
            ("relative", "Read “board/ballot.md” for me."),
            ("unicode", "请读一下「组织/会议/表决.md」。"),
            ("combining", "Résumé de «comité/résultats-2.csv»."),
            ("hidden", "Look in archive/.notes."),
            (
                "raw",
                "Summarize the yes/no choice and 2/3 threshold in “ballot.md” on 2026/05/20.",
            ),
        ],
        "Summarize the yes or no choice and two-thirds threshold in “ballot.md” on 2026-05-20.",
    )
    .await
}

#[tokio::test]
async fn a_question_about_a_title_can_start_review_but_links_cannot() -> anyhow::Result<()> {
    check_document_tasks(
        "board minutes.md",
        &[
            ("query", "Check board minutes.md?token=demo."),
            ("domain", "Check sample.org?file=demo."),
            ("flag", "Check sample.org?preview."),
            ("link", "Check sample.org/files."),
            ("quoted", "Read “minutes/board minutes.md”."),
            ("plain", "Summarize committee/board minutes.md for me."),
            ("nested", "请总结「内部/会议/投票 结果（终稿）.ods」。"),
            ("unrelated", "Read payroll/April salaries (final).xlsx."),
            ("apostrophe", "Résumé de «comité/l’ordre du jour 2026.pdf»."),
            (
                "raw",
                "What is the 2/3 threshold for the yes/no vote in board minutes.md?",
            ),
        ],
        "What is the two-thirds threshold for the yes or no vote in board minutes.md?",
    )
    .await
}

#[tokio::test]
async fn a_question_can_end_in_a_multi_dot_title_but_cannot_contain_separators()
-> anyhow::Result<()> {
    check_document_tasks(
        "board.minutes.md",
        &[
            ("path", "Read minutes/board.minutes.md."),
            ("tail", "Read archive/old board.minutes.md."),
            ("short", "Read hr/pay board.minutes.md."),
            ("long", "Read payroll/pay board.minutes.md."),
            ("wrapped", "Read “hr/pay board.minutes.md”."),
            ("overlap", "Read hr/pay list board.minutes.md."),
            ("query", "What is in board.minutes.md?preview"),
            ("raw", "What is the yes/no result in board.minutes.md?"),
            ("backslash", r"Which option won, yes\no?"),
            ("standalone", "Did the motion pass / fail?"),
            ("ratio", "Did 2/3 approve?"),
            ("date", "Was it decided on 2026/05/20?"),
        ],
        "What is the yes or no result in board.minutes.md?",
    )
    .await
}

#[tokio::test]
async fn review_compares_original_input_with_the_exact_task_sent_to_the_recipient()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(
        dir.path(),
        &provider,
        super::super::super::FULL_CONTEXT_MODEL,
    )
    .await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let b = daemon.create(&client).await;
    let (a, b) = (bot_id(&a), bot_id(&b));
    let file = "committee.report.v3.md";
    upload(&daemon, &token, b, file).await?;
    let original = r"Ask Lumen to summarize the yes/no voting deadline on 2026/05/20 in committee.report.v3.md. Keep my C:\Notes private.";
    let task = "Summarize the deadline for voting yes or no on 2026-05-20.";
    let mut chat = ReplyStream::new(daemon.send_as(&client, a, original, &token).await);
    let (root, hits) = search(&mut provider, file).await?;
    let hit = &hits[0];
    let mut root = load_native(&mut provider, root, "ask_bot").await;
    let schema = root.body["tools"].to_string();
    assert!(schema.contains("forward slash") && schema.contains("backslash"));
    for (id, escaped) in [("slash", r"yes\u002fno"), ("backslash", r"yes\u005cno")] {
        let raw = ask(hit, task).to_string().replace("yes or no", escaped);
        root.chat(
            json!({"role":"assistant","tool_calls":[{
                "id":id,"type":"function","function":{"name":"ask_bot","arguments":raw}
            }]}),
            "tool_calls",
        )
        .await;
        root = provider.next().await;
        assert_eq!(
            serde_json::from_str::<Value>(&output(&root, id))?["status"],
            "refused"
        );
        assert!(cards(&daemon, a).await.is_empty());
        assert!(cards(&daemon, b).await.is_empty());
    }
    root.tools(&[("ask", "ask_bot", ask(hit, task))]).await;
    let review = provider.next().await;
    let input = review_input(&review);
    assert_eq!(
        input["messages"],
        json!([{"message_id":input["action"],"text":original}])
    );
    assert_eq!(input["task"], task);
    assert_eq!(input["source"]["id"], hit["document_id"]);
    assert_eq!(input["source"]["title"], file);
    assert!(review.body.to_string().contains("semantic equivalence"));
    let mut verdict = assessment("direct");
    verdict["intent"]["message_id"] = input["action"].clone();
    verdict["intent"]["quote"] = json!(original);
    review.text(&verdict.to_string()).await;

    // The root acknowledgement and B's answering turn may start in either order.
    let first = provider.next().await;
    let second = provider.next().await;
    let (answer, root) =
        if first.body["max_tokens"] == 1536 || first.body["max_completion_tokens"] == 1536 {
            (first, second)
        } else {
            (second, first)
        };
    let receipt: Value = serde_json::from_str(&output(&root, "ask"))?;
    assert_eq!(receipt["status"], "accepted");
    chat_reply(root, &mut chat, "Request sent.").await;
    let answer_input = isolated_input(&answer, 1536);
    assert_eq!(answer_input["task"], task);
    assert!(
        answer_input["evidence"]
            .to_string()
            .contains("Voting closes at noon")
    );
    assert!(answer.body.to_string().contains("backslash"));
    assert!(!answer.body.to_string().contains("Notes"));
    let response = "The deadline is noon. The date is unspecified.";
    answer
        .text(&json!({"answer":response,"references":[1]}).to_string())
        .await;
    let report = provider.next().await;
    let report_input = isolated_input(&report, 768);
    assert_eq!(report_input["task"], task);
    assert_eq!(report_input["answer"], response);
    assert!(report.body.to_string().contains("backslash"));
    report
        .text("Voting closes at noon. May 20 is unconfirmed.")
        .await;
    wait_for_report(&daemon, a, &receipt["request_id"], "reported").await;
    let history = daemon.snapshot(&client, a).await;
    assert_eq!(history["items"][0]["message"]["text"], original);
    for bot in [a, b] {
        let items = cards(&daemon, bot).await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["task"], task);
        assert_eq!(
            items[0]["source"]["documentRevision"],
            input["source"]["revision"]
        );
        assert_eq!(items[0]["progress"]["text"], response);
    }
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn a_hidden_alternative_requires_clarification_before_review() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(
        dir.path(),
        &provider,
        super::super::super::FULL_CONTEXT_MODEL,
    )
    .await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let b = daemon.create(&client).await;
    let twin = daemon.create(&client).await;
    let other = daemon.create_with(&client, json!({"name":"Horizon"})).await;
    let (a, b, twin, other) = (bot_id(&a), bot_id(&b), bot_id(&twin), bot_id(&other));
    for (owner, file, question) in [
        (twin, "ballot.md", "Ask Lumen about ballot.md.".to_owned()),
        (b, "vote.md", format!("Ask Lumen ({b}) about vote.md.")),
    ] {
        // Five unrelated hits and the selected one displace the older exact hit.
        upload(&daemon, &token, owner, file).await?;
        for _ in 0..5 {
            upload(&daemon, &token, other, file).await?;
        }
        upload(&daemon, &token, b, file).await?;
        let mut chat = ReplyStream::new(daemon.send_as(&client, a, &question, &token).await);
        let (root, hits) = search(&mut provider, file).await?;
        assert_eq!(hits.len(), 6);
        assert_eq!(hits.iter().filter(|hit| hit["bot_id"] == other).count(), 5);
        let hit = hits.iter().find(|hit| hit["bot_id"] == b).unwrap();
        root.tools(&[("ask", "ask_bot", ask(hit, "When does voting close?"))])
            .await;
        let response = provider.next().await;
        assert_ne!(response.body["max_tokens"], 256);
        assert_eq!(
            serde_json::from_str::<Value>(&output(&response, "ask"))?["status"],
            "clarify"
        );
        chat_reply(response, &mut chat, "Which source?").await;
        for bot in [a, b, twin, other] {
            assert!(cards(&daemon, bot).await.is_empty());
        }
    }
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn either_live_marker_requires_clarification_before_review() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, _) = host_tools::start_for_model(
        dir.path(),
        &provider,
        super::super::super::FULL_CONTEXT_MODEL,
    )
    .await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let left = daemon.create(&client).await;
    let right = daemon.create(&client).await;
    let other = daemon.create_with(&client, json!({"name":"Horizon"})).await;
    let (a, left, right, other) = (bot_id(&a), bot_id(&left), bot_id(&right), bot_id(&other));
    for owner in [left, right, other] {
        upload(&daemon, &token, owner, "ballot.md").await?;
    }
    let mut chat = ReplyStream::new(
        daemon
            .send_as(&client, a, "Ask Lumen to summarize ballot.md.", &token)
            .await,
    );
    let (mut root, hits) = search(&mut provider, "ballot.md").await?;
    assert_eq!(hits.len(), 3);
    for (id, owner) in [("left", left), ("right", right)] {
        let hit = hits.iter().find(|hit| hit["bot_id"] == owner).unwrap();
        root.tools(&[(id, "ask_bot", ask(hit, "Summarize the ballot."))])
            .await;
        root = provider.next().await;
        assert_ne!(root.body["max_tokens"], 256, "spent a review on {id}");
        assert_eq!(
            serde_json::from_str::<Value>(&output(&root, id))?["status"],
            "clarify"
        );
    }
    chat_reply(root, &mut chat, "Which Lumen?").await;
    for bot in [a, left, right, other] {
        assert!(cards(&daemon, bot).await.is_empty());
    }
    for (owner, instruction) in [
        (left, format!("Ask Lumen ({left}) to summarize ballot.md.")),
        (other, "Ask Horizon about ballot.md.".to_owned()),
    ] {
        let mut chat = ReplyStream::new(daemon.send_as(&client, a, &instruction, &token).await);
        let (root, hits) = search(&mut provider, "ballot.md").await?;
        let hit = hits.iter().find(|hit| hit["bot_id"] == owner).unwrap();
        root.tools(&[("offer", "ask_bot", ask(hit, "Summarize the ballot."))])
            .await;
        let review = provider.next().await;
        assert_eq!(review_input(&review)["recipient"]["id"], owner);
        review.text(&assessment("proposal").to_string()).await;
        let receipt = provider.next().await;
        assert_eq!(
            serde_json::from_str::<Value>(&output(&receipt, "offer"))?["status"],
            "awaiting_approval"
        );
        chat_reply(receipt, &mut chat, "Please confirm.").await;
    }
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}
