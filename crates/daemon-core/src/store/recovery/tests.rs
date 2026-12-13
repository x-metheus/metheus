use chrono::{Duration, Utc};
use metheus_local_tools::{ShellArgs, WriteArgs};
use serde_json::json;

use super::*;
use crate::host_tools::{WorkspaceShell, WorkspaceWrite};
use crate::store::History;
use crate::store::scheduled_tasks::Report;

fn write(path: &str) -> WorkspaceWrite {
    WorkspaceWrite::new(WriteArgs {
        path: path.into(),
        content: "sample private payload".into(),
    })
    .unwrap()
}

fn shell(cwd: Option<&str>, timeout_secs: Option<u64>) -> WorkspaceShell {
    WorkspaceShell::new(ShellArgs {
        command: "update-report".into(),
        cwd: cwd.map(Into::into),
        timeout_secs,
    })
    .unwrap()
}

#[tokio::test]
async fn effect_storage_errors_preserve_the_cause_and_hide_it_from_diagnostics() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let private = "private storage diagnostic";
    let error = store
        .prepare_effect_with(Uuid::new_v4(), None, move |_| Err(anyhow::anyhow!(private)))
        .await
        .unwrap_err();
    use std::error::Error;
    assert_eq!(error.source().unwrap().to_string(), private);
    assert_eq!(error.code(), "effect_storage_unavailable");
    assert!(!format!("{error:?}").contains(private));
    assert!(!error.to_string().contains(private));
}

#[tokio::test]
async fn guard_replacement_compares_confirmed_ids_and_recovers_in_flight_after_restart() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let initial = GuardId {
        bot,
        call: Uuid::from_u128(1),
    };
    let next = GuardId {
        bot,
        call: Uuid::from_u128(2),
    };
    let replacement = GuardId {
        bot,
        call: Uuid::from_u128(3),
    };
    let in_flight = store
        .with_connection(move |db| {
            let tx = db.transaction()?;
            let scope = EffectScope::Mcp {
                connection: Uuid::from_u128(4),
                account_revision: 5,
            };
            let effect = effect_key(
                &tx,
                scope,
                "create",
                json!({"x":1, "nested":{"key":"private-value","y":2}}),
            )?;
            let equivalent = effect_key(
                &tx,
                scope,
                "create",
                json!({"nested":{"y":2,"key":"private-value"}, "x":1}),
            )?;
            assert_eq!(effect, equivalent);
            assert_eq!(effect.operation(), "mcp_call");
            assert!(reserve_guard(&tx, initial, &effect, &[])?);
            assert!(!reserve_guard(&tx, next, &effect, &[initial])?);
            assert!(mark_guard_unknown(&tx, initial)?);
            assert!(!reserve_guard(&tx, next, &effect, &[])?);
            assert!(reserve_guard(&tx, next, &effect, &[initial])?);
            assert!(!clear_guard(&tx, initial)?);
            assert_eq!(
                guards_for(&tx, &effect)?,
                [EffectGuard {
                    id: next,
                    state: GuardState::InFlight
                }]
            );
            let other_account = effect_key(
                &tx,
                EffectScope::Mcp {
                    connection: Uuid::from_u128(4),
                    account_revision: 6,
                },
                "create",
                json!({"x":1,"nested":{"key":"private-value","y":2}}),
            )?;
            assert!(guards_for(&tx, &other_account)?.is_empty());
            tx.commit()?;
            Ok(effect)
        })
        .await
        .unwrap();
    drop(store);
    let store = Store::open(file.path()).unwrap();
    store
        .with_connection(move |db| {
            let tx = db.transaction()?;
            assert_eq!(
                guards_for(&tx, &in_flight)?,
                [EffectGuard {
                    id: next,
                    state: GuardState::OutcomeUnknown
                }]
            );
            assert!(!reserve_guard(&tx, replacement, &in_flight, &[initial])?);
            assert!(reserve_guard(&tx, replacement, &in_flight, &[next])?);
            assert!(clear_guard(&tx, replacement)?);
            assert!(guards_for(&tx, &in_flight)?.is_empty());
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_retired_device_operation_cannot_be_recovered_or_dispatched() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let run = Uuid::new_v4();
    let scope = EffectScope::Desktop {
        device: Uuid::new_v4(),
    };
    store
        .with_connection(move |db| {
            let tx = db.transaction()?;
            let mut effect = effect_key(&tx, scope, "write", json!({"path":"report"}))?;
            effect.operation = "retired_write".into();
            record_effect_receipt(
                &tx,
                bot,
                ReceiptOwner::ScheduledRun(run),
                &EffectReceipt {
                    effect,
                    completed_at: 1,
                },
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    drop(store);
    let store = Store::open(file.path()).unwrap();
    assert!(store.prepare_scheduled_action_retry(bot, run).is_err());
    assert!(
        store
            .prepare_effect(bot, None, scope, "retired_write".into(), json!({}))
            .await
            .is_err()
    );
    assert!(
        store
            .prepare_scheduled_action_retry(bot, Uuid::new_v4())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn receipts_are_bounded_and_carry_over_to_the_replacement_run() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    store
        .with_connection(move |db| {
            let tx = db.transaction()?;
            let original = ReceiptOwner::ScheduledRun(Uuid::from_u128(1));
            let replacement = ReceiptOwner::ScheduledRun(Uuid::from_u128(2));
            let turn = ReceiptOwner::Turn(Uuid::from_u128(1));
            for sequence in 0..MAX_EFFECT_RECEIPTS {
                let effect = effect_key(
                    &tx,
                    EffectScope::Daemon,
                    "write",
                    json!({"sequence": sequence}),
                )?;
                let receipt = EffectReceipt {
                    effect,
                    completed_at: sequence as i64,
                };
                record_effect_receipt(&tx, bot, original, &receipt)?;
            }
            let overflow = EffectReceipt {
                effect: effect_key(
                    &tx,
                    EffectScope::Daemon,
                    "write",
                    json!({"sequence": MAX_EFFECT_RECEIPTS}),
                )?,
                completed_at: MAX_EFFECT_RECEIPTS as i64,
            };
            assert!(record_effect_receipt(&tx, bot, original, &overflow).is_err());
            let receipts = effect_receipts(&tx, bot, original)?;
            assert_eq!(receipts.len(), MAX_EFFECT_RECEIPTS);
            record_effect_receipt(&tx, bot, original, &receipts[0])?;
            transfer_effect_receipts(&tx, bot, original, replacement)?;
            assert!(effect_receipts(&tx, bot, original)?.is_empty());
            assert!(effect_receipts(&tx, bot, turn)?.is_empty());
            assert_eq!(effect_receipts(&tx, bot, replacement)?, receipts);
            clear_effect_receipts(&tx, bot, replacement)?;
            assert!(effect_receipts(&tx, bot, replacement)?.is_empty());
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn failed_one_time_runs_survive_plan_deletion_and_dismissal_is_bot_and_run_scoped() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let other = store.create_bot("Other".into()).await.unwrap().id;
    let deadline = (Utc::now() + Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let args = serde_json::from_value(json!({
        "action":"create", "name":"One-time check", "instructions":"Check the report",
        "timeZone":"Etc/UTC", "localTime": deadline,
    }))
    .unwrap();
    store.manage_scheduled(bot, args, None).await.unwrap();
    let plan = store
        .scheduled_plans(Some(bot))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let run = store
        .start_scheduled(bot, plan.id, plan.next_occurrence.unwrap(), History::Live)
        .await
        .unwrap()
        .run
        .unwrap();
    let outcome = store
        .finish_scheduled(run.id, Report::InvalidFindings, None)
        .await
        .unwrap()
        .unwrap();
    assert!(outcome.published.is_none());
    assert!(store.scheduled_plans(Some(bot)).await.unwrap().is_empty());
    let failure = store
        .scheduled_run_failures(bot)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!((failure.task, failure.run), (plan.id, run.id));
    assert!(failure.deleted_one_time_plan);
    assert!(
        !store
            .dismiss_scheduled_run_failure(other, run.id)
            .await
            .unwrap()
    );
    store
        .with_connection(move |db| {
            let tx = db.transaction()?;
            let mut failure = failure;
            let failed_at = failure.failed_at.expect("new failures have a timestamp");
            failure.failed_at = Some(failed_at + 1);
            record_scheduled_failure(&tx, other, &failure)?;
            for id in 1..=11_u64 {
                failure.run = Uuid::from_u128(u128::from(id));
                failure.failed_at = Some(failed_at + i64::try_from(id)? + 1);
                record_scheduled_failure(&tx, bot, &failure)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    let newest = store.scheduled_run_failures(bot).await.unwrap();
    assert_eq!(newest.len(), 10);
    assert_eq!(newest[0].run, Uuid::from_u128(11));
    assert_eq!(newest[9].run, Uuid::from_u128(2));
    assert!(
        store
            .dismiss_scheduled_run_failure(bot, newest[9].run)
            .await
            .unwrap()
    );
    assert!(
        !store
            .dismiss_scheduled_run_failure(bot, newest[9].run)
            .await
            .unwrap()
    );
    assert_eq!(store.scheduled_run_failures(bot).await.unwrap().len(), 9);
    assert_eq!(store.scheduled_run_failures(other).await.unwrap().len(), 1);
}

#[tokio::test]
async fn scheduled_action_retry_and_restart_both_require_confirmation_for_a_completed_write() {
    use super::dispatch::Settlement;
    use crate::store::notifications::{Kind, LiveEvent};
    use crate::store::scheduled_tasks::Stage;
    use metheus_protocol::NotificationDestination;

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let deadline = (Utc::now() + Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let args = serde_json::from_value(json!({
        "action":"create", "name":"One-time update", "instructions":"Update reports",
        "timeZone":"Etc/UTC", "localTime": deadline,
    }))
    .unwrap();
    store.manage_scheduled(bot, args, None).await.unwrap();
    let plan = store
        .scheduled_plans(Some(bot))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let run = store
        .start_scheduled(bot, plan.id, plan.next_occurrence.unwrap(), History::Live)
        .await
        .unwrap()
        .run
        .unwrap();
    let prepare = |store: &Store, run| {
        // The operation identity and arguments must match the settled dispatch.
        let store = store.clone();
        async move {
            store
                .prepare_workspace_write(
                    bot,
                    Some(ReceiptOwner::ScheduledRun(run)),
                    &write("report"),
                )
                .await
                .unwrap()
        }
    };
    prepare(&store, run.id)
        .await
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap()
        .settle(Settlement::Completed)
        .await
        .unwrap();
    assert!(!prepare(&store, run.id).await.requires_confirmation());
    assert_eq!(
        store.prepare_scheduled_action_retry(bot, run.id).unwrap(),
        ["write (Agent Daemon)"]
    );
    assert!(prepare(&store, run.id).await.requires_confirmation());
    drop(store);

    let store = Store::open(file.path()).unwrap();
    let mut runs = store.recover_scheduled().await.unwrap();
    assert_eq!(runs.len(), 1);
    let rerun = runs.pop().unwrap();
    assert_ne!(run.id, rerun.id);
    let Stage::Action(action) = rerun.stage else {
        panic!("expected an Action rerun")
    };
    assert_eq!(action.completed_effects, ["write (Agent Daemon)"]);
    assert!(prepare(&store, rerun.id).await.requires_confirmation());
    assert!(!prepare(&store, run.id).await.requires_confirmation());
    drop(store);

    let store = Store::open(file.path()).unwrap();
    let before = store.live_event_boundary().await.unwrap();
    assert!(store.recover_scheduled().await.unwrap().is_empty());
    assert!(store.scheduled_plans(Some(bot)).await.unwrap().is_empty());
    let retained = store.scheduled_run_failures(bot).await.unwrap();
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].run, rerun.id);
    assert_eq!(
        retained[0].problem.problem,
        ProblemKind::Daemon(Problem::ScheduledRunInterrupted)
    );
    let events = store.live_events_after(before).await.unwrap();
    let [LiveEvent::Notification(notification)] = events.as_slice() else {
        panic!("expected one Device Notification")
    };
    assert_eq!(notification.bot, bot);
    assert_eq!(notification.kind, Kind::ActionableFailure);
    assert_eq!(
        notification.destination,
        NotificationDestination::ScheduledTasks
    );
}

#[tokio::test]
async fn scheduled_receipts_clear_on_both_terminal_outcomes() {
    use super::dispatch::Settlement;

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    for success in [true, false] {
        let deadline = (Utc::now() + Duration::hours(1))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let args = serde_json::from_value(json!({
            "action":"create", "name":"One-time update", "instructions":"Update reports",
            "timeZone":"Etc/UTC", "localTime": deadline,
        }))
        .unwrap();
        store.manage_scheduled(bot, args, None).await.unwrap();
        let plan = store
            .scheduled_plans(Some(bot))
            .await
            .unwrap()
            .pop()
            .unwrap();
        let run = store
            .start_scheduled(bot, plan.id, plan.next_occurrence.unwrap(), History::Live)
            .await
            .unwrap()
            .run
            .unwrap();
        let owner = ReceiptOwner::ScheduledRun(run.id);
        let prepare = async |path| {
            store
                .prepare_workspace_write(bot, Some(owner), &write(path))
                .await
        };
        let completed = prepare("report")
            .await
            .unwrap()
            .reserve(&store, |_| Ok(true))
            .await
            .unwrap();
        completed.settle(Settlement::Completed).await.unwrap();
        let late = prepare("second-report")
            .await
            .unwrap()
            .reserve(&store, |_| Ok(true))
            .await
            .unwrap();
        store
            .with_connection(move |db| {
                assert_eq!(effect_receipts(db, bot, owner)?.len(), 1);
                Ok(())
            })
            .await
            .unwrap();

        let report = if success {
            Report::Completed("Updated.".into())
        } else {
            Report::InvalidFindings
        };
        store.finish_scheduled(run.id, report, None).await.unwrap();
        store
            .with_connection(move |db| {
                assert!(effect_receipts(db, bot, owner)?.is_empty());
                Ok(())
            })
            .await
            .unwrap();
        late.settle(Settlement::Completed).await.unwrap();
        store
            .with_connection(move |db| {
                assert!(effect_receipts(db, bot, owner)?.is_empty());
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn dispatch_distinguishes_running_and_unknown_and_records_only_clean_effects() {
    use super::dispatch::{DispatchError, Settlement};

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let turn = Uuid::new_v4();
    let owner = ReceiptOwner::Turn(turn);
    let report = write("/workspace/report");
    let prepare = || store.prepare_workspace_write(bot, Some(owner), &report);
    let permit = prepare().await.unwrap();
    let raced = prepare().await.unwrap();
    let original = permit.reserve(&store, |_| Ok(true)).await.unwrap();
    assert!(matches!(
        prepare().await.unwrap_err(),
        DispatchError::AlreadyRunning
    ));
    assert!(matches!(
        raced.reserve(&store, |_| Ok(true)).await.err(),
        Some(DispatchError::AlreadyRunning)
    ));
    let changed = WorkspaceWrite::new(WriteArgs {
        path: report.args().path.clone(),
        content: "sample private payload\n".into(),
    })
    .unwrap();
    for distinct in [write("/workspace/other"), changed] {
        assert!(
            !store
                .prepare_workspace_write(bot, Some(owner), &distinct)
                .await
                .unwrap()
                .requires_confirmation()
        );
    }
    // Dropping the serving future can happen between the external write and its result.
    drop(original);
    assert!(matches!(
        prepare().await.unwrap_err(),
        DispatchError::OutcomeUnknown
    ));
    let repeat = prepare().await.unwrap();
    let raced = prepare().await.unwrap();
    assert!(repeat.requires_confirmation());
    assert!(raced.requires_confirmation());
    let replacement = repeat.reserve(&store, |_| Ok(true)).await.unwrap();
    assert!(matches!(
        raced.reserve(&store, |_| Ok(true)).await.err(),
        Some(DispatchError::AlreadyRunning)
    ));
    replacement.settle(Settlement::Completed).await.unwrap();
    assert!(!prepare().await.unwrap().requires_confirmation());
    store
        .with_connection(move |db| {
            let receipts = effect_receipts(db, bot, owner)?;
            assert_eq!(receipts.len(), 1);
            assert_eq!(receipts[0].effect.operation(), "write");
            assert!(
                !serde_json::to_string(&receipts[0].effect)?.contains("sample private payload")
            );
            assert!(guards_for(db, &receipts[0].effect)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
    store
        .commit_reply(
            bot,
            turn,
            "Reports updated.".into(),
            None,
            Default::default(),
        )
        .await
        .unwrap();
    store
        .with_connection(move |db| {
            assert!(effect_receipts(db, bot, owner)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn filesystem_approval_check_runs_before_locking_the_store_for_dispatch() {
    use super::dispatch::{DispatchError, Settlement};
    use crate::approvals::{Check, Mode, Settings};

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let report = write("report");
    let prepare = || store.prepare_workspace_write(bot, None, &report);
    let check = |current| {
        let store = store.clone();
        Check::database(|_| Ok(true)).with_filesystem(move || {
            assert!(store.db.available(), "filesystem work holds the database");
            current
        })
    };

    assert!(matches!(
        prepare()
            .await
            .unwrap()
            .reserve_approved(&store, Some(0), check(false))
            .await,
        Err(DispatchError::Stale)
    ));
    store
        .save_bot_permissions(Settings::new(Mode::RunAll, vec![], vec![]))
        .await
        .unwrap();
    assert!(matches!(
        prepare()
            .await
            .unwrap()
            .reserve_approved(&store, Some(0), check(true))
            .await,
        Err(DispatchError::Stale)
    ));
    prepare()
        .await
        .unwrap()
        .reserve_approved(&store, Some(1), check(true))
        .await
        .unwrap()
        .settle(Settlement::Rejected)
        .await
        .unwrap();
}

#[tokio::test]
async fn raw_builtin_mutations_cannot_obtain_a_dispatch_permit() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    for (scope, name) in [
        (EffectScope::Daemon, "edit"),
        (EffectScope::Daemon, "write"),
        (EffectScope::Daemon, "shell"),
        (
            EffectScope::Http {
                binding_fingerprint: [0; 32],
            },
            "http_request",
        ),
    ] {
        assert!(
            store
                .prepare_effect(bot, None, scope, name.into(), json!({}))
                .await
                .is_err(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn workspace_edit_guards_distinguish_path_text_order_and_replacement_scope() {
    use super::dispatch::{DispatchError, Settlement};
    use crate::host_tools::WorkspaceEdit;
    use metheus_local_tools::{EditArgs, Replacement};

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let prepare = async |args| {
        let edit = WorkspaceEdit::new(args).unwrap();
        store.prepare_workspace_edit(bot, None, &edit).await
    };
    let batch = EditArgs {
        path: "report.txt".into(),
        edits: vec![
            Replacement {
                old_text: "one".into(),
                new_text: "first".into(),
                replace_all: false,
            },
            Replacement {
                old_text: "two".into(),
                new_text: "second".into(),
                replace_all: false,
            },
        ],
    };
    let original = prepare(batch.clone())
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap();
    assert!(matches!(
        prepare(batch.clone()).await,
        Err(DispatchError::AlreadyRunning)
    ));
    let mut different_path = batch.clone();
    different_path.path = "other.txt".into();
    let mut different_match = batch.clone();
    different_match.edits[1].old_text = "three".into();
    let mut different_text = batch.clone();
    different_text.edits[1].new_text = "third".into();
    let mut reordered = batch.clone();
    reordered.edits.reverse();
    let mut every_match = batch.clone();
    every_match.edits[1].replace_all = true;
    for distinct in [
        different_path,
        different_match,
        different_text,
        reordered,
        every_match,
    ] {
        assert!(!prepare(distinct).await.unwrap().requires_confirmation());
    }
    original.settle(Settlement::Unknown).await.unwrap();
    assert!(matches!(
        prepare(batch.clone()).await,
        Err(DispatchError::OutcomeUnknown)
    ));
    assert!(prepare(batch).await.unwrap().requires_confirmation());
}

#[tokio::test]
async fn http_receipts_keep_the_request_and_credential_bindings_private() {
    use super::dispatch::{HttpMutation, Settlement};
    use std::collections::BTreeMap;

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let owner = ReceiptOwner::Turn(Uuid::new_v4());
    let url = "https://private.example/report";
    let credentials = [format!("vault:{}", Uuid::new_v4())];
    let headers = BTreeMap::from([(
        "Authorization".into(),
        format!("Bearer {{{{secret:{}.token}}}}", credentials[0]),
    )]);
    let query = BTreeMap::from([("account".into(), "private-account".into())]);
    let request = HttpMutation {
        method: &reqwest::Method::POST,
        destination: &url::Url::parse(url).unwrap(),
        url,
        headers: &headers,
        query: &query,
        body: Some("private-payload"),
        credentials: &credentials,
    };
    store
        .prepare_http_mutation(bot, Some(owner), request)
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap()
        .settle(Settlement::Completed)
        .await
        .unwrap();
    drop(store);
    Store::open(file.path())
        .unwrap()
        .with_connection(move |db| {
            let receipts = effect_receipts(db, bot, owner)?;
            assert_eq!(receipts.len(), 1);
            let effect = &receipts[0].effect;
            assert_eq!(effect.operation(), "http_request");
            let stored = serde_json::to_string(effect)?;
            for value in [
                "private.example",
                "Authorization",
                "private-account",
                "private-payload",
                &credentials[0],
            ] {
                assert!(!stored.contains(value));
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn invalid_target_device_edits_cannot_obtain_a_reservation() {
    use metheus_protocol::operation::{EditArgs, Operation, Replacement};

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let device = Uuid::new_v4();
    let replacement = |old: &str, new: &str| Replacement {
        old_text: old.into(),
        new_text: new.into(),
        replace_all: false,
    };
    for edits in [
        vec![],
        vec![replacement("", "note")],
        vec![replacement("old", "new"), replacement("a\r\n", "a\n")],
    ] {
        let args = EditArgs {
            path: "Documents/report.txt".into(),
            edits,
        };
        let result = store
            .prepare_desktop_effect(bot, None, device, &Operation::Edit(args.clone()), &[])
            .await;
        assert_eq!(result.unwrap_err().code(), "invalid_arguments");
        store
            .with_connection(move |db| {
                let key = effect_key(
                    db,
                    EffectScope::Desktop { device },
                    "edit",
                    serde_json::json!(args),
                )?;
                assert!(guards_for(db, &key)?.is_empty());
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn target_device_shell_guards_isolate_device_and_ordered_field_bindings() {
    use super::dispatch::{DispatchError, Settlement};
    use crate::credential_attachments::Attachment;
    use metheus_protocol::operation::{Operation, ShellArgs};

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let device = Uuid::new_v4();
    let operation = Operation::Shell(ShellArgs {
        command: "update-report".into(),
        cwd: Some("Documents".into()),
        timeout_secs: Some(30),
    });
    let handle = format!("vault:{}", Uuid::new_v4());
    let fields = ["token", "account"].map(|field| Attachment {
        handle: handle.clone(),
        field: field.into(),
    });
    let prepare = async |device, fields: &[Attachment]| {
        store
            .prepare_desktop_effect(bot, None, device, &operation, fields)
            .await
    };
    let running = prepare(device, &fields)
        .await
        .unwrap()
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap();
    assert!(matches!(
        prepare(device, &fields).await,
        Err(DispatchError::AlreadyRunning)
    ));
    // A different spelling of the same device must not bypass a running command.
    assert!(matches!(store.prepare_effect(bot, None, EffectScope::Desktop { device }, "shell".into(),
        serde_json::json!({"target":"this computer", "command":"update-report", "cwd":"Documents", "timeout_secs":30, "credentials":fields})
    ).await, Err(DispatchError::AlreadyRunning)));
    let mut reversed = fields.clone();
    reversed.reverse();
    for (target, credentials) in [
        (Uuid::new_v4(), fields.as_slice()),
        (device, &reversed),
        (device, &[]),
    ] {
        assert!(
            !prepare(target, credentials)
                .await
                .unwrap()
                .unwrap()
                .requires_confirmation()
        );
    }
    running.settle(Settlement::Unknown).await.unwrap();
    assert!(matches!(
        prepare(device, &fields).await,
        Err(DispatchError::OutcomeUnknown)
    ));
}

#[tokio::test]
async fn equivalent_shell_arguments_share_in_flight_and_unknown_guards_across_restart() {
    use super::dispatch::{DispatchError, Settlement};
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let original = store
        .prepare_workspace_shell(bot, None, &shell(Some("."), None), &[])
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap();
    for cwd in [None, Some(""), Some("./")] {
        assert!(matches!(
            store
                .prepare_workspace_shell(bot, None, &shell(cwd, None), &[])
                .await,
            Err(DispatchError::AlreadyRunning)
        ));
    }
    for distinct in [
        shell(Some("elsewhere"), None),
        shell(None, Some(1)),
        WorkspaceShell::new(ShellArgs::new("other")).unwrap(),
    ] {
        assert!(
            !store
                .prepare_workspace_shell(bot, None, &distinct, &[])
                .await
                .unwrap()
                .requires_confirmation()
        );
    }
    // Keep the original reservation idle through recovery. Dropping it earlier
    // would schedule a competing cancellation write from the old Store.
    let restarted = Store::open(file.path()).unwrap();
    let command = shell(None, None);
    let prepare = || restarted.prepare_workspace_shell(bot, None, &command, &[]);
    assert!(matches!(
        prepare().await,
        Err(DispatchError::OutcomeUnknown)
    ));
    let repeat = prepare().await.unwrap();
    assert!(repeat.requires_confirmation());
    repeat
        .reserve(&restarted, |_| Ok(true))
        .await
        .unwrap()
        .settle(Settlement::Rejected)
        .await
        .unwrap();
    assert!(matches!(
        prepare().await,
        Err(DispatchError::OutcomeUnknown)
    ));
    drop(restarted);

    let store = Store::open(file.path()).unwrap();
    let prepare = || store.prepare_workspace_shell(bot, None, &command, &[]);
    assert!(matches!(
        prepare().await,
        Err(DispatchError::OutcomeUnknown)
    ));
    assert!(prepare().await.unwrap().requires_confirmation());
    drop(original);
}

#[tokio::test]
async fn a_repeat_requires_an_explicit_decision_and_rechecks_credential_revision_at_dispatch() {
    use super::dispatch::{DispatchError, Settlement};
    use crate::approvals::{self, Decision, Event, Mode, Proposal, ReviewArguments, Settings};
    use crate::store::vault::{SavedRevisions, VaultStore};

    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    store
        .save_bot_permissions(Settings::new(
            Mode::RunAll,
            vec![],
            vec!["Allow all writes".into()],
        ))
        .await
        .unwrap();
    let vault = store.vault();
    let saved = serde_json::to_value(vault.create(serde_json::from_value(json!({
        "kind":"custom", "name":"Sample", "fields":[{"name":"token","value":"fixture-secret"}],
    })).unwrap()).await.unwrap()).unwrap();
    let handle = saved["handle"].as_str().unwrap();
    let revision = saved["revision"].as_i64().unwrap();
    let command = shell(None, None);
    let prepare = || store.prepare_workspace_shell(bot, None, &command, &[]);
    prepare()
        .await
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap()
        .settle(Settlement::Unknown)
        .await
        .unwrap();
    assert!(matches!(
        prepare().await.unwrap_err(),
        DispatchError::OutcomeUnknown
    ));

    for decision in [Decision::Deny, Decision::Approve] {
        let repeat = prepare().await.unwrap();
        assert!(repeat.requires_confirmation());
        let mut events = store.watch_events();
        let check: approvals::Check = {
            let revisions = SavedRevisions::from([(handle.to_owned(), revision)]);
            approvals::Check::database(move |db| {
                VaultStore::saved_revisions_current(db, &revisions)
            })
        };
        let pending = {
            let store = store.clone();
            let check = check.clone();
            tokio::spawn(async move {
                approvals::authorize_repeat(
                    &store,
                    Proposal {
                        display: None,
                        bot,
                        source: None,
                        target: "Agent Daemon".into(),
                        tool: "shell".into(),
                        operation: "Update report".into(),
                        arguments: ReviewArguments::WorkspaceShell(shell(None, None)),
                    },
                    check,
                )
                .await
                .unwrap()
            })
        };
        events.changed().await.unwrap();
        let event = store
            .with_connection(|db| {
                let data: String =
                    db.query_row("SELECT event FROM pending_bot_approvals", [], |row| {
                        row.get(0)
                    })?;
                Ok(serde_json::from_str::<Event>(&data)?)
            })
            .await
            .unwrap();
        assert_eq!(
            event.outcome_unknown,
            Some(crate::approvals::OutcomeUnknown)
        );
        assert!(
            store
                .resolve_approval(bot, event.id, decision, None)
                .await
                .unwrap()
        );
        let authorization = pending.await.unwrap();
        match decision {
            Decision::Deny => assert!(authorization.is_none()),
            Decision::Approve => {
                let Some(approvals::Authorization::Once(revision)) = authorization else {
                    panic!("an explicit decision must produce a single-use approval");
                };
                vault.update(handle.to_owned(), serde_json::from_value(json!({
                    "revision": saved["revision"], "fields":[{"name":"token","value":"rotated-fixture"}],
                })).unwrap()).await.unwrap();
                assert!(matches!(
                    repeat.reserve_approved(&store, Some(revision), check).await,
                    Err(DispatchError::Stale)
                ));
            }
        }
    }
    assert!(prepare().await.unwrap().requires_confirmation());
}
