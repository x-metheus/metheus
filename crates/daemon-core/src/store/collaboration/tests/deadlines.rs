use super::*;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Clone, Copy)]
enum Gate {
    Pairing,
    Policy,
    Save,
}

// Hold the actual Store worker while SQLite prepares a read or write. Advance
// only the writer's elapsed clock, leaving the persisted UTC deadline in the
// future. The writer cannot process its alarm during the call.
async fn across_gate(
    session: &Session,
    command: Command,
    point: Gate,
    elapsed: Duration,
) -> Result<Outcome> {
    let (entered, waiting) = oneshot::channel();
    let (release, resume) = oneshot::channel();
    session
        .store
        .run(move |db| {
            let mut gate = Some((entered, resume));
            db.connection.authorizer(Some(move |ctx: AuthContext<'_>| {
                if matches!(
                    (point, ctx.action),
                    (
                        Gate::Pairing,
                        AuthAction::Read {
                            table_name: "paired_devices",
                            ..
                        }
                    ) | (
                        Gate::Policy,
                        AuthAction::Read {
                            table_name: "bots",
                            column_name: "duties"
                        }
                    ) | (
                        Gate::Save,
                        AuthAction::Update {
                            table_name: "collaboration_requests",
                            column_name: "progress"
                        }
                    )
                ) && let Some((entered, resume)) = gate.take()
                {
                    let _ = entered.send(());
                    let _ = resume.blocking_recv();
                }
                Authorization::Allow
            }));
            Ok(())
        })
        .await?;
    let transition = session.apply(command);
    tokio::pin!(transition);
    tokio::select! {
        result = &mut transition => anyhow::bail!("transition skipped gate: {result:?}"),
        entered = waiting => entered?,
    }
    tokio::time::pause();
    tokio::time::advance(elapsed).await;
    tokio::time::resume();
    release.send(()).unwrap();
    Ok(transition.await)
}

#[tokio::test]
async fn publication_checks_expiry_after_policy_and_preserves_delivered_text() -> Result<()> {
    for (gate, elapsed, timed_out) in [
        (Gate::Policy, 1, false),
        (Gate::Policy, 601, true),
        (Gate::Save, 601, true),
    ] {
        let file = tempfile::NamedTempFile::new()?;
        let (session, work) = reports::reporting(file.path()).await?;
        let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
        let context = session.store.collaboration_report(current).await?.unwrap();
        let paid = session.apply(Command::Reserve(current)).await.unwrap();
        let cursor = session.store.live_event_boundary().await?;
        let result = across_gate(
            &session,
            context.finish("Expect a runoff."),
            gate,
            Duration::from_secs(elapsed),
        )
        .await?;
        if timed_out {
            assert_eq!(result, Err(Rejection::Stopped(Reason::TimedOut)));
        } else {
            assert!(matches!(
                result.unwrap().progress.state,
                State::Reported { .. }
            ));
        }
        let saved = session.store.collaboration(work.request).await?.unwrap();
        assert_eq!(saved.progress.calls, paid.progress.calls);
        assert_eq!(saved.progress.delivered_at, paid.progress.delivered_at);
        assert_eq!(saved.progress.answer, paid.progress.answer);
        assert!(saved.progress.deadline.unwrap() > chrono::Utc::now().timestamp_millis());
        session.interrupt().await;
        let session = Session::open(file.path()).await?;
        let store = &session.store;
        assert_eq!(store.collaboration(work.request).await?.unwrap(), saved);
        assert_eq!(
            session.apply(Command::Claim(work)).await,
            Err(Rejection::Stale)
        );
        assert!(store.collaboration_queue().await?.is_empty());
        let card = native_item(store, work.bot).await?;
        let progress = &card["collaboration"]["progress"];
        assert_eq!(progress["text"], "Consider a second ballot.");
        if timed_out {
            assert_eq!(progress["report"]["reason"], "timed_out");
        }
        let chat = store.conversation(work.bot).await?.unwrap();
        assert_eq!(chat.messages.len(), if timed_out { 1 } else { 2 });
        let events = store.events_after(work.bot, 0).await?;
        assert_eq!(
            events.iter().any(|event| event.data.contains("runoff")),
            !timed_out
        );
        let items = store
            .conversation_snapshot(work.bot)
            .await?
            .unwrap()
            .page
            .items;
        assert_eq!(
            serde_json::to_string(&items)?.contains("runoff"),
            !timed_out
        );
        assert_eq!(
            store.live_events_after(cursor).await?.len(),
            usize::from(!timed_out)
        );
        session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn answer_expiry_cannot_acquire_work_spend_or_settle_a_late_result() -> Result<()> {
    for stage in [
        "claim",
        "reserve",
        "accept",
        "fail",
        "abandon",
        "abandon_before_reservation",
    ] {
        let file = tempfile::NamedTempFile::new()?;
        let session = Session::open(file.path()).await?;
        let request = queued(&session).await?;
        let work = session.store.collaboration_queue().await?[0];
        let command = if stage == "claim" {
            Command::Claim(work)
        } else {
            let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
            match stage {
                "reserve" => Command::Reserve(current),
                "abandon_before_reservation" => Command::Abandon(current),
                _ => {
                    let context = session.store.collaboration_answer(current).await?.unwrap();
                    session.apply(Command::Reserve(current)).await.unwrap();
                    match stage {
                        "accept" => {
                            context.finish(r#"{"answer":"Expect a recount.","references":[]}"#)
                        }
                        "fail" => Command::Fail(current, Reason::Failed),
                        _ => Command::Abandon(current),
                    }
                }
            }
        };
        let before = session.store.collaboration(request.id).await?.unwrap();
        let result = across_gate(&session, command, Gate::Policy, Duration::from_secs(601)).await?;
        assert_eq!(result, Err(Rejection::Stopped(Reason::TimedOut)), "{stage}");
        let saved = session.store.collaboration(request.id).await?.unwrap();
        assert_eq!(saved.progress.state, State::Stopped(Reason::TimedOut));
        assert_eq!(saved.progress.calls, before.progress.calls);
        assert!(saved.progress.answer.is_none());
        assert!(session.store.collaboration_queue().await?.is_empty());
        session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn cancellation_after_a_blocked_pairing_check_keeps_the_timeout() -> Result<()> {
    for action in [Action::Cancel, Action::CancelGroup] {
        let file = tempfile::NamedTempFile::new()?;
        let session = Session::open(file.path()).await?;
        let request = queued(&session).await?;
        let command = Command::Act(PairedAction {
            desktop: request.scope.policy.devices[0],
            bot: request.scope.sender,
            request: request.id,
            version: request.version,
            action,
        });
        let result = across_gate(&session, command, Gate::Pairing, Duration::from_secs(601))
            .await?
            .unwrap();
        assert_eq!(result.progress.state, State::Stopped(Reason::TimedOut));
        assert!(session.store.collaboration_queue().await?.is_empty());
        session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn expired_wall_deadline_fences_preparation_even_before_the_alarm() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let request = queued(&session).await?;
    let work = session.store.collaboration_queue().await?[0];
    let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
    expire_on_disk(file.path(), request.id)?;
    assert!(session.store.collaboration_answer(current).await?.is_none());
    assert_eq!(
        session.apply(Command::Reserve(current)).await,
        Err(Rejection::Stopped(Reason::TimedOut))
    );
    let saved = session.store.collaboration(request.id).await?.unwrap();
    assert!(saved.progress.calls.is_empty());
    assert_eq!(saved.progress.state, State::Stopped(Reason::TimedOut));
    session.close().await;
    Ok(())
}

fn expire_on_disk(path: &std::path::Path, request: Uuid) -> Result<()> {
    let db = Connection::open(path)?;
    assert_eq!(db.execute(
        "UPDATE collaboration_requests SET progress=json_set(progress, '$.deadline', json_extract(progress, '$.dispatched_at')) WHERE id=?1",
        [request.as_bytes()],
    )?, 1);
    Ok(())
}

#[tokio::test]
async fn restart_expires_a_reserved_report_without_losing_the_answer_or_attempt() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let (session, work) = reports::reporting(file.path()).await?;
    let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
    let paid = session.apply(Command::Reserve(current)).await.unwrap();
    session.interrupt().await;
    // The original wall deadline has passed while the daemon was offline.
    expire_on_disk(file.path(), work.request)?;
    let session = Session::open(file.path()).await?;
    let saved = session.store.collaboration(work.request).await?.unwrap();
    assert_eq!(saved.progress.state, State::Stopped(Reason::TimedOut));
    assert_eq!(saved.progress.calls, paid.progress.calls);
    assert_eq!(saved.progress.answer, paid.progress.answer);
    assert_eq!(saved.progress.delivered_at, paid.progress.delivered_at);
    assert!(session.store.collaboration_queue().await?.is_empty());
    assert_eq!(
        session.apply(Command::Reserve(current)).await,
        Err(Rejection::Stale)
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn expiry_during_delivery_discards_the_private_answer_on_both_sides() -> Result<()> {
    for gate in [Gate::Policy, Gate::Save] {
        let file = tempfile::NamedTempFile::new()?;
        let session = Session::open(file.path()).await?;
        let request = queued(&session).await?;
        let work = session.store.collaboration_queue().await?[0];
        let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
        let context = session.store.collaboration_answer(current).await?.unwrap();
        let paid = session.apply(Command::Reserve(current)).await.unwrap();
        let accept = context.finish(r#"{"answer":"Expect a recount.","references":[]}"#);
        session.store.apply_collaboration(accept).await?.0.unwrap();
        let result = across_gate(
            &session,
            Command::Deliver(request.id),
            gate,
            Duration::from_secs(601),
        )
        .await?;
        assert_eq!(result, Err(Rejection::Stopped(Reason::TimedOut)));
        session.interrupt().await;
        let session = Session::open(file.path()).await?;
        let store = &session.store;
        let saved = store.collaboration(request.id).await?.unwrap();
        assert_eq!(saved.progress.calls, paid.progress.calls);
        assert_eq!(saved.progress.state, State::Stopped(Reason::TimedOut));
        assert!(saved.progress.answer.is_none() && saved.progress.delivered_at.is_none());
        assert_eq!(
            session.apply(Command::Deliver(request.id)).await,
            Err(Rejection::Stale)
        );
        assert!(store.collaboration_queue().await?.is_empty());
        for bot in [request.scope.sender, request.scope.recipient] {
            let card = native_item(store, bot).await?;
            assert_eq!(card["collaboration"]["progress"]["reason"], "timed_out");
            assert!(!card.to_string().contains("recount"));
            assert!(
                !store
                    .events_after(bot, 0)
                    .await?
                    .iter()
                    .any(|e| e.data.contains("recount"))
            );
        }
        session.close().await;
    }
    Ok(())
}
