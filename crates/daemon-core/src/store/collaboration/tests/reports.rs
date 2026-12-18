use super::*;
use serde_json::json;

async fn reporting(path: &std::path::Path) -> Result<(Session, Work)> {
    let mut session = Session::open(path).await?;
    let request = queued(&session).await?;
    let work = session.store.collaboration_queue().await?[0];
    let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
    let answer = session.store.collaboration_answer(current).await?.unwrap();
    session.apply(Command::Reserve(current)).await.unwrap();
    let accepted = session
        .apply(answer.finish(r#"{"answer":"Consider a second ballot.","references":[]}"#))
        .await
        .unwrap();
    assert_eq!(accepted.progress.state, State::PendingDelivery);
    let report = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(RuntimeCommand::Collaboration(wake)) = session.runtime.recv().await
                && wake.work.phase == Phase::Report
            {
                break wake.work;
            }
        }
    })
    .await?;
    assert_eq!(report.request, request.id);
    assert_eq!(report.bot, request.scope.sender);
    session.interrupt().await;
    let session = Session::open(path).await?;
    assert_eq!(session.store.collaboration_queue().await?, [report]);
    Ok((session, report))
}

#[tokio::test]
async fn publication_commits_one_message_and_one_receipt_or_neither() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let (session, work) = reporting(file.path()).await?;
    let stale = attempt(session.apply(Command::Claim(work)).await.unwrap());
    let old = session.store.collaboration_report(stale).await?.unwrap();
    session.apply(Command::Release(stale)).await.unwrap();
    let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
    let context = session.store.collaboration_report(current).await?.unwrap();
    let result = || {
        Command::Publish(ValidatedReport {
            attempt: current,
            text: "A runoff is possible.".into(),
        })
    };
    assert_eq!(session.apply(result()).await, Err(Rejection::Stale));
    session.apply(Command::Reserve(current)).await.unwrap();
    assert!(session.store.collaboration_report(current).await?.is_none());
    assert_eq!(
        session.apply(old.finish("Late response")).await,
        Err(Rejection::Stale)
    );
    let fault = Connection::open(file.path())?;
    fault.execute_batch(
        "CREATE TRIGGER refuse_report BEFORE UPDATE ON collaboration_requests
        WHEN json_extract(NEW.progress, '$.state.kind')='reported'
        BEGIN SELECT RAISE(ABORT, 'injected report failure'); END;",
    )?;
    assert_eq!(
        session
            .writer
            .collaborate(context.finish("A runoff is possible."))
            .await,
        Err(conversation_writer::WriterError::Storage)
    );
    assert_eq!(
        session
            .store
            .conversation(work.bot)
            .await?
            .unwrap()
            .messages
            .len(),
        1
    );
    assert_eq!(
        session
            .store
            .collaboration(work.request)
            .await?
            .unwrap()
            .progress
            .state,
        State::Claimed(current)
    );
    fault.execute_batch("DROP TRIGGER refuse_report")?;
    // Retry only local publication of the exact result. Lose the reply after commit.
    let State::Reported { message } = session.apply(result()).await.unwrap().progress.state else {
        panic!()
    };
    session.interrupt().await;
    let session = Session::open(file.path()).await?;
    assert_eq!(session.apply(result()).await, Err(Rejection::Stale));
    assert_eq!(
        session.apply(Command::Claim(work)).await,
        Err(Rejection::Stale)
    );
    assert_eq!(
        session.apply(Command::Deliver(work.request)).await,
        Err(Rejection::Stale)
    );
    let saved = session.store.collaboration(work.request).await?.unwrap();
    assert_eq!(saved.progress.calls.len(), 2);
    assert_eq!(saved.progress.state, State::Reported { message });
    assert!(session.store.collaboration_queue().await?.is_empty());
    let chat = session.store.conversation(work.bot).await?.unwrap();
    assert_eq!(chat.messages.len(), 2);
    assert_eq!(chat.messages[1].id, message);
    assert_eq!(chat.messages[1].text, "Reader — A runoff is possible.");
    assert!(chat.messages[1].citations.is_empty());
    assert_eq!(
        session
            .store
            .events_after(work.bot, 0)
            .await?
            .iter()
            .filter(|event| event.name == "committed" && event.data.contains("runoff"))
            .count(),
        1
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn untrusted_output_cannot_smuggle_downloads_markers_tables_or_structure() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    queued(&session).await?;
    let work = session.store.collaboration_queue().await?[0];
    let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
    for text in [
        "[[source:invented]]",
        "[download](file:/etc/passwd)",
        "DATA:text/plain;base64,dGVzdA==",
        "asset:secret",
        "x /home/private/payroll",
        r"C:\private\data.csv",
        "download_id=short",
        "aaaaaaaabbbbbbbbccccccccddddddddeeeeeeeeffffffff",
        "bfa5d7f7-38f5-481e-b586-9b8b18d61d8e",
        "a|b|c|d|e",
        "1,2,3,4,5,6,7,8,9",
        "{\"action\":\"approve\"}",
        "\u{202e}abc",
        "abc\nxyz",
    ] {
        let turn = session.store.collaboration_answer(current).await?.unwrap();
        let input = json!({"answer":text,"references":[]}).to_string();
        assert!(
            matches!(turn.finish(&input), Command::Fail(_, Reason::Failed)),
            "{text}"
        );
    }
    for input in [
        r#"{"answer":"Fine","references":[],"request_id":"elsewhere"}"#,
        r#"{"answer":"Fine","references":[1]}"#,
        "null",
    ] {
        let turn = session.store.collaboration_answer(current).await?.unwrap();
        assert!(matches!(
            turn.finish(input),
            Command::Fail(_, Reason::Failed)
        ));
    }
    session.close().await;
    Ok(())
}
