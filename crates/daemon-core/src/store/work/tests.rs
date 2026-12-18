use metheus_local_tools::WriteArgs;
use serde_json::json;

use super::*;
use crate::host_tools::WorkspaceWrite;
use crate::store::recovery::dispatch::{DispatchError, Settlement as EffectSettlement};
use crate::store::{Role, insert_message, timeline};

#[test]
fn only_typed_infrastructure_problems_admit_retry() {
    assert!(retryable_work("interrupted", None));
    let legacy = r#"{"code":"turn_stream_truncated","message":"Stream interrupted"}"#;
    assert!(retryable_work("failed", Some(legacy)));
    for (failure, eligible) in [
        (TurnFailure::ProviderAuthentication, true),
        (TurnFailure::ProviderRateLimit, true),
        (TurnFailure::ProviderUnavailable, true),
        (TurnFailure::DaemonInterrupted, true),
        (TurnFailure::ContextRetryable, false),
        (TurnFailure::ContextAfterTools, false),
        (TurnFailure::EmptyModelReply, false),
        (TurnFailure::BotFailed, false),
        (TurnFailure::InterimReplyUnsaved, false),
        (TurnFailure::DispatchUnsaved, false),
    ] {
        let body = serde_json::to_string(&failure.problem()).unwrap();
        assert_eq!(retryable_work(failure.work_status(), Some(&body)), eligible);
        for status in ["queued", "running", "waiting", "completed"] {
            assert!(!retryable_work(status, Some(&body)));
        }
    }
}

async fn input(store: &Store, bot: Uuid, text: &'static str) -> UserMessageSource {
    store
        .run(move |db| {
            let message_id = insert_message(&db.connection, bot, Role::User, text)?;
            let source = UserMessageSource { bot, message_id };
            timeline::insert_message(&db.connection, bot, message_id, false)?;
            admit(&db.connection, source)?;
            Ok(source)
        })
        .await
        .unwrap()
}

async fn configure_provider(store: &Store) -> Result<()> {
    let settings = serde_json::from_value(json!({
        "provider": "openai", "model": "gpt-4o", "apiKey": "unit-test-provider-key",
    }))?;
    store.update_settings(settings, Default::default()).await?;
    Ok(())
}

#[tokio::test]
async fn pending_dispatch_follows_authored_message_order_including_attachments() -> Result<()> {
    use crate::attachments::Submission;
    use crate::store::knowledge::assets::Upload;
    use crate::store::{History, MessageInput};
    use metheus_protocol::library::UploadTarget;

    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let bot = store.create_bot("Reviewer".into()).await?.id;
    let other = store.create_bot("Other".into()).await?.id;
    configure_provider(&store).await?;
    let chat = async |bot, text: &str, submissions| -> Result<i64> {
        let input = MessageInput::Text {
            request_id: None,
            text: text.into(),
            submissions,
        };
        let Admission::Accepted { message_id, .. } = store
            .accept_message(bot, input, None, History::Live)
            .await?
        else {
            anyhow::bail!("expected chat admission");
        };
        Ok(message_id)
    };
    let first = chat(bot, "Review this", vec![]).await?;
    store
        .start_work(
            bot,
            Uuid::new_v4(),
            vec![UserMessageSource {
                bot,
                message_id: first,
            }],
            vec![],
        )
        .await?;
    let directory = tempfile::tempdir()?;
    let home = metheus_daemon_instance::DaemonHome::at(directory.path())?.lock()?;
    store.recover_library_deletions(&home).await?;
    let attachment = store
        .knowledge_index(bot)
        .upload(
            Upload {
                target: UploadTarget::Chat,
                key: Uuid::new_v4(),
                filename: "draft.txt".into(),
                media_type: None,
            },
            futures::stream::iter([Ok::<_, ()>(b"Draft")]),
        )
        .await?;
    let last = chat(
        bot,
        "",
        vec![Submission::Reference {
            id: attachment.asset_id,
        }],
    )
    .await?;
    chat(other, "Separate queue", vec![]).await?;
    // Even with clock skew, queue order comes from the durable IDs.
    store
        .run(move |db| {
            db.connection.execute(
                "UPDATE messages SET created_at = CASE WHEN id = ?1 THEN 1234 ELSE 100 END",
                [first],
            )?;
            Ok(())
        })
        .await?;
    assert_eq!(
        store.pending_dispatch(bot).await?,
        Some(PendingDispatch {
            oldest_message_id: first,
            latest_message_id: last,
            message_count: 2,
            pending_since_ms: 1234,
        })
    );
    Ok(())
}

#[tokio::test]
async fn a_card_action_with_the_user_role_never_enters_the_dispatch_queue() -> Result<()> {
    use crate::store::{History, MessageInput, Reply};

    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let bot = store.create_bot("Reviewer".into()).await?.id;
    configure_provider(&store).await?;
    let card = Uuid::new_v4();
    let mut reply = Reply::from("");
    reply.parts.cards.push(serde_json::from_value(json!({
        "kind": "bot_card", "id": card, "summary": "Review",
        "responses": [{"componentId": "root", "groupId": "confirm", "blocking": true, "lifetime": "single_use"}],
        "catalogVersion": crate::cards::catalog_version(), "revision": 1, "messages": [
            {"version": "1.0", "createSurface": {"surfaceId": card, "catalogId": "https://metheus.app/bot-card/v1"}},
            {"version": "1.0", "updateComponents": {"surfaceId": card, "components": [
                {"id": "root", "component": "Button", "child": "label", "action": {"event": {"name": "confirm"}}},
                {"id": "label", "component": "Text", "text": "Confirm"}
            ]}},
            {"version": "1.0", "updateDataModel": {"surfaceId": card, "path": "/", "value": {}}}
        ]
    }))?);
    let (_, message) = store
        .commit_reply(bot, Uuid::new_v4(), reply, None, Settlement::default())
        .await?;
    let action = MessageInput::Card(serde_json::from_value(json!({
        "requestId": Uuid::new_v4(), "card": {"messageId": message, "cardId": card},
        "action": {"version": "1.0", "action": {
            "surfaceId": card, "sourceComponentId": "root", "name": "confirm", "context": {},
            "timestamp": "2027-01-02T03:04:05Z", "metadata": {"extensions": {"metheus": {"revision": 1}}}
        }}
    }))?);
    assert!(matches!(
        store
            .accept_message(bot, action, None, History::Live)
            .await?,
        Admission::Accepted { .. }
    ));
    assert_eq!(
        store
            .conversation(bot)
            .await?
            .unwrap()
            .messages
            .last()
            .unwrap()
            .role,
        Role::User
    );
    assert_eq!(store.pending_dispatch(bot).await?, None);
    Ok(())
}

#[tokio::test]
async fn dispatch_only_acknowledges_the_running_subset_and_wakes_once() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let bot = store.create_bot("Reviewer".into()).await?.id;
    let first = input(&store, bot, "First").await;
    let second = input(&store, bot, "Second").await;
    let queued = input(&store, bot, "Queued").await;
    let turn = Uuid::new_v4();
    store
        .start_work(bot, turn, vec![first, second], vec![])
        .await?;
    let mut changes = store.watch_events();
    store
        .acknowledge_dispatch(Uuid::new_v4(), turn, vec![first.message_id])
        .await?;
    store
        .acknowledge_dispatch(bot, Uuid::new_v4(), vec![first.message_id])
        .await?;
    assert!(!changes.has_changed()?);
    let sent = vec![first.message_id, queued.message_id];
    store.acknowledge_dispatch(bot, turn, sent.clone()).await?;
    assert!(changes.has_changed()?);
    changes.borrow_and_update();
    let pending = store.pending_dispatch(bot).await?.unwrap();
    assert_eq!(pending.oldest_message_id, second.message_id);
    assert_eq!(pending.latest_message_id, queued.message_id);
    assert_eq!(pending.message_count, 2);
    store.acknowledge_dispatch(bot, turn, sent).await?;
    assert!(!changes.has_changed()?);
    Ok(())
}

#[tokio::test]
async fn terminal_work_leaves_the_dispatch_queue_even_without_a_model_start() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let bot = store.create_bot("Reviewer".into()).await?.id;
    let completed = input(&store, bot, "Finish").await;
    let turn = Uuid::new_v4();
    store.start_work(bot, turn, vec![completed], vec![]).await?;
    store
        .commit_reply(bot, turn, "Finished".into(), None, Settlement::default())
        .await?;
    assert_eq!(store.pending_dispatch(bot).await?, None);

    let failed = input(&store, bot, "Fail before admission to Rig").await;
    store
        .fail_work(
            bot,
            Uuid::new_v4(),
            Settlement {
                undelivered: Some(failed.message_id),
                ..Default::default()
            },
            TurnFailure::ProviderUnavailable,
        )
        .await?;
    assert_eq!(store.pending_dispatch(bot).await?, None);
    assert_eq!(store.retry(failed).await?, Retry::Queued);
    assert_eq!(store.pending_dispatch(bot).await?, None);

    let interrupted = input(&store, bot, "Held by Memory").await;
    store
        .start_work(bot, Uuid::new_v4(), vec![interrupted], vec![])
        .await?;
    let queued = input(&store, bot, "Still queued").await;
    drop(store);
    let reopened = Store::open(file.path())?;
    let pending = reopened.pending_dispatch(bot).await?.unwrap();
    assert_eq!(pending.message_count, 1);
    assert_eq!(pending.oldest_message_id, queued.message_id);
    Ok(())
}

#[tokio::test]
async fn conversation_preview_follows_work_without_changing_the_message_position() {
    use crate::store::PreviewStatus;

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let source = input(&store, bot, "Review this").await;
    let turn = Uuid::new_v4();
    store
        .start_work(bot, turn, vec![source], vec![])
        .await
        .unwrap();
    let preview = store.conversation_previews().await.unwrap().pop().unwrap();
    assert_eq!(preview.text, "Review this");
    assert_eq!(preview.role, Some(Role::User));
    assert_eq!(preview.status, Some(PreviewStatus::Working));
    let consent = store.begin_desktop_consent(bot).unwrap();
    assert_eq!(
        store.conversation_previews().await.unwrap()[0].status,
        Some(PreviewStatus::Approval)
    );
    drop(consent);
    store
        .fail_work(bot, turn, Settlement::default(), TurnFailure::BotFailed)
        .await
        .unwrap();
    let failed = store.conversation_previews().await.unwrap().pop().unwrap();
    assert_eq!(failed.position, preview.position);
    assert_eq!(failed.status, Some(PreviewStatus::Failed));
}

#[tokio::test]
async fn conversation_preview_keeps_failed_answer_work_on_the_question() -> anyhow::Result<()> {
    use crate::store::{Admission, History, MessageInput, PreviewStatus, Reply};

    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let bot = store.create_bot("Reviewer".into()).await?.id;
    configure_provider(&store).await?;
    let card = Uuid::new_v4();
    let mut reply = Reply::from("");
    reply.parts.cards.push(serde_json::from_value(json!({
        "kind": "question", "id": card, "blocking": true, "question": {
            "id": "draft", "prompt": "Which draft?", "kind": "single",
            "options": [{"id": "first", "label": "First draft"}]
        }
    }))?);
    let (_, question) = store
        .commit_reply(bot, Uuid::new_v4(), reply, None, Settlement::default())
        .await?;
    let answer = MessageInput::Card(serde_json::from_value(json!({
        "requestId": Uuid::new_v4(), "card": {"messageId": question, "cardId": card},
        "selection": {"questionId": "draft", "optionId": "first"}
    }))?);
    let Admission::Accepted { message_id, .. } = store
        .accept_message(bot, answer, None, History::Live)
        .await?
    else {
        anyhow::bail!("expected an accepted answer");
    };
    assert_eq!(store.pending_dispatch(bot).await?, None);
    let turn = Uuid::new_v4();
    store
        .start_work(
            bot,
            turn,
            vec![UserMessageSource { bot, message_id }],
            vec![],
        )
        .await?;
    assert_eq!(
        store.conversation_previews().await?[0].status,
        Some(PreviewStatus::Working)
    );
    store
        .fail_work(bot, turn, Settlement::default(), TurnFailure::BotFailed)
        .await?;
    let failed = store.conversation_previews().await?.pop().unwrap();
    assert_eq!(failed.text, "Which draft?");
    assert_eq!(failed.status, Some(PreviewStatus::Failed));
    store
        .commit_reply(
            bot,
            Uuid::new_v4(),
            "New reply".into(),
            None,
            Settlement::default(),
        )
        .await?;
    assert_eq!(store.conversation_previews().await?[0].status, None);
    Ok(())
}

fn delegation() -> Report {
    Report {
        request: DelegationId(Uuid::new_v4()),
        agent: SubagentId(Uuid::new_v4()),
    }
}

#[tokio::test]
async fn only_explicitly_covered_requests_join_and_settle_with_a_report_only_turn() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let other = store.create_bot("Unrelated".into()).await.unwrap().id;
    let one = input(&store, bot, "First review").await;
    let skipped = input(&store, bot, "Keep this open").await;
    let three = input(&store, bot, "Third review").await;
    let separate = input(&store, bot, "Another reviewer").await;
    let later = input(&store, bot, "Later follow-up").await;
    let turn = Uuid::new_v4();
    let a = delegation();
    let b = delegation();
    let middle = Report {
        agent: a.agent,
        ..delegation()
    };
    let named = Report {
        agent: a.agent,
        ..delegation()
    };
    let follow_up = Report {
        agent: a.agent,
        ..delegation()
    };
    store
        .start_work(
            bot,
            turn,
            vec![one, skipped, three, separate, later],
            vec![],
        )
        .await
        .unwrap();
    for (source, request) in [
        (one, a),
        (separate, b),
        (skipped, middle),
        (three, named),
        (later, follow_up),
    ] {
        store.add_delegation(source, turn, request).await.unwrap();
    }
    store
        .settle_reply_without_message(bot, turn, None, Settlement::default())
        .await
        .unwrap();
    let coverage = ReportCoverage {
        named,
        additional: vec![a.request, a.request],
    };
    for (owner, invalid) in [
        (other, named),
        (
            bot,
            Report {
                agent: a.agent,
                ..delegation()
            },
        ),
        (
            bot,
            Report {
                agent: a.agent,
                request: b.request,
            },
        ),
    ] {
        let report = ReportCoverage {
            named: invalid,
            ..coverage.clone()
        };
        assert!(
            store
                .start_work(owner, Uuid::new_v4(), vec![], vec![report.clone()])
                .await
                .unwrap()
                .is_empty()
        );
        store.consume_report(owner, report, Ok(())).await.unwrap();
    }
    let reporting = Uuid::new_v4();
    let reports = vec![coverage.clone(), coverage.clone()];
    let started = store
        .start_work(bot, reporting, vec![], reports.clone())
        .await
        .unwrap();
    assert_eq!(started, [one.message_id, three.message_id]);
    assert_eq!(
        store
            .report_source(bot, &named)
            .unwrap()
            .unwrap()
            .message_id,
        three.message_id
    );
    let settlement = || Settlement {
        reports: reports.clone(),
        ..Settlement::default()
    };
    let db = Connection::open(file.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_settlement BEFORE INSERT ON conversation_events
        WHEN NEW.name = 'item' BEGIN SELECT RAISE(ABORT, 'event failed'); END;",
    )
    .unwrap();
    assert!(
        store
            .settle_reply_without_message(bot, reporting, None, settlement())
            .await
            .is_err()
    );
    for report in [a, middle, b, named, follow_up] {
        assert!(store.report_source(bot, &report).unwrap().is_some());
    }
    db.execute_batch("DROP TRIGGER fail_settlement").unwrap();
    store
        .settle_reply_without_message(bot, reporting, None, settlement())
        .await
        .unwrap();
    for report in [a, named] {
        assert!(store.report_source(bot, &report).unwrap().is_none());
    }
    let late = ReportCoverage {
        named,
        additional: vec![middle.request],
    };
    assert!(
        store
            .start_work(bot, Uuid::new_v4(), vec![], vec![coverage, late.clone()])
            .await
            .unwrap()
            .is_empty()
    );
    store
        .consume_report(bot, late, Err(TurnFailure::BotFailed))
        .await
        .unwrap();
    for report in [middle, b, follow_up] {
        assert!(store.report_source(bot, &report).unwrap().is_some());
    }
    let snapshot = store.conversation_snapshot(bot).await.unwrap().unwrap();
    assert_eq!(
        snapshot
            .work
            .iter()
            .map(|work| work.message_id)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([skipped.message_id, separate.message_id, later.message_id])
    );
}

#[tokio::test]
async fn a_terminal_parent_failure_releases_completed_effects_but_keeps_unknown_outcomes() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let source = input(&store, bot, "Write the report").await;
    let turn = Uuid::new_v4();
    store
        .start_work(bot, turn, vec![source], vec![])
        .await
        .unwrap();
    let owner = ReceiptOwner::Turn(turn);
    let receipts = || store.with_connection(move |db| recovery::effect_receipts(db, bot, owner));
    let write = |path: &str| {
        WorkspaceWrite::new(WriteArgs {
            path: path.into(),
            content: "draft".into(),
        })
        .unwrap()
    };
    let unknown = write("unconfirmed");
    for (operation, outcome) in [
        (&write("report"), EffectSettlement::Completed),
        (&unknown, EffectSettlement::Unknown),
    ] {
        store
            .prepare_workspace_write(bot, Some(owner), operation)
            .await
            .unwrap()
            .reserve(&store, |_| Ok(true))
            .await
            .unwrap()
            .settle(outcome)
            .await
            .unwrap();
    }
    let late = store
        .prepare_workspace_write(bot, Some(owner), &write("late"))
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap();
    assert_eq!(receipts().await.unwrap().len(), 1);
    store
        .fail_work(bot, turn, Settlement::default(), TurnFailure::BotFailed)
        .await
        .unwrap();
    assert!(receipts().await.unwrap().is_empty());
    late.settle(EffectSettlement::Completed).await.unwrap();
    assert!(receipts().await.unwrap().is_empty());
    assert!(matches!(
        store.prepare_workspace_write(bot, None, &unknown).await,
        Err(DispatchError::OutcomeUnknown)
    ));
    assert!(
        store
            .prepare_workspace_write(bot, None, &unknown)
            .await
            .unwrap()
            .requires_confirmation()
    );
}

#[tokio::test]
async fn a_direct_report_preserves_a_shared_owners_retry_and_queued_handoff() {
    enum RetryStage {
        Failed,
        Queued,
        Running,
    }
    use RetryStage::{Failed, Queued, Running};
    for stage in [Failed, Queued, Running] {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let retry = input(&store, bot, "Write the report").await;
        let waiting = input(&store, bot, "Check the draft").await;
        let turn = Uuid::new_v4();
        store
            .start_work(bot, turn, vec![retry, waiting], vec![])
            .await
            .unwrap();
        let named = delegation();
        store.add_delegation(waiting, turn, named).await.unwrap();
        store
            .add_delegation(retry, turn, delegation())
            .await
            .unwrap();
        let write = WorkspaceWrite::new(WriteArgs {
            path: "report".into(),
            content: "draft".into(),
        })
        .unwrap();
        let prepare =
            |turn| store.prepare_workspace_write(bot, Some(ReceiptOwner::Turn(turn)), &write);
        prepare(turn)
            .await
            .unwrap()
            .reserve(&store, |_| Ok(true))
            .await
            .unwrap()
            .settle(EffectSettlement::Completed)
            .await
            .unwrap();
        store
            .settle_reply_without_message(bot, turn, None, Settlement::default())
            .await
            .unwrap();
        store
            .fail_work(
                bot,
                turn,
                Settlement {
                    started: vec![retry.message_id],
                    ..Settlement::default()
                },
                TurnFailure::ProviderUnavailable,
            )
            .await
            .unwrap();
        let next = Uuid::new_v4();
        if !matches!(stage, Failed) {
            assert_eq!(store.retry(retry).await.unwrap(), Retry::Queued);
        }
        if matches!(stage, Running) {
            store
                .start_work(bot, next, vec![retry], vec![])
                .await
                .unwrap();
            let retained = store
                .with_connection(move |db| {
                    recovery::effect_receipts(db, bot, ReceiptOwner::Turn(turn))
                })
                .await
                .unwrap();
            assert_eq!(retained.len(), 1, "the other message is still waiting");
        }
        store
            .consume_report(
                bot,
                ReportCoverage {
                    named,
                    additional: vec![],
                },
                Ok(()),
            )
            .await
            .unwrap();
        if matches!(stage, Failed) {
            assert_eq!(store.retry(retry).await.unwrap(), Retry::Queued);
        }
        if !matches!(stage, Running) {
            store
                .start_work(bot, next, vec![retry], vec![])
                .await
                .unwrap();
        }
        assert!(prepare(next).await.unwrap().requires_confirmation());
    }
}

#[tokio::test]
async fn delegated_work_keeps_completed_effects_until_the_last_report_settles() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let first = input(&store, bot, "Update the report and ask a reviewer").await;
    let second = input(&store, bot, "Ask for another review too").await;
    let original = Uuid::new_v4();
    let report = WorkspaceWrite::new(WriteArgs {
        path: "report".into(),
        content: "draft".into(),
    })
    .unwrap();
    let prepare =
        |turn| store.prepare_workspace_write(bot, Some(ReceiptOwner::Turn(turn)), &report);
    let receipts = |turn| {
        store
            .with_connection(move |db| recovery::effect_receipts(db, bot, ReceiptOwner::Turn(turn)))
    };
    store
        .start_work(bot, original, vec![first, second], vec![])
        .await
        .unwrap();
    let earlier = delegation();
    let reports = [
        earlier,
        Report {
            agent: earlier.agent,
            ..delegation()
        },
    ];
    store
        .add_delegation(first, original, reports[0])
        .await
        .unwrap();
    store
        .add_delegation(second, original, reports[1])
        .await
        .unwrap();
    assert_eq!(
        store
            .report_source(bot, &reports[0])
            .unwrap()
            .unwrap()
            .message_id,
        first.message_id
    );
    let mismatched = Report {
        request: reports[0].request,
        agent: delegation().agent,
    };
    assert!(store.report_source(bot, &mismatched).unwrap().is_none());
    prepare(original)
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap()
        .settle(EffectSettlement::Completed)
        .await
        .unwrap();
    store
        .settle_reply_without_message(bot, original, None, Settlement::default())
        .await
        .unwrap();
    assert_eq!(receipts(original).await.unwrap().len(), 1);

    // The later request can be answered independently of the earlier one.
    for (report, source, old_receipts) in [(reports[1], second, 1), (reports[0], first, 0)] {
        let report = ReportCoverage {
            named: report,
            additional: vec![],
        };
        let reporting_turn = Uuid::new_v4();
        let started = store
            .start_work(bot, reporting_turn, vec![], vec![report.clone()])
            .await
            .unwrap();
        assert_eq!(started, [source.message_id]);
        assert!(
            prepare(reporting_turn)
                .await
                .unwrap()
                .requires_confirmation()
        );
        assert_eq!(receipts(original).await.unwrap().len(), old_receipts);
        store
            .settle_reply_without_message(
                bot,
                reporting_turn,
                None,
                Settlement {
                    started,
                    reports: vec![report],
                    ..Settlement::default()
                },
            )
            .await
            .unwrap();
        assert!(receipts(reporting_turn).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn coalesced_reports_keep_each_original_receipt_until_the_answer() -> anyhow::Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let bot = store.create_bot("Reviewer".into()).await?.id;
    let mut reports = Vec::new();
    let mut inputs = Vec::new();
    let receipts = |turn| {
        store
            .with_connection(move |db| recovery::effect_receipts(db, bot, ReceiptOwner::Turn(turn)))
    };
    for name in ["Alder", "Birch"] {
        let source = input(&store, bot, name).await;
        let turn = Uuid::new_v4();
        let named = delegation();
        store.start_work(bot, turn, vec![source], vec![]).await?;
        store.add_delegation(source, turn, named).await?;
        let write = WorkspaceWrite::new(WriteArgs {
            path: name.into(),
            content: "draft".into(),
        })
        .unwrap();
        store
            .prepare_workspace_write(bot, Some(ReceiptOwner::Turn(turn)), &write)
            .await?
            .reserve(&store, |_| Ok(true))
            .await
            .unwrap()
            .settle(EffectSettlement::Completed)
            .await?;
        store
            .settle_reply_without_message(bot, turn, None, Settlement::default())
            .await?;
        store
            .commit_subagent_report(bot, format!("Reviewed {name}").into(), named, name.into())
            .await?;
        assert_eq!(receipts(turn).await?.len(), 1);
        assert_eq!(
            store.report_source(bot, &named)?.unwrap().message_id,
            source.message_id
        );
        reports.push(ReportCoverage {
            named,
            additional: vec![],
        });
        inputs.push(source.message_id);
    }
    let chat = input(&store, bot, "Both reviews?").await;
    let turn = Uuid::new_v4();
    let started = store
        .start_work(bot, turn, vec![chat], reports.clone())
        .await?;
    assert_eq!(started, [chat.message_id, inputs[0], inputs[1]]);
    assert_eq!(receipts(turn).await?.len(), 2);
    for report in &reports {
        assert!(store.report_source(bot, &report.named)?.is_some());
    }
    store
        .settle_reply_without_message(
            bot,
            turn,
            None,
            Settlement {
                started,
                reports: reports.clone(),
                ..Settlement::default()
            },
        )
        .await?;
    for report in reports {
        assert!(store.report_source(bot, &report.named)?.is_none());
    }
    assert!(receipts(turn).await?.is_empty());
    Ok(())
}

async fn schedule_releases(store: &Store, bot: Uuid) {
    let args = serde_json::from_value(json!({
        "action":"create", "name":"Releases", "instructions":"Check the release notes",
        "timeZone":"Etc/UTC", "recurrence":{"kind":"interval", "seconds":3600},
        "reportingMode":"new_findings"
    }))
    .unwrap();
    store.manage_scheduled(bot, args, None).await.unwrap();
}

async fn start_release_run(store: &Store, bot: Uuid) -> Uuid {
    use crate::store::History;
    let plan = store
        .scheduled_plans(Some(bot))
        .await
        .unwrap()
        .pop()
        .unwrap();
    store
        .start_scheduled(bot, plan.id, plan.next_occurrence.unwrap(), History::Live)
        .await
        .unwrap()
        .run
        .unwrap()
        .id
}

#[tokio::test]
async fn a_run_retires_only_its_corrections_and_preserves_the_outcome_while_other_work_waits() {
    use crate::store::scheduled_tasks;

    for stopped in [true, false] {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        schedule_releases(&store, bot).await;
        let run = start_release_run(&store, bot).await;
        let source = input(&store, bot, "Check beta releases and ask a reviewer").await;
        let turn = Uuid::new_v4();
        store
            .start_work(bot, turn, vec![source], vec![])
            .await
            .unwrap();
        let correction = Report {
            agent: SubagentId::scheduled(run),
            ..delegation()
        };
        let other = delegation();
        for request in [correction, other] {
            store.add_delegation(source, turn, request).await.unwrap();
        }
        store
            .settle_reply_without_message(bot, turn, None, Settlement::default())
            .await
            .unwrap();
        if stopped {
            store.stop_scheduled_run(bot, run).await.unwrap().unwrap();
        } else {
            store
                .finish_scheduled(
                    run,
                    scheduled_tasks::Report::InvalidFindings,
                    Some(ReportCoverage {
                        named: correction,
                        additional: vec![],
                    }),
                )
                .await
                .unwrap()
                .unwrap();
        }
        assert!(store.report_source(bot, &correction).unwrap().is_none());
        assert!(store.report_source(bot, &other).unwrap().is_some());
        let pending = store.conversation_snapshot(bot).await.unwrap().unwrap();
        assert_eq!(pending.work[0].status, "waiting");
        assert!(pending.work[0].problem.is_none());
        store
            .consume_report(
                bot,
                ReportCoverage {
                    named: other,
                    additional: vec![],
                },
                Ok(()),
            )
            .await
            .unwrap();
        let snapshot = json!(store.conversation_snapshot(bot).await.unwrap().unwrap());
        let work = &snapshot["items"][0]["work"];
        if stopped {
            assert_eq!(work["status"], "completed");
            assert!(store.live_events_after(0).await.unwrap().is_empty());
        } else {
            assert_eq!(work["status"], "failed");
            assert_eq!(work["problem"]["code"], "turn_bot_failed");
        }
    }
}

#[tokio::test]
async fn only_the_active_run_can_commit_its_result_and_release_shared_receipts() {
    use crate::store::scheduled_tasks;

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    schedule_releases(&store, bot).await;
    let stopped = start_release_run(&store, bot).await;
    assert!(
        store
            .stop_scheduled_run(bot, stopped)
            .await
            .unwrap()
            .is_some()
    );
    let active = start_release_run(&store, bot).await;
    let correction = input(&store, bot, "Use the beta release instead").await;
    let shared = input(&store, bot, "Confirm with another reviewer").await;
    let turn = Uuid::new_v4();
    store
        .start_work(bot, turn, vec![correction, shared], vec![])
        .await
        .unwrap();
    let named = delegation();
    let other = delegation();
    store.add_delegation(correction, turn, named).await.unwrap();
    store.add_delegation(shared, turn, other).await.unwrap();
    let coverage = ReportCoverage {
        named,
        additional: vec![],
    };
    let receipts = || {
        store
            .with_connection(move |db| recovery::effect_receipts(db, bot, ReceiptOwner::Turn(turn)))
    };
    let summary = WorkspaceWrite::new(WriteArgs {
        path: "summary".into(),
        content: "release notes".into(),
    })
    .unwrap();
    store
        .prepare_workspace_write(bot, Some(ReceiptOwner::Turn(turn)), &summary)
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap()
        .settle(EffectSettlement::Completed)
        .await
        .unwrap();
    store
        .settle_reply_without_message(bot, turn, None, Settlement::default())
        .await
        .unwrap();
    let quiet = || scheduled_tasks::Report::findings(r#"{"findings":[]}"#.into()).unwrap();
    assert!(
        store
            .finish_scheduled(
                stopped,
                scheduled_tasks::Report::InvalidFindings,
                Some(coverage.clone())
            )
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.scheduled_action_is_active(active).unwrap());
    assert!(store.scheduled_run_failures(bot).await.unwrap().is_empty());
    assert!(store.report_source(bot, &named).unwrap().is_some());

    let db = Connection::open(file.path()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_correction BEFORE INSERT ON conversation_events
        WHEN NEW.name = 'item' BEGIN SELECT RAISE(ABORT, 'event failed'); END;",
    )
    .unwrap();
    assert!(
        store
            .finish_scheduled(active, quiet(), Some(coverage.clone()))
            .await
            .is_err()
    );
    assert!(store.scheduled_action_is_active(active).unwrap());
    assert!(store.report_source(bot, &named).unwrap().is_some());
    db.execute_batch("DROP TRIGGER reject_correction").unwrap();
    let finished = store
        .finish_scheduled(active, quiet(), Some(coverage))
        .await
        .unwrap()
        .unwrap();
    assert!(finished.published.is_none());
    assert!(!store.scheduled_action_is_active(active).unwrap());
    assert!(store.report_source(bot, &named).unwrap().is_none());
    assert_eq!(receipts().await.unwrap().len(), 1);
    assert!(store.live_events_after(0).await.unwrap().is_empty());
    store
        .consume_report(
            bot,
            ReportCoverage {
                named: other,
                additional: vec![],
            },
            Ok(()),
        )
        .await
        .unwrap();
    assert!(receipts().await.unwrap().is_empty());
    let snapshot = serde_json::to_value(store.conversation_snapshot(bot).await.unwrap()).unwrap();
    for item in snapshot["items"].as_array().unwrap() {
        assert_eq!(item["work"]["status"], "completed");
    }
}

#[tokio::test]
async fn coalesced_attempt_admits_one_replacement_and_transfers_completed_and_running_effects() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let first = input(&store, bot, "Start the update").await;
    let second = input(&store, bot, "Also update the summary").await;
    let original = Uuid::new_v4();
    let replacement = Uuid::new_v4();
    let prepare = async |turn, path: &'static str| {
        let write = WorkspaceWrite::new(WriteArgs {
            path: path.into(),
            content: "draft".into(),
        })
        .unwrap();
        store
            .prepare_workspace_write(bot, Some(ReceiptOwner::Turn(turn)), &write)
            .await
    };

    store
        .start_work(bot, original, vec![first, second], vec![])
        .await
        .unwrap();
    assert_eq!(store.retry(first).await.unwrap(), Retry::Unavailable);
    let prior = delegation();
    store.add_delegation(first, original, prior).await.unwrap();
    prepare(original, "report")
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap()
        .settle(EffectSettlement::Completed)
        .await
        .unwrap();
    let late = prepare(original, "summary")
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap();
    let stale = prepare(original, "appendix").await.unwrap();
    let event = store
        .fail_work(
            bot,
            original,
            Settlement::default(),
            TurnFailure::ProviderUnavailable,
        )
        .await
        .unwrap();
    let event: serde_json::Value = serde_json::from_str(&event.data).unwrap();
    assert_eq!(event["messageId"], second.message_id);
    let notices = store.live_events_after(0).await.unwrap();
    let [notifications::LiveEvent::Notification(notice)] = notices.as_slice() else {
        panic!("expected one Device Notification for the failed Conversation Turn");
    };
    assert_eq!(notice.kind, notifications::Kind::ActionableFailure);
    assert_eq!(
        notice.destination,
        metheus_protocol::NotificationDestination::Conversation
    );
    assert_eq!(store.pending_dispatch(bot).await.unwrap(), None);
    let (one, two) = tokio::join!(store.retry(first), store.retry(second));
    let (one, two) = (one.unwrap(), two.unwrap());
    let leader = match (one, two) {
        (Retry::Queued, Retry::Unavailable) => first,
        (Retry::Unavailable, Retry::Queued) => second,
        states => panic!("expected one queued continuation, got {states:?}"),
    };
    assert_eq!(store.pending_dispatch(bot).await.unwrap(), None);
    let queued = store.recovery_queue().await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].message_id, leader.message_id);
    assert!(store.report_source(bot, &prior).unwrap().is_none());
    assert!(
        store
            .load_queued(leader, super::super::History::Live)
            .unwrap()
            .is_none()
    );
    configure_provider(&store).await.unwrap();
    let resumed = store
        .load_queued(leader, super::super::History::Live)
        .unwrap()
        .unwrap();
    assert_eq!(
        resumed.continuation.unwrap().messages,
        [first.message_id, second.message_id]
    );
    store
        .start_work(bot, replacement, vec![leader], vec![])
        .await
        .unwrap();
    assert_eq!(store.pending_dispatch(bot).await.unwrap(), None);
    let late_report = ReportCoverage {
        named: prior,
        additional: vec![],
    };
    assert!(
        store
            .start_work(bot, Uuid::new_v4(), vec![], vec![late_report.clone()])
            .await
            .unwrap()
            .is_empty()
    );
    store
        .consume_report(bot, late_report, Err(TurnFailure::BotFailed))
        .await
        .unwrap();
    let snapshot = store.conversation_snapshot(bot).await.unwrap().unwrap();
    assert_eq!(snapshot.work.len(), 2);
    assert!(snapshot.work.iter().all(|work| work.status == "running"));
    assert!(matches!(
        stale.reserve(&store, |_| Ok(true)).await,
        Err(DispatchError::Stale)
    ));
    assert!(matches!(
        prepare(replacement, "summary").await,
        Err(DispatchError::AlreadyRunning)
    ));
    late.settle(EffectSettlement::Completed).await.unwrap();
    for path in ["report", "summary"] {
        assert!(
            prepare(replacement, path)
                .await
                .unwrap()
                .requires_confirmation()
        );
    }
    assert!(
        !prepare(replacement, "appendix")
            .await
            .unwrap()
            .requires_confirmation()
    );
    store
        .settle_reply_without_message(bot, replacement, None, Settlement::default())
        .await
        .unwrap();
    assert_eq!(store.retry(first).await.unwrap(), Retry::Unavailable);
    assert_eq!(store.retry(second).await.unwrap(), Retry::Unavailable);
    store
        .with_connection(move |db| {
            for turn in [original, replacement] {
                assert!(recovery::effect_receipts(db, bot, ReceiptOwner::Turn(turn))?.is_empty());
            }
            Ok(())
        })
        .await
        .unwrap();
}
