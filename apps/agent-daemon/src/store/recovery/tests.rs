use chrono::{Duration, Utc};
use serde_json::json;

use super::*;
use crate::store::History;
use crate::store::scheduled_tasks::Report;

#[tokio::test]
async fn guard_replacement_compares_confirmed_ids_and_recovers_in_flight_after_restart() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let initial = GuardId { bot, call: Uuid::from_u128(1) };
    let next = GuardId { bot, call: Uuid::from_u128(2) };
    let replacement = GuardId { bot, call: Uuid::from_u128(3) };
    let in_flight = store.with_connection(move |db| {
        let tx = db.transaction()?;
        let scope = EffectScope::Mcp { connection: Uuid::from_u128(4), account_revision: 5 };
        let effect = effect_key(&tx, scope, "create", json!({"x":1, "nested":{"key":"private-value","y":2}}))?;
        let equivalent = effect_key(&tx, scope, "create", json!({"nested":{"y":2,"key":"private-value"}, "x":1}))?;
        assert_eq!(effect, equivalent);
        assert_eq!(effect.operation(), "mcp_call");
        assert!(reserve_guard(&tx, initial, &effect, &[])?);
        assert!(!reserve_guard(&tx, next, &effect, &[initial])?);
        assert!(mark_guard_unknown(&tx, initial)?);
        assert!(!reserve_guard(&tx, next, &effect, &[])?);
        assert!(reserve_guard(&tx, next, &effect, &[initial])?);
        assert!(!clear_guard(&tx, initial)?);
        assert_eq!(guards_for(&tx, &effect)?, [EffectGuard { id: next, state: GuardState::InFlight }]);
        let other_account = effect_key(
            &tx, EffectScope::Mcp { connection: Uuid::from_u128(4), account_revision: 6 }, "create",
            json!({"x":1,"nested":{"key":"private-value","y":2}}),
        )?;
        assert!(guards_for(&tx, &other_account)?.is_empty());
        tx.commit()?;
        Ok(effect)
    }).await.unwrap();
    drop(store);
    let store = Store::open(file.path()).unwrap();
    store.with_connection(move |db| {
        let tx = db.transaction()?;
        assert_eq!(guards_for(&tx, &in_flight)?, [EffectGuard { id: next, state: GuardState::OutcomeUnknown }]);
        assert!(!reserve_guard(&tx, replacement, &in_flight, &[initial])?);
        assert!(reserve_guard(&tx, replacement, &in_flight, &[next])?);
        assert!(clear_guard(&tx, replacement)?);
        assert!(guards_for(&tx, &in_flight)?.is_empty());
        tx.commit()?;
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn receipts_are_bounded_and_carry_over_to_the_replacement_run() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    store.with_connection(move |db| {
        let tx = db.transaction()?;
        let original = ReceiptOwner::ScheduledRun(Uuid::from_u128(1));
        let replacement = ReceiptOwner::ScheduledRun(Uuid::from_u128(2));
        let turn = ReceiptOwner::Turn(Uuid::from_u128(1));
        for sequence in 0..MAX_EFFECT_RECEIPTS {
            let effect = effect_key(&tx, EffectScope::Daemon, "write", json!({"sequence": sequence}))?;
            let receipt = EffectReceipt { effect, completed_at: sequence as i64 };
            record_effect_receipt(&tx, bot, original, &receipt)?;
        }
        let overflow = EffectReceipt {
            effect: effect_key(&tx, EffectScope::Daemon, "write", json!({"sequence": MAX_EFFECT_RECEIPTS}))?,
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
    }).await.unwrap();
}

#[tokio::test]
async fn failed_one_time_runs_survive_plan_deletion_and_dismissal_is_bot_and_run_scoped() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let other = store.create_bot("Other".into()).await.unwrap().id;
    let deadline = (Utc::now() + Duration::hours(1)).format("%Y-%m-%dT%H:%M:%S").to_string();
    let args = serde_json::from_value(json!({
        "action":"create", "name":"One-time check", "instructions":"Check the report",
        "timeZone":"Etc/UTC", "localTime": deadline,
    })).unwrap();
    store.manage_scheduled(bot, args, None).await.unwrap();
    let plan = store.scheduled_plans(Some(bot)).await.unwrap().pop().unwrap();
    let run = store.start_scheduled(bot, plan.id, plan.next_occurrence.unwrap(), History::Live)
        .await.unwrap().run.unwrap();
    let outcome = store.finish_scheduled(run.id, Report::InvalidFindings)
        .await.unwrap().unwrap();
    assert!(outcome.published.is_none());
    assert!(store.scheduled_plans(Some(bot)).await.unwrap().is_empty());
    let failure = store.scheduled_run_failures(bot).await.unwrap().pop().unwrap();
    assert_eq!((failure.task, failure.run), (plan.id, run.id));
    assert!(failure.deleted_one_time_plan);
    assert!(!store.dismiss_scheduled_run_failure(other, run.id).await.unwrap());
    store.with_connection(move |db| {
        let tx = db.transaction()?;
        let mut failure = failure;
        failure.failed_at += 1;
        record_scheduled_failure(&tx, other, &failure)?;
        for id in 1..=11 {
            failure.run = Uuid::from_u128(id);
            failure.failed_at += 1;
            record_scheduled_failure(&tx, bot, &failure)?;
        }
        tx.commit()?;
        Ok(())
    }).await.unwrap();
    let newest = store.scheduled_run_failures(bot).await.unwrap();
    assert_eq!(newest.len(), 10);
    assert_eq!(newest[0].run, Uuid::from_u128(11));
    assert_eq!(newest[9].run, Uuid::from_u128(2));
    assert!(store.dismiss_scheduled_run_failure(bot, newest[9].run).await.unwrap());
    assert!(!store.dismiss_scheduled_run_failure(bot, newest[9].run).await.unwrap());
    assert_eq!(store.scheduled_run_failures(bot).await.unwrap().len(), 9);
    assert_eq!(store.scheduled_run_failures(other).await.unwrap().len(), 1);
}
EOF