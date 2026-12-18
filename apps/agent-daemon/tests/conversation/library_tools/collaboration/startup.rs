//! The first paired reads after LISTENING must reflect offline changes.
use super::super::super::{BOOTSTRAP_KEY, FULL_CONTEXT_MODEL, attachments};
use super::*;
use std::fs;

const ANSWER: &str = "The ballot closes on Friday.";

async fn first_reads(
    daemon: &Daemon,
    bots: [&str; 2],
    token: &str,
    doc: &str,
    retired: bool,
) -> anyhow::Result<()> {
    for bot in bots {
        let card = interruption::paired_card(daemon, bot, token).await?;
        let events = lifecycle::replay(daemon, bot, token).await?;
        let updates: Vec<_> = events
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|event| event.get("collaboration"))
            .collect();
        for view in updates.iter().copied().chain([&card]) {
            assert_eq!(view.to_string().contains(doc), !retired);
        }
        for view in [*updates.last().expect("replayed collaboration"), &card] {
            assert_eq!(view["referencesUnavailable"] == true, retired);
            let progress = &view["progress"];
            assert_eq!(progress["status"], "completed");
            assert_eq!(progress["text"], ANSWER);
            assert_eq!(progress["extraction_methods"], json!(["parser"]));
            assert_eq!(
                progress["citations"].as_array().unwrap().is_empty(),
                retired
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn failed_retirement_prevents_startup_until_references_are_safe() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        host_tools::start_for_model(dir.path(), &provider, FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let a = daemon.create_with(&client, json!({"name":"Atlas"})).await;
    let b = daemon.create(&client).await;
    let (a, b) = (bot_id(&a), bot_id(&b));
    let file = workspace.join("minutes.md");
    fs::write(
        &file,
        "# Agenda\nDiscussion ends Monday. Voting ends Friday.",
    )?;
    let url = format!("{}/bots/{b}", daemon.url);
    let mut events = daemon.events(&client, b, 0).await;
    let mut save = ReplyStream::new(
        daemon
            .send_as(&client, b, "Follow minutes.md", &token)
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "library_save").await;
    call.tools(&[(
        "link",
        "library_save",
        json!({"mode":"workspace_link","path":"minutes.md"}),
    )])
    .await;
    let pending = host_tools::approval(&mut events).await;
    let id = pending["id"].as_str().unwrap();
    client
        .post(format!("{url}/approvals/{id}"))
        .bearer_auth(&token)
        .json(&json!({"decision":"approve"}))
        .send()
        .await?
        .error_for_status()?;
    let reply = provider.next().await;
    let saved: Value = serde_json::from_str(&output(&reply, "link"))?;
    let doc = saved["document_id"].as_str().unwrap();
    chat_reply(reply, &mut save, "Linked.").await;
    attachments::wait_for_parse(&client, &token, &url, doc.parse()?, "ready").await?;
    let mut chat = ReplyStream::new(
        daemon
            .send_as(&client, a, "When does voting close?", &token)
            .await,
    );
    let (root, hits) = selection::search(&mut provider, "minutes.md").await?;
    assert_eq!(hits[0]["document_id"], doc);
    root.tools(&[(
        "offer",
        "ask_bot",
        selection::ask(&hits[0], "Summarize voting deadlines."),
    )])
    .await;
    let review = provider.next().await;
    assert_eq!(review_input(&review)["source"]["id"], doc);
    review.text(&assessment("proposal").to_string()).await;
    chat_reply(provider.next().await, &mut chat, "Check with Lumen?").await;
    let proposal = interruption::paired_card(&daemon, a, &token).await?;
    decide(&daemon, &proposal, &token, "approve").await?;
    let answer = provider.next().await;
    isolated_input(&answer, 1536);
    answer
        .text(&json!({"answer":ANSWER,"references":[1]}).to_string())
        .await;
    let report = provider.next().await;
    assert_eq!(isolated_input(&report, 768)["answer"], ANSWER);
    report.text("Friday is the deadline.").await;
    wait_for_report(&daemon, a, &proposal["id"], "reported").await;
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    first_reads(&daemon, [a, b], &token, doc, false).await?;
    daemon.stop().await;
    fs::write(file, "# Revised agenda\nThe ballot was postponed.")?;
    let backups = db.parent().unwrap().join("backups");
    fs::create_dir_all(&backups)?;
    let backup = backups.join("metheus.sqlite3.pre-upgrade.bak");
    fs::write(&backup, b"previous upgrade")?;
    rusqlite::Connection::open(&db)?.execute_batch(
        "CREATE TRIGGER refuse_retirement BEFORE UPDATE ON collaboration_requests
        WHEN json_extract(NEW.progress,'$.references_unavailable')=1
        BEGIN SELECT RAISE(ABORT,'cannot retire'); END;",
    )?;
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_AGENT_MODEL", FULL_CONTEXT_MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .args(["--remote-listen", "127.0.0.1:0"]);
    let failure = Daemon::try_launch(command)
        .await
        .err()
        .expect("retirement failed but daemon announced readiness");
    assert!(
        failure.contains("storage_failed") && failure.contains("ConstraintViolation"),
        "{failure}"
    );
    assert_eq!(fs::read(&backup)?, b"previous upgrade");
    rusqlite::Connection::open(&db)?.execute_batch("DROP TRIGGER refuse_retirement")?;
    let daemon = Daemon::start(&db, &provider).await;
    first_reads(&daemon, [a, b], &token, doc, true).await?;
    assert!(!backup.exists());
    daemon.stop().await;
    assert!(provider.calls.try_recv().is_err());
    Ok(())
}
