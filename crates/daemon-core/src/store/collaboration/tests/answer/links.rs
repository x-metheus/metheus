use super::*;
use crate::approvals::Authorization;
use crate::store::knowledge::tests::wait_for_parse;
use metheus_private_fs::open_absolute_dir;

async fn linked(root: &std::path::Path) -> Result<(Minutes, Uuid, Attempt)> {
    let case = Minutes::open().await?;
    std::fs::write(root.join("vote.md"), MINUTES)?;
    case.session
        .store
        .bind_library_workspace(Some(root.into()))
        .await?;
    let (id, _) = case
        .owner
        .link_workspace(
            open_absolute_dir(root)?,
            "vote.md".into(),
            Authorization::WorkspaceLink(0),
        )
        .await?;
    case.owner.dispatch_private([id]);
    wait_for_parse(&case.owner, id).await?;
    let current = case
        .claim(id, "When do ballots close?", Output::Answer)
        .await?;
    Ok((case, id, current))
}

#[tokio::test]
async fn live_workspace_changes_fence_read_acceptance_delivery_and_navigation() -> Result<()> {
    for phase in ["read", "accept", "deliver", "revoke", "navigate"] {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path().canonicalize()?;
        let (case, id, current) = linked(&root).await?;
        let store = &case.session.store;
        let change = || std::fs::write(root.join("vote.md"), "Ballots now close Tuesday.");
        if phase == "read" {
            change()?;
            assert!(store.collaboration_answer(current).await?.is_none());
        } else {
            let context = store.collaboration_answer(current).await?.unwrap();
            case.session.apply(Command::Reserve(current)).await.unwrap();
            let accept = context.finish(r#"{"answer":"Friday is the deadline.","references":[1]}"#);
            if phase == "accept" {
                change()?;
                assert_eq!(
                    case.session.apply(accept).await,
                    Err(Rejection::Stopped(Reason::SourceUnavailable))
                );
            } else {
                store.apply_collaboration(accept).await?.0.unwrap();
                if phase == "navigate" {
                    case.session
                        .apply(Command::Deliver(current.request))
                        .await
                        .unwrap();
                }
                if phase == "revoke" {
                    case.owner.revoke_workspace_link(id).await?;
                } else {
                    change()?;
                }
                if phase != "navigate" {
                    assert_eq!(
                        case.session.apply(Command::Deliver(current.request)).await,
                        Err(Rejection::Stopped(Reason::SourceUnavailable))
                    );
                }
            }
        }
        let mut events = store.watch_events();
        for bot in [case.sender, case.recipient] {
            assert!(
                store
                    .collaboration_destination(bot, current.request)
                    .await?
                    .is_none()
            );
            let item = timeout(Duration::from_secs(3), async {
                loop {
                    let item = native_item(store, bot).await.unwrap();
                    if item["settled"] == true {
                        break item;
                    }
                    events.changed().await.unwrap();
                }
            })
            .await?;
            assert_eq!(item["collaboration"]["referencesUnavailable"], true);
            assert_eq!(item.to_string().contains("Friday"), phase == "navigate");
            assert!(!item.to_string().contains("Tuesday"));
        }
        assert!(store.collaboration_queue().await?.is_empty());
        case.session.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn restored_outbox_checks_the_bound_workspace_before_scheduling_a_report() -> Result<()> {
    for changed in [false, true] {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path().canonicalize()?;
        let (case, _, current) = linked(&root).await?;
        let store = &case.session.store;
        let turn = store.collaboration_answer(current).await?.unwrap();
        case.session.apply(Command::Reserve(current)).await.unwrap();
        let accept = turn.finish(r#"{"answer":"Friday is the deadline.","references":[1]}"#);
        store.apply_collaboration(accept).await?.0.unwrap();
        case.session.interrupt().await;
        drop(case.owner);
        if changed {
            std::fs::remove_file(root.join("vote.md"))?;
        }
        let session = Minutes::start(&case.directory, &case.home, Some(root)).await?;
        let mut events = session.store.watch_events();
        let saved = timeout(Duration::from_secs(3), async {
            loop {
                let request = session
                    .store
                    .collaboration(current.request)
                    .await
                    .unwrap()
                    .unwrap();
                if request.progress.state != State::PendingDelivery {
                    break request;
                }
                events.changed().await.unwrap();
            }
        })
        .await?;
        if changed {
            assert_eq!(
                saved.progress.state,
                State::Stopped(Reason::SourceUnavailable)
            );
            assert!(saved.progress.answer.is_none());
            assert!(session.store.collaboration_queue().await?.is_empty());
        } else {
            assert_eq!(saved.progress.state, State::Queued(Phase::Report));
            assert_eq!(session.store.collaboration_queue().await?.len(), 1);
        }
        session.close().await;
    }
    Ok(())
}
