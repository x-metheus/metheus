use serde_json::json;

use super::*;
use crate::store::recovery::EffectScope;
use crate::store::recovery::dispatch::{DispatchError, Settlement as EffectSettlement};
use crate::store::{Role, insert_message, timeline};

#[test]
fn only_typed_infrastructure_problems_admit_retry() {
    for (status, code) in [
        (401, Problem::TurnProviderAuthenticationFailed),
        (403, Problem::TurnProviderAuthenticationFailed),
        (429, Problem::TurnProviderRateLimited),
        (500, Problem::TurnProviderUnavailable),
        (503, Problem::TurnProviderUnavailable),
        (400, Problem::TurnBotFailed),
    ] {
        let error =
            ErrorReport::new(ErrorKind::ProviderResponse, "fixture").with_http_status(status);
        let failure = TurnFailure::from_model_error(&error, StreamProgress::BeforeOutput);
        assert_eq!(failure.problem().problem, ProblemKind::Daemon(code));
    }
    let network = ErrorReport::new(ErrorKind::Http, "fixture");
    assert!(matches!(
        TurnFailure::from_model_error(&network, StreamProgress::BeforeOutput),
        TurnFailure::ProviderUnavailable
    ));
    assert!(matches!(
        TurnFailure::from_model_error(&network, StreamProgress::AfterOutput),
        TurnFailure::StreamTruncated
    ));
    assert!(matches!(
        TurnFailure::from_model_error(
            &rig_core::serve::stream_truncated(),
            StreamProgress::AfterOutput
        ),
        TurnFailure::StreamTruncated
    ));
    let mut refusal = ErrorReport::new(ErrorKind::ProviderResponse, "fixture");
    refusal.refusal = true;
    assert!(matches!(
        TurnFailure::from_model_error(&refusal, StreamProgress::AfterOutput),
        TurnFailure::EmptyModelReply
    ));
    assert!(retryable_work("interrupted", None));
    for (failure, eligible) in [
        (TurnFailure::ProviderAuthentication, true),
        (TurnFailure::ProviderRateLimit, true),
        (TurnFailure::ProviderUnavailable, true),
        (TurnFailure::StreamTruncated, true),
        (TurnFailure::DaemonInterrupted, true),
        (TurnFailure::ContextRetryable, false),
        (TurnFailure::ContextAfterTools, false),
        (TurnFailure::EmptyModelReply, false),
        (TurnFailure::BotFailed, false),
        (TurnFailure::InterimReplyUnsaved, false),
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

#[tokio::test]
async fn delegated_work_keeps_completed_effects_until_the_last_report_settles() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let first = input(&store, bot, "Update the report and ask a reviewer").await;
    let second = input(&store, bot, "Ask for another review too").await;
    let original = Uuid::new_v4();
    let prepare = |turn| {
        store.prepare_effect(
            bot,
            Some(ReceiptOwner::Turn(turn)),
            EffectScope::Daemon,
            "write".into(),
            json!({"path": "report"}),
        )
    };
    let receipts = |turn| {
        store
            .with_connection(move |db| recovery::effect_receipts(db, bot, ReceiptOwner::Turn(turn)))
    };
    store
        .start_work(bot, original, vec![first, second], vec![])
        .await
        .unwrap();
    let reports = [
        Report {
            request: "first-request".into(),
            agent: "first-reviewer".into(),
        },
        Report {
            request: "second-request".into(),
            agent: "second-reviewer".into(),
        },
    ];
    store
        .add_delegation(first, original, reports[0].clone())
        .await
        .unwrap();
    store
        .add_delegation(second, original, reports[1].clone())
        .await
        .unwrap();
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

    for (report, source, old_receipts) in [
        (reports[0].clone(), first, 1),
        (reports[1].clone(), second, 0),
    ] {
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
async fn coalesced_attempt_admits_one_replacement_and_transfers_completed_and_running_effects() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let first = input(&store, bot, "Start the update").await;
    let second = input(&store, bot, "Also update the summary").await;
    let original = Uuid::new_v4();
    let replacement = Uuid::new_v4();
    let prepare = |turn, path: &'static str| {
        store.prepare_effect(
            bot,
            Some(ReceiptOwner::Turn(turn)),
            EffectScope::Daemon,
            "write".into(),
            json!({"path": path}),
        )
    };

    store
        .start_work(bot, original, vec![first, second], vec![])
        .await
        .unwrap();
    assert_eq!(store.retry(first).await.unwrap(), Retry::Unavailable);
    store
        .add_delegation(
            first,
            original,
            Report {
                request: "prior-request".into(),
                agent: "reviewer".into(),
            },
        )
        .await
        .unwrap();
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
            TurnFailure::StreamTruncated,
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
    let (one, two) = tokio::join!(store.retry(first), store.retry(second));
    let (one, two) = (one.unwrap(), two.unwrap());
    let leader = match (one, two) {
        (Retry::Queued, Retry::Unavailable) => first,
        (Retry::Unavailable, Retry::Queued) => second,
        states => panic!("expected one queued continuation, got {states:?}"),
    };
    let queued = store.recovery_queue().await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].message_id, leader.message_id);
    assert!(
        store
            .report_source(
                bot,
                &Report {
                    request: "prior-request".into(),
                    agent: "reviewer".into()
                }
            )
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .load_queued(leader, super::super::History::Live)
            .unwrap()
            .is_none()
    );
    store
        .start_work(bot, replacement, vec![leader], vec![])
        .await
        .unwrap();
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
