use super::*;
use serde_json::json;

#[tokio::test]
async fn revoking_the_approver_retires_only_its_target_before_a_remote_group_action() -> Result<()>
{
    let file = tempfile::NamedTempFile::new()?;
    let mut session = Session::open(file.path()).await?;
    let store = &session.store;
    let sender = store.create_bot("Writer".into()).await?.id;
    let first = store.create_bot("Reader".into()).await?.id;
    let second = store.create_bot("Reader".into()).await?.id;
    let local = pair(store).await?;
    let remote = pair(store).await?;
    let input = session.origin(sender, first).await?;
    let pending = session.apply(Command::Submit(input.clone())).await.unwrap();
    let sibling = session
        .apply(Command::Submit(Submission {
            recipient: second,
            ..input
        }))
        .await
        .unwrap();
    let act = async |device, version, action| {
        session
            .writer
            .collaboration_action(device, sender, pending.id, version, action)
            .await
            .unwrap()
    };
    let sent = act(local, pending.version, Action::Approve).await.unwrap();
    let RuntimeCommand::Collaboration(mut wake) = session.runtime.try_recv()? else {
        anyhow::bail!("missing wake")
    };
    store.revoke_device(local, 5).await?;
    tokio::time::timeout(std::time::Duration::from_secs(3), wake.cancelled()).await?;
    let stopped = store.collaboration(sent.id).await?.unwrap();
    assert_eq!(
        stopped.progress.state,
        State::Stopped(Reason::SourceUnavailable)
    );
    assert_eq!(
        store.collaboration(sibling.id).await?,
        Some(sibling.clone())
    );
    assert!(store.collaboration_queue().await?.is_empty());
    assert_eq!(
        act(remote, sent.version, Action::CancelGroup).await,
        Err(Rejection::Stale)
    );
    act(remote, stopped.version, Action::CancelGroup)
        .await
        .unwrap();
    assert_eq!(
        store
            .collaboration(sibling.id)
            .await?
            .unwrap()
            .progress
            .state,
        State::Stopped(Reason::Cancelled)
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn pending_library_deletion_fences_both_roles_even_if_a_bot_row_is_present() -> Result<()> {
    for sender in [false, true] {
        let file = tempfile::NamedTempFile::new()?;
        let session = Session::open(file.path()).await?;
        let request = queued(&session).await?;
        let store = &session.store;
        let work = store.collaboration_queue().await?[0];
        let claim = attempt(session.apply(Command::Claim(work)).await.unwrap());
        let deleted = if sender {
            request.scope.sender
        } else {
            request.scope.recipient
        };
        let fault = Connection::open(file.path())?;
        fault.execute(
            "INSERT INTO pending_library_deletions VALUES(?1)",
            [deleted.as_bytes()],
        )?;
        assert!(store.collaboration_answer(claim).await?.is_none());
        assert!(
            store
                .collaboration_destination(request.scope.sender, request.id)
                .await?
                .is_none()
        );
        assert_eq!(
            session.apply(Command::Reserve(claim)).await,
            Err(Rejection::Stopped(Reason::SourceUnavailable))
        );
        fault.execute(
            "DELETE FROM pending_library_deletions WHERE bot_id=?1",
            [deleted.as_bytes()],
        )?;
        assert!(store.collaboration_queue().await?.is_empty());
        assert!(store.collaboration_answer(claim).await?.is_none());
        session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn only_committed_deletion_interrupts_a_paid_worker_on_the_surviving_bot() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let mut session = Session::open(file.path()).await?;
    let request = queued(&session).await?;
    let RuntimeCommand::Collaboration(wake) = session.runtime.try_recv()? else {
        anyhow::bail!("missing wake")
    };
    let claim = attempt(session.apply(Command::Claim(wake.work)).await.unwrap());
    session.apply(Command::Reserve(claim)).await.unwrap();
    let delete = || {
        let writer = session.writer.clone();
        tokio::task::spawn_blocking(move || writer.delete_bot_data(request.scope.sender))
    };
    let fault = Connection::open(file.path())?;
    fault.execute_batch("CREATE TRIGGER refuse_deletion BEFORE DELETE ON bots BEGIN SELECT RAISE(ABORT,'injected'); END;")?;
    assert!(delete().await?.is_err());
    assert!(!wake.stopped());
    fault.execute_batch("DROP TRIGGER refuse_deletion")?;
    assert!(delete().await?.unwrap());
    assert!(wake.stopped());
    assert_eq!(
        session.apply(Command::Fail(claim, Reason::Failed)).await,
        Err(Rejection::Stale)
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn deleting_either_participant_retires_pending_cards_and_every_replay_copy() -> Result<()> {
    for stage in ["proposal", "queued", "running", "pending_delivery"] {
        for delete_sender in [false, true] {
            let file = tempfile::NamedTempFile::new()?;
            let session = Session::open(file.path()).await?;
            let store = &session.store;
            let a = store.create_bot("Writer".into()).await?.id;
            let b = store.create_bot("Reader".into()).await?.id;
            let (deleted, survivor) = if delete_sender { (a, b) } else { (b, a) };
            let mut input = session.origin(a, b).await?;
            input.task = "Summarize confidential amendments".into();
            let request = session.apply(Command::Submit(input)).await.unwrap();
            if stage != "proposal" {
                session.apply(approve(&request)).await.unwrap();
            }
            if matches!(stage, "running" | "pending_delivery") {
                let work = store.collaboration_queue().await?[0];
                let claim = attempt(session.apply(Command::Claim(work)).await.unwrap());
                let turn = store.collaboration_answer(claim).await?.unwrap();
                session.apply(Command::Reserve(claim)).await.unwrap();
                if stage == "pending_delivery" {
                    // Interrupt the outbox between the two transaction boundaries.
                    let accept =
                        turn.finish(r#"{"answer":"Special quorum applies.","references":[]}"#);
                    let saved = store.apply_collaboration(accept).await?.0.unwrap();
                    assert_eq!(saved.progress.state, State::PendingDelivery);
                }
            }
            for bot in [a, b] {
                let memory = store.memory_snapshot(bot, &Default::default(), &[], |_| None)?;
                assert!(
                    memory
                        .messages
                        .iter()
                        .all(|message| !message.text.contains("confidential amendments")
                            && !message.text.contains("Special quorum"))
                );
            }
            let before = store.conversation_snapshot(survivor).await?.unwrap();
            let fault = Connection::open(file.path())?;
            fault.execute_batch(
                "CREATE TRIGGER refuse_marker BEFORE INSERT ON pending_library_deletions
                BEGIN SELECT RAISE(ABORT,'injected'); END;",
            )?;
            assert!(store.delete_bot(deleted).await.is_err());
            assert!(store.collaboration(request.id).await?.is_some());
            assert_eq!(
                store.conversation_snapshot(survivor).await?.unwrap().cursor,
                before.cursor
            );
            fault.execute_batch("DROP TRIGGER refuse_marker")?;
            drop(fault);
            assert!(store.delete_bot(deleted).await?);
            let cursor = store.conversation_snapshot(survivor).await?.unwrap().cursor;
            assert!(!store.delete_bot(deleted).await?);
            assert_eq!(
                store.conversation_snapshot(survivor).await?.unwrap().cursor,
                cursor
            );
            assert_eq!(
                session.apply(Command::Deliver(request.id)).await,
                Err(Rejection::Stale)
            );
            session.close().await;
            let session = Session::open(file.path()).await?;
            let store = &session.store;
            assert!(store.conversation_snapshot(deleted).await?.is_none());
            assert!(store.collaboration(request.id).await?.is_none());
            assert!(store.collaboration_queue().await?.is_empty());
            assert!(store.pending_collaboration_deliveries().await?.is_empty());
            let events = store.events_after(survivor, 0).await?;
            if stage == "proposal" && delete_sender {
                assert!(
                    store
                        .conversation_snapshot(b)
                        .await?
                        .unwrap()
                        .page
                        .items
                        .is_empty()
                );
            } else {
                let item = native_item(store, survivor).await?;
                assert_eq!(item["settled"], true);
                assert_eq!(
                    item["collaboration"]["progress"],
                    json!({"status":"stopped","reason":"source_unavailable"})
                );
                assert!(
                    store
                        .events_after(survivor, before.cursor.parse()?)
                        .await?
                        .iter()
                        .any(
                            |event| serde_json::from_str::<serde_json::Value>(&event.data)
                                .ok()
                                .as_ref()
                                == Some(&item)
                        )
                );
            }
            let main = std::fs::read(file.path())?;
            let shared = store.inspect_memory(None).await?.to_string();
            for private in ["confidential amendments", "Special quorum"] {
                assert!(!shared.contains(private));
                assert!(events.iter().all(|event| !event.data.contains(private)));
                assert!(
                    !main
                        .windows(private.len())
                        .any(|part| part == private.as_bytes())
                );
            }
            session.close().await;
        }
    }
    Ok(())
}
