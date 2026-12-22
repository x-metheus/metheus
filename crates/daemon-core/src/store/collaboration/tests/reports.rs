use super::*;
use serde_json::json;

pub(super) async fn reporting(path: &std::path::Path) -> Result<(Session, Work)> {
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
async fn group_closure_fences_unpublished_reports_and_replays_on_either_desktop() -> Result<()> {
    for stage in ["queued", "running", "published"] {
        let file = tempfile::NamedTempFile::new()?;
        let (session, work) = reporting(file.path()).await?;
        let first = pair(&session.store).await?;
        let second = pair(&session.store).await?;
        let mut late = None;
        if stage != "queued" {
            let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
            let report = session.store.collaboration_report(current).await?.unwrap();
            session.apply(Command::Reserve(current)).await.unwrap();
            let publish = report.finish("A runoff is possible.");
            if stage == "published" {
                session.apply(publish).await.unwrap();
            } else {
                late = Some(publish);
            }
        }
        let before = session.store.collaboration(work.request).await?.unwrap();
        let cancel = |desktop| {
            Command::Act(PairedAction {
                desktop,
                bot: work.bot,
                request: work.request,
                version: before.version,
                action: Action::CancelGroup,
            })
        };
        let after = session.apply(cancel(first)).await.unwrap();
        if stage == "published" {
            assert!(matches!(before.progress.state, State::Reported { .. }));
            assert_eq!(after, before);
        } else {
            assert_eq!(after.version, before.version + 1);
            assert_eq!(after.progress.state, State::Stopped(Reason::Cancelled));
            assert_eq!(after.progress.answer, before.progress.answer);
            assert_eq!(after.progress.calls, before.progress.calls);
        }
        if let Some(publish) = late {
            assert_eq!(session.apply(publish).await, Err(Rejection::Stale));
        }
        assert_eq!(session.apply(cancel(second)).await, Ok(after.clone()));
        session.interrupt().await;
        let session = Session::open(file.path()).await?;
        assert_eq!(session.apply(cancel(first)).await, Ok(after));
        assert!(session.store.collaboration_queue().await?.is_empty());
        let chat = session.store.conversation(work.bot).await?.unwrap();
        assert_eq!(
            chat.messages.len(),
            if stage == "published" { 2 } else { 1 }
        );
        session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn report_reservation_rechecks_model_and_authority_after_preparation() -> Result<()> {
    for revoke in [false, true] {
        let file = tempfile::NamedTempFile::new()?;
        let (session, work) = reporting(file.path()).await?;
        let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
        let context = session.store.collaboration_report(current).await?.unwrap();
        let before = session.store.collaboration(work.request).await?.unwrap();
        let reason = if revoke {
            let Some(Authority::Paired { desktop }) = before.progress.authority else {
                panic!()
            };
            session.store.revoke_device(desktop, 7).await?;
            Reason::SourceUnavailable
        } else {
            let update = session
                .store
                .update_settings(
                    serde_json::from_value(
                        json!({"provider":"openai","model":"gpt-4o-mini","apiKey":"test-key"}),
                    )?,
                    serde_json::from_value(json!({"confirmSwitch":true}))?,
                )
                .await?;
            assert!(matches!(update, crate::settings::Update::Saved(_)));
            Reason::ModelChanged
        };
        assert_eq!(
            session.apply(Command::Reserve(current)).await,
            Err(Rejection::Stopped(reason))
        );
        assert_eq!(
            session.apply(context.finish("Late response")).await,
            Err(Rejection::Stale)
        );
        let after = session.store.collaboration(work.request).await?.unwrap();
        assert_eq!(after.progress.answer, before.progress.answer);
        assert_eq!(after.progress.calls, before.progress.calls);
        assert_eq!(after.progress.state, State::Stopped(reason));
        session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn crashes_before_answer_and_delivery_commits_cannot_repeat_paid_work() -> Result<()> {
    for fail_before_accept in [true, false] {
        let file = tempfile::NamedTempFile::new()?;
        let session = Session::open(file.path()).await?;
        let request = queued(&session).await?;
        let work = session.store.collaboration_queue().await?[0];
        let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
        let turn = session.store.collaboration_answer(current).await?.unwrap();
        session.apply(Command::Reserve(current)).await.unwrap();
        let accept = turn.finish(r#"{"answer":"Possible runoff.","references":[]}"#);
        let command = if fail_before_accept {
            accept
        } else {
            session.store.apply_collaboration(accept).await?.0.unwrap();
            Command::Deliver(request.id)
        };
        let fault = Connection::open(file.path())?;
        fault.execute_batch(
            "CREATE TRIGGER refuse_commit BEFORE UPDATE ON collaboration_requests
            BEGIN SELECT RAISE(ABORT, 'injected before commit'); END;",
        )?;
        assert_eq!(
            session.writer.collaborate(command).await,
            Err(conversation_writer::WriterError::Storage)
        );
        assert!(session.store.collaboration_queue().await?.is_empty());
        for bot in [request.scope.sender, request.scope.recipient] {
            assert!(
                session
                    .store
                    .events_after(bot, 0)
                    .await?
                    .iter()
                    .all(|event| !event.data.contains("Possible runoff"))
            );
        }
        session.interrupt().await;
        fault.execute_batch("DROP TRIGGER refuse_commit")?;
        let mut session = Session::open(file.path()).await?;
        if !fail_before_accept {
            let Some(RuntimeCommand::Collaboration(wake)) =
                tokio::time::timeout(std::time::Duration::from_secs(3), session.runtime.recv())
                    .await?
            else {
                panic!()
            };
            assert_eq!(wake.work.phase, Phase::Report);
        }
        let saved = session.store.collaboration(request.id).await?.unwrap();
        assert_eq!(saved.progress.calls.len(), 1);
        assert_eq!(saved.progress.answer.is_some(), !fail_before_accept);
        assert_eq!(
            saved.progress.state,
            if fail_before_accept {
                State::Stopped(Reason::Uncertain)
            } else {
                State::Queued(Phase::Report)
            }
        );
        session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn publication_commits_one_message_and_one_receipt_or_neither() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let (session, work) = reporting(file.path()).await?;
    let stale = attempt(session.apply(Command::Claim(work)).await.unwrap());
    let old = session.store.collaboration_report(stale).await?.unwrap();
    session.close().await;
    let session = Session::open(file.path()).await?;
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
async fn acceptance_rechecks_the_answer_before_storing_a_receipt() -> Result<()> {
    for text in ["The vote was 2/3 in favor.", r"The vote was 2\3 in favor."] {
        let file = tempfile::NamedTempFile::new()?;
        let session = Session::open(file.path()).await?;
        let request = queued(&session).await?;
        let work = session.store.collaboration_queue().await?[0];
        let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
        let turn = session.store.collaboration_answer(current).await?.unwrap();
        let Command::Accept(mut response) =
            turn.finish(r#"{"answer":"Two thirds voted in favor.","references":[]}"#)
        else {
            panic!("expected a valid response")
        };
        session.apply(Command::Reserve(current)).await.unwrap();
        // Exercise settlement independently of the model output decoder.
        response.answer.text = text.into();
        assert_eq!(
            session.apply(Command::Accept(response)).await,
            Err(Rejection::Stopped(Reason::Failed))
        );
        let stopped = session.store.collaboration(request.id).await?.unwrap();
        assert!(stopped.progress.answer.is_none());
        assert!(session.store.collaboration_queue().await?.is_empty());
        session.close().await;
    }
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
        r#"["Fine",[]]"#,
        r#"{"answer":"First","answer":"Second","references":[]}"#,
        r#"{"answer":"Fine","references":[1],"references":[]}"#,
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
