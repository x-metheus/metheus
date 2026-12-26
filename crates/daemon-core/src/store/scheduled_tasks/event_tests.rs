use serde_json::json;
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::events::{Event, EventData, EventTrigger, FileChange, Registration};
use super::tests::manage;
use super::{History, Report, Stage, Store};

struct Fixture {
    file: NamedTempFile,
    store: Store,
    bot: Uuid,
}

impl Fixture {
    async fn new() -> Self {
        let file = NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("File Bot".to_owned()).await.unwrap().id;
        Self { file, store, bot }
    }

    async fn create(&self, path: &str, precheck: Option<&str>) -> Registration {
        let created = manage(
            &self.store,
            self.bot,
            json!({
                "action": "create", "name": path, "instructions": "Report what changed.",
                "trigger": {"kind": "file_change", "path": path},
                "precheck": precheck.map(|path| json!({"kind": "file_sha256", "path": path})),
                "reportingMode": "new_findings"
            }),
        )
        .await;
        assert_eq!(
            created["plan"]["trigger"],
            json!({"kind": "file_change", "path": path})
        );
        assert!(created["plan"].get("timeZone").is_none());
        assert!(created["plan"]["nextOccurrence"].is_null());
        assert!(created["nextLocalOccurrence"].is_null());
        registration(
            &self.store,
            self.bot,
            created["plan"]["id"].as_str().unwrap().parse().unwrap(),
        )
        .await
    }
}

async fn registration(store: &Store, bot: Uuid, id: Uuid) -> Registration {
    store
        .scheduled_plans(Some(bot))
        .await
        .unwrap()
        .into_iter()
        .find(|plan| plan.id == id)
        .unwrap()
        .registration()
        .unwrap()
}

fn occurrence(registration: &Registration) -> Event {
    let EventTrigger::FileChange { path } = &registration.trigger else {
        panic!("expected a file-change Trigger");
    };
    Event {
        registration: registration.clone(),
        data: EventData::FileChange {
            path: path.clone(),
            change: FileChange::Modified,
        },
    }
}

#[tokio::test]
async fn file_events_match_the_saved_scope_and_reach_action_with_event_data() {
    let fixture = Fixture::new().await;
    let store = &fixture.store;
    let registered = fixture.create("data/release.txt", None).await;
    let mut wrong_target = occurrence(&registered);
    wrong_target.registration.bot = Uuid::new_v4();
    assert!(
        store
            .start_scheduled_event(wrong_target, History::Live)
            .await
            .unwrap()
            .is_none()
    );
    let mut wrong_path = occurrence(&registered);
    wrong_path.data = EventData::FileChange {
        path: "other.txt".to_owned(),
        change: FileChange::Modified,
    };
    assert!(
        store
            .start_scheduled_event(wrong_path, History::Live)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .start_scheduled(
                fixture.bot,
                registered.task,
                chrono::Utc::now(),
                History::Live
            )
            .await
            .unwrap()
            .run
            .is_none()
    );

    let run = store
        .start_scheduled_event(occurrence(&registered), History::Live)
        .await
        .unwrap()
        .unwrap();
    assert!(run.task.recurring);
    assert!(matches!(run.stage, Stage::Action(_)));
    assert!(
        run.task
            .instructions
            .contains(r#"{"kind":"file_change","path":"data/release.txt","change":"modified"}"#)
    );
    assert!(store.scheduled_action_is_active(run.id).unwrap());
    assert!(
        store
            .stop_scheduled_run(fixture.bot, run.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(!store.scheduled_action_is_active(run.id).unwrap());
    assert_eq!(
        registration(store, fixture.bot, registered.task).await,
        registered
    );
}

#[tokio::test]
async fn the_latest_file_change_survives_restart_as_the_only_pending_trigger() {
    for shutdown in [false, true] {
        settle_with_pending_change(shutdown).await;
    }
}

async fn settle_with_pending_change(shutdown: bool) {
    let fixture = Fixture::new().await;
    let registered = fixture.create("release.txt", None).await;
    let run = fixture
        .store
        .start_scheduled_event(occurrence(&registered), History::Live)
        .await
        .unwrap()
        .unwrap();
    for change in [FileChange::Modified, FileChange::Removed] {
        let event = Event {
            registration: registered.clone(),
            data: EventData::FileChange {
                path: "release.txt".to_owned(),
                change,
            },
        };
        assert!(
            fixture
                .store
                .start_scheduled_event(event, History::Live)
                .await
                .unwrap()
                .is_none()
        );
    }
    let Fixture { file, store, .. } = fixture;
    drop(store);

    let store = Store::open(file.path()).unwrap();
    let mut reruns = store.recover_scheduled().await.unwrap();
    assert_eq!(reruns.len(), 1);
    let rerun = reruns.pop().unwrap();
    assert!(
        rerun
            .task
            .instructions
            .ends_with(r#"{"kind":"file_change","path":"release.txt","change":"modified"}"#)
    );
    if shutdown {
        store.shutdown().request();
    }
    let release = store
        .finish_scheduled(rerun.id, Report::Completed("Modified".into()), None)
        .await
        .unwrap()
        .unwrap()
        .release;
    let (store, next) = if shutdown {
        assert!(release.run.is_none());
        drop(store);
        let store = Store::open(file.path()).unwrap();
        let mut recovered = store.recover_scheduled().await.unwrap();
        assert_eq!(recovered.len(), 1);
        (store, recovered.pop().unwrap())
    } else {
        (store, release.run.unwrap())
    };
    assert_ne!(next.id, run.id);
    assert!(
        next.task
            .instructions
            .ends_with(r#"{"kind":"file_change","path":"release.txt","change":"removed"}"#)
    );
    let finished = store
        .finish_scheduled(next.id, Report::Completed("Removed".into()), None)
        .await
        .unwrap()
        .unwrap();
    assert!(finished.release.run.is_none());
}

#[tokio::test]
async fn overlap_is_pending_during_both_stages_and_reports_use_the_plan_policy() {
    let fixture = Fixture::new().await;
    let store = &fixture.store;
    let registered = fixture.create("release.txt", Some("release.txt")).await;
    let start = || store.start_scheduled_event(occurrence(&registered), History::Live);
    let (first, second) = tokio::join!(start(), start());
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first.is_some(), second.is_some());
    let run = first.or(second).unwrap();
    assert!(matches!(run.stage, Stage::Precheck(_)));
    let version = "a".repeat(64);
    let action = store
        .complete_precheck(run.id, Ok(version.clone()), History::Live)
        .await
        .unwrap()
        .unwrap()
        .action
        .unwrap();
    assert_eq!(action.id, run.id);
    assert!(matches!(action.stage, Stage::Action(_)));
    assert!(start().await.unwrap().is_none());

    let report = Report::findings(
        r#"{"findings":[{"key":"release:v1","text":"Version 1 is out."}]}"#.into(),
    )
    .unwrap();
    let finished = store
        .finish_scheduled(run.id, report, None)
        .await
        .unwrap()
        .unwrap();
    assert!(finished.published.is_some());
    let next = finished.release.run.unwrap();
    assert_ne!(next.id, run.id);
    assert!(matches!(next.stage, Stage::Precheck(_)));
    let unchanged = store
        .complete_precheck(next.id, Ok(version), History::Live)
        .await
        .unwrap()
        .unwrap();
    assert!(unchanged.action.is_none());
    assert!(unchanged.release.run.is_none());
    assert_eq!(
        store
            .conversation(fixture.bot)
            .await
            .unwrap()
            .unwrap()
            .messages
            .len(),
        1
    );
}

#[tokio::test]
async fn usual_controls_update_the_registration_and_stop_the_active_run() {
    let fixture = Fixture::new().await;
    let (store, bot) = (&fixture.store, fixture.bot);
    let registered = fixture.create("first.txt", None).await;
    let task = registered.task;
    let controls = |request| manage(store, bot, request);
    let run = store
        .start_scheduled_event(occurrence(&registered), History::Live)
        .await
        .unwrap()
        .unwrap();
    controls(json!({"action": "edit", "id": task, "instructions": "Summarize changes."})).await;
    assert_eq!(registration(store, bot, task).await, registered);
    assert_eq!(
        controls(json!({"action": "edit", "id": task, "trigger": {
            "kind": "file_change", "path": "second.txt"
        }}))
        .await["plan"]["trigger"]["path"],
        "second.txt"
    );
    let edited = registration(store, bot, task).await;
    assert_ne!(edited, registered);
    assert!(store.scheduled_action_is_active(run.id).unwrap());
    assert!(
        store
            .start_scheduled_event(occurrence(&registered), History::Live)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        controls(json!({"action": "cancel", "id": task}))
            .await
            .get("error")
            .is_some()
    );
    assert_eq!(
        controls(json!({"action": "disable", "id": task})).await["plan"]["enabled"],
        false
    );
    assert!(
        store
            .start_scheduled_event(occurrence(&edited), History::Live)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .finish_scheduled(run.id, Report::Completed("Late".into()), None)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        controls(json!({"action": "enable", "id": task})).await["plan"]["enabled"],
        true
    );
    let enabled = registration(store, bot, task).await;
    assert_ne!(edited.revision, enabled.revision);
    assert!(
        store
            .start_scheduled_event(occurrence(&edited), History::Live)
            .await
            .unwrap()
            .is_none()
    );
    let next = store
        .start_scheduled_event(occurrence(&enabled), History::Live)
        .await
        .unwrap()
        .unwrap();
    assert!(next.task.instructions.starts_with("Summarize changes."));
    assert_eq!(
        controls(json!({"action": "delete", "id": task})).await["deleted"],
        task.to_string()
    );
    assert!(
        store
            .finish_scheduled(next.id, Report::Completed("Late".into()), None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .start_scheduled_event(occurrence(&enabled), History::Live)
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.scheduled_plans(Some(bot)).await.unwrap().is_empty());
}

#[tokio::test]
async fn restart_preserves_file_registrations_and_reruns_an_interrupted_precheck() {
    let fixture = Fixture::new().await;
    let active = fixture.create("active.txt", Some("active.txt")).await;
    let disabled = fixture.create("disabled.txt", None).await;
    fixture
        .store
        .toggle_scheduled(fixture.bot, disabled.task, false)
        .await
        .unwrap();
    let run = fixture
        .store
        .start_scheduled_event(occurrence(&active), History::Live)
        .await
        .unwrap()
        .unwrap();
    manage(
        &fixture.store,
        fixture.bot,
        json!({"action":"edit", "id":active.task, "instructions":"Summarize changes.", "permissionMode":"read_only"}),
    )
    .await;
    let Fixture { file, store, bot } = fixture;
    drop(store);

    let store = Store::open(file.path()).unwrap();
    let mut reruns = store.recover_scheduled().await.unwrap();
    assert_eq!(reruns.len(), 1);
    let rerun = reruns.pop().unwrap();
    assert_ne!(rerun.id, run.id);
    assert!(matches!(rerun.stage, Stage::Precheck(_)));
    assert!(rerun.task.instructions.starts_with("Summarize changes."));
    assert_eq!(rerun.task.permission_mode, super::PermissionMode::ReadOnly);
    let plans = store.scheduled_plans(Some(bot)).await.unwrap();
    assert!(plans.iter().all(|plan| plan.next_occurrence.is_none()));
    assert!(
        plans
            .iter()
            .all(|plan| plan.active_run.is_some() == (plan.id == active.task))
    );
    assert_eq!(
        plans
            .into_iter()
            .filter_map(|plan| plan.registration())
            .collect::<Vec<_>>()
            .as_slice(),
        std::slice::from_ref(&active)
    );
    assert!(
        store
            .conversation(bot)
            .await
            .unwrap()
            .unwrap()
            .messages
            .is_empty()
    );
    assert!(
        store
            .complete_precheck(run.id, Ok("a".repeat(64)), History::Live)
            .await
            .unwrap()
            .is_none()
    );
    let action = store
        .complete_precheck(rerun.id, Ok("a".repeat(64)), History::Live)
        .await
        .unwrap()
        .unwrap()
        .action
        .unwrap();
    assert!(
        action
            .task
            .instructions
            .contains("rerun after an Agent Daemon restart")
    );
}

#[tokio::test]
async fn replacing_an_ongoing_trigger_invalidates_the_old_source() {
    let fixture = Fixture::new().await;
    let (store, bot) = (&fixture.store, fixture.bot);
    let original = fixture.create("release.txt", None).await;
    let id = original.task;
    let edited = manage(
        store,
        bot,
        json!({
            "action": "edit", "id": id, "timeZone": "Etc/UTC",
            "recurrence": {"kind": "interval", "seconds": 3600}
        }),
    )
    .await;
    assert!(edited["plan"].get("trigger").is_none());
    assert!(
        store
            .start_scheduled_event(occurrence(&original), History::Live)
            .await
            .unwrap()
            .is_none()
    );
    let deadline = store.scheduled_plans(Some(bot)).await.unwrap()[0]
        .next_occurrence
        .unwrap();

    let edited = manage(
        store,
        bot,
        json!({
            "action": "edit", "id": id, "trigger": {"kind": "file_change", "path": "release.txt"}
        }),
    )
    .await;
    assert!(edited["plan"]["nextOccurrence"].is_null());
    assert!(
        store
            .start_scheduled(bot, id, deadline, History::Live)
            .await
            .unwrap()
            .run
            .is_none()
    );
    let current = registration(store, bot, id).await;
    assert_ne!(current.revision, original.revision);
    assert!(
        store
            .start_scheduled_event(occurrence(&current), History::Live)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn file_triggers_require_workspace_relative_paths_and_exclude_time_fields() {
    let fixture = Fixture::new().await;
    for (path, zone) in [
        ("../secret", None),
        ("/absolute", None),
        ("data.txt", Some("Etc/UTC")),
    ] {
        let result = manage(
            &fixture.store,
            fixture.bot,
            json!({
                "action": "create", "name": "Test", "instructions": "Check the file.",
                "trigger": {"kind": "file_change", "path": path}, "timeZone": zone
            }),
        )
        .await;
        assert!(result.get("error").is_some());
    }
    assert!(
        fixture
            .store
            .scheduled_plans(Some(fixture.bot))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn blocked_mcp_connection_prevents_resuming_or_admitting_persisted_resource_triggers() {
    use crate::mcp::Configuration;
    use crate::store::scheduled_tasks::events::EventTrigger;

    let fixture = Fixture::new().await;
    let Fixture { file, store, bot } = fixture;
    let config = |permission: &str| -> Configuration {
        serde_json::from_value(json!({
            "name": "Inventory",
            "description": "",
            "endpoint": "https://mcp.example/sse",
            "account": null,
            "authentication": "none",
            "permission": permission
        }))
        .unwrap()
    };
    let (entry, _) = store
        .save_mcp(None, config("automatic_review"), None)
        .await
        .unwrap()
        .unwrap();
    let connection = entry.binding.connection;
    let scope_revision = entry.retry_scope_start();
    let trigger = serde_json::to_string(&EventTrigger::McpResource {
        connection,
        uri: "https://mcp.example/item/1".into(),
        scope_revision: Some(scope_revision),
    })
    .unwrap();
    let task = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let run = Uuid::new_v4();
    let attempt = serde_json::json!({
        "trigger": { "Event": "{\"uri\":\"https://mcp.example/item/1\"}" },
        "rerun": false
    });
    store
        .with_connection(move |db| {
            db.execute(
                "INSERT INTO scheduled_tasks (
                    id, bot_id, name, instructions, time_zone, deadline,
                    enabled, active_run, active_run_input, read_only, event_trigger, event_revision
                 ) VALUES (?1, ?2, 'Watch resource', 'Inspect update.', 'Etc/UTC', 0, 1, ?3, ?4, 0, ?5, ?6)",
                rusqlite::params![
                    task.as_bytes(),
                    bot.as_bytes(),
                    run.as_bytes(),
                    attempt.to_string(),
                    trigger,
                    revision.as_bytes(),
                ],
            )?;
            db.execute(
                "INSERT INTO scheduled_pending_triggers (task_id, input) VALUES (?1, ?2)",
                rusqlite::params![task.as_bytes(), "{\"uri\":\"https://mcp.example/item/1\"}"],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    store
        .save_mcp(Some(connection), config("blocked"), None)
        .await
        .unwrap();
    drop(store);

    let store = Store::open(file.path()).unwrap();
    let reruns = store.recover_scheduled().await.unwrap();
    assert!(
        reruns.is_empty(),
        "blocked MCP connection must neither rerun the interrupted Run nor admit its pending trigger"
    );
}
