use chrono::{Duration, Utc};
use metheus_daemon_instance::{DaemonHome, LockedDaemonHome};
use metheus_protocol::Problem;
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{History, Store};
use super::{ActionRun, Plan, Report, Run, Stage};
use crate::activity_problems;
use crate::instance::Instance;
use crate::precheck::Finding;

const INITIAL: &str = "559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd";
const CHANGED: &str = "df7e70e5021544f4834bbee64a9e3789febc4be81470df629cad6ddb03320a5c";

struct Fixture {
    store: Store,
    bot: Uuid,
    home: LockedDaemonHome,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut home = DaemonHome::at(directory.path()).unwrap().lock().unwrap();
        let instance = Instance::initialize(&mut home).unwrap();
        let store = Store::open(&instance.database).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        Self {
            store,
            bot,
            home,
            _directory: directory,
        }
    }

    async fn plan(&self, timing: Value, precheck: Value) -> Plan {
        let mut args = json!({
            "action": "create",
            "name": "Release check",
            "instructions": "Decide what to do about the release.",
            "timeZone": "Etc/UTC",
            "precheck": precheck,
        });
        args.as_object_mut()
            .unwrap()
            .extend(timing.as_object().unwrap().clone());
        let (response, _) = self
            .store
            .manage_scheduled(self.bot, serde_json::from_value(args).unwrap(), None)
            .await
            .unwrap();
        let id = response["plan"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("task creation failed: {response}"));
        self.plans()
            .await
            .into_iter()
            .find(|plan| plan.id.to_string() == id)
            .unwrap()
    }

    async fn plans(&self) -> Vec<Plan> {
        self.store.scheduled_plans(Some(self.bot)).await.unwrap()
    }

    async fn start(&self, plan: &Plan) -> Run {
        self.store
            .start_scheduled(
                self.bot,
                plan.id,
                plan.next_occurrence.unwrap(),
                History::Restore,
            )
            .await
            .unwrap()
            .run
            .expect("the time Trigger should admit a Run")
    }

    async fn start_legacy_detached_precheck(&self, plan: &Plan) -> Run {
        let run = self.start(plan).await;
        // A v3 one-time retry could have a Precheck Run with its plan already deleted.
        let task = plan.id;
        self.store
            .with_connection(move |db| {
                db.execute(
                    "DELETE FROM scheduled_tasks WHERE id = ?1",
                    [task.as_bytes()],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        run
    }

    async fn settle_precheck_report(&self, run: Uuid) {
        self.store
            .finish_scheduled(run, Report::Completed("The release check failed.".into()))
            .await
            .unwrap()
            .expect("settle the failure report");
    }

    async fn messages(&self) -> Vec<String> {
        self.store
            .conversation(self.bot)
            .await
            .unwrap()
            .unwrap()
            .messages
            .into_iter()
            .map(|message| message.text)
            .collect()
    }

    fn restart(&mut self) {
        let instance = Instance::initialize(&mut self.home).unwrap();
        self.store = Store::open(&instance.database).unwrap();
    }
}

fn once() -> Value {
    let local = (Utc::now() + Duration::hours(1))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    json!({"localTime": local})
}

fn recurring() -> Value {
    json!({"recurrence": {"kind":"interval", "seconds": 3600}})
}

fn file_check() -> Value {
    json!({"kind":"file_sha256", "path":"version.txt", "expectedSha256": INITIAL})
}

fn version_script() -> Value {
    json!({
        "kind": "script",
        "inputs": [
            {"path": "release.json", "format": "json"},
            {"path": "channel.txt", "format": "text"},
        ],
        "expression": json!({
            "op": "if",
            "condition": {
                "op": "eq",
                "left": {"op": "trim", "value": {"op": "input", "source": 1}},
                "right": {"op": "literal", "value": "stable"},
            },
            "then": {"op": "object", "fields": {
                "version": {"op": "input", "source": 0, "pointer": "/version"},
                "channel": {"op": "literal", "value": "stable"},
            }},
            "otherwise": {"op": "literal", "value": null},
        }).to_string(),
        "expectedJson": r#"{ "version": "1.0", "channel": "stable" }"#,
    })
}

#[test]
fn scheduling_tool_schema_exposes_script_and_legacy_prechecks() {
    let schema = rig_core::tool::args_schema::<super::Arguments>();
    let variants = schema["properties"]["precheck"]["oneOf"]
        .as_array()
        .unwrap();
    let fields = |kind| {
        &variants
            .iter()
            .find(|variant| variant["properties"]["kind"]["const"] == kind)
            .unwrap()["properties"]
    };
    assert_eq!(fields("script")["expression"]["type"], "string");
    assert_eq!(
        fields("script")["inputs"]["items"]["properties"]["path"]["type"],
        "string"
    );
    assert_eq!(fields("file_sha256")["expectedSha256"]["type"], "string");
}

#[tokio::test]
async fn script_tracks_selected_fields_and_passes_structured_changes_to_action() {
    let fixture = Fixture::new().await;
    let plan = fixture.plan(recurring(), version_script()).await;
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().canonicalize().unwrap();
    std::fs::write(path.join("channel.txt"), "stable\n").unwrap();
    let release = path.join("release.json");
    let mut next = plan;
    for (version, metadata) in [("1.0", "original"), ("1.0", "edited"), ("1.1", "edited")] {
        std::fs::write(
            &release,
            json!({"version": version, "metadata": metadata}).to_string(),
        )
        .unwrap();
        let run = fixture.start(&next).await;
        let Stage::Precheck(check) = run.stage else {
            panic!("expected the scheduled script");
        };
        let observation = check
            .observe(
                &fixture.store,
                fixture.bot,
                run.task.execution(run.id),
                Some(path.clone()),
            )
            .await;
        assert!(observation.is_ok(), "{observation:?}");
        let completed = fixture
            .store
            .complete_precheck(run.id, observation, History::Live)
            .await
            .unwrap()
            .unwrap();
        if version == "1.0" {
            assert!(completed.action.is_none());
            assert!(fixture.messages().await.is_empty());
            next = fixture.plans().await.pop().unwrap();
            continue;
        }
        let action = completed.action.unwrap();
        assert_eq!(action.id, run.id);
        let Stage::Action(action) = action.stage else {
            panic!("expected Action with the changed version");
        };
        assert_eq!(
            serde_json::to_value(action.finding).unwrap(),
            json!({
                "kind": "script",
                "paths": ["release.json", "channel.txt"],
                "previous": {"version": "1.0", "channel": "stable"},
                "current": {"version": "1.1", "channel": "stable"},
            })
        );
    }
}

#[tokio::test]
async fn time_trigger_admits_a_precheck_without_a_provider() {
    let fixture = Fixture::new().await;
    let plan = fixture.plan(once(), file_check()).await;
    let run = fixture.start(&plan).await;
    assert!(matches!(run.stage, Stage::Precheck(_)));
    let duplicate = fixture
        .store
        .start_scheduled(
            fixture.bot,
            plan.id,
            plan.next_occurrence.unwrap(),
            History::Restore,
        )
        .await
        .unwrap();
    assert!(duplicate.run.is_none());
    assert!(fixture.plans().await[0].running);

    let unchanged = fixture
        .store
        .complete_precheck(run.id, Ok(INITIAL.to_owned()), History::Restore)
        .await
        .unwrap()
        .unwrap();
    assert!(unchanged.action.is_none());
    assert!(fixture.plans().await.is_empty());
    assert!(fixture.messages().await.is_empty());
}

#[tokio::test]
async fn a_change_enters_action_in_the_same_run_and_the_next_identical_read_is_quiet() {
    let fixture = Fixture::new().await;
    let plan = fixture.plan(recurring(), file_check()).await;
    let run = fixture.start(&plan).await;
    let next = fixture.plans().await.pop().unwrap();
    let overlap = fixture
        .store
        .start_scheduled(
            fixture.bot,
            next.id,
            next.next_occurrence.unwrap(),
            History::Restore,
        )
        .await
        .unwrap();
    assert!(overlap.run.is_none());
    assert!(overlap.next > next.next_occurrence);
    assert!(
        fixture
            .store
            .finish_scheduled(run.id, Report::Completed("Unexpected report".into()))
            .await
            .unwrap()
            .is_none()
    );

    let action = fixture
        .store
        .complete_precheck(run.id, Ok(CHANGED.to_owned()), History::Restore)
        .await
        .unwrap()
        .unwrap()
        .action
        .unwrap();
    assert_eq!(action.id, run.id);
    assert!(fixture.store.precheck_action_is_active(run.id).unwrap());
    assert!(fixture.plans().await[0].running);
    assert_eq!(
        action.task.instructions,
        "Decide what to do about the release."
    );
    assert_finding(action.stage);
    assert!(
        fixture
            .store
            .complete_precheck(run.id, Ok(CHANGED.to_owned()), History::Live)
            .await
            .unwrap()
            .is_none()
    );
    assert!(fixture.messages().await.is_empty());
    let finished = fixture
        .store
        .finish_scheduled(run.id, Report::Completed("A release is available.".into()))
        .await
        .unwrap()
        .unwrap();
    let second = finished.release.run.unwrap();
    assert_ne!(second.id, run.id);
    assert!(matches!(second.stage, Stage::Precheck(_)));
    let unchanged = fixture
        .store
        .complete_precheck(second.id, Ok(CHANGED.to_owned()), History::Live)
        .await
        .unwrap()
        .unwrap();
    assert!(unchanged.action.is_none());
    assert!(unchanged.release.run.is_none());
    assert_eq!(fixture.messages().await, ["A release is available."]);
}

#[tokio::test]
async fn an_interrupted_one_time_action_reuses_its_precheck_finding() {
    let mut fixture = Fixture::new().await;
    let plan = fixture.plan(once(), file_check()).await;
    let run = fixture.start(&plan).await;
    let action = fixture
        .store
        .complete_precheck(run.id, Ok(CHANGED.to_owned()), History::Live)
        .await
        .unwrap()
        .unwrap()
        .action
        .unwrap();
    assert_finding(action.stage);

    fixture.restart();
    let mut runs = fixture.store.recover_scheduled().await.unwrap();
    assert_eq!(runs.len(), 1);
    let rerun = runs.pop().unwrap();
    assert_ne!(rerun.id, run.id);
    assert!(fixture.plans().await[0].running);
    assert!(fixture.messages().await.is_empty());
    assert!(
        rerun
            .task
            .instructions
            .contains("rerun after an Agent Daemon restart")
    );
    assert!(rerun.task.instructions.contains("partly completed"));
    assert!(fixture.store.precheck_action_is_active(rerun.id).unwrap());
    assert_finding(rerun.stage);
    fixture
        .store
        .finish_scheduled(rerun.id, Report::Completed("The release changed.".into()))
        .await
        .unwrap()
        .unwrap();
    assert!(fixture.plans().await.is_empty());
}

#[tokio::test]
async fn action_recovery_keeps_the_observation_when_the_precheck_was_edited() {
    let mut fixture = Fixture::new().await;
    let plan = fixture.plan(recurring(), file_check()).await;
    let run = fixture.start(&plan).await;
    let completed = fixture
        .store
        .complete_precheck(run.id, Ok(CHANGED.to_owned()), History::Live)
        .await
        .unwrap()
        .unwrap();
    assert_finding(completed.action.unwrap().stage);
    super::tests::manage(
        &fixture.store,
        fixture.bot,
        json!({"action":"edit", "id":plan.id, "clearPrecheck":true}),
    )
    .await;

    fixture.restart();
    let mut runs = fixture.store.recover_scheduled().await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_finding(runs.pop().unwrap().stage);
}

#[tokio::test]
async fn a_task_without_a_precheck_enters_action_at_admission() {
    let fixture = Fixture::new().await;
    let plan = fixture.plan(once(), Value::Null).await;
    let run = fixture.start(&plan).await;
    let Stage::Action(action) = run.stage else {
        panic!("expected direct Action")
    };
    assert!(action.finding.is_none());
}

#[tokio::test]
async fn stopping_disabling_or_deleting_precheck_discards_late_observations() {
    let fixture = Fixture::new().await;
    for (control, trigger) in [
        ("stop", recurring()),
        ("stop", once()),
        ("disable", recurring()),
        ("delete", recurring()),
    ] {
        let plan = fixture.plan(trigger, file_check()).await;
        let run = fixture.start(&plan).await;
        match control {
            "stop" => assert!(
                fixture
                    .store
                    .stop_scheduled_run(fixture.bot, run.id)
                    .await
                    .unwrap()
                    .is_some()
            ),
            "disable" => assert!(
                fixture
                    .store
                    .toggle_scheduled(fixture.bot, plan.id, false)
                    .await
                    .unwrap()
                    .is_some()
            ),
            "delete" => assert!(
                fixture
                    .store
                    .delete_scheduled(fixture.bot, plan.id)
                    .await
                    .unwrap()
                    .is_some()
            ),
            _ => unreachable!(),
        }
        assert!(
            fixture
                .store
                .complete_precheck(run.id, Ok(CHANGED.to_owned()), History::Restore)
                .await
                .unwrap()
                .is_none(),
            "late finding after {control}"
        );
        assert!(
            fixture
                .store
                .complete_precheck(
                    run.id,
                    Err(activity_problems::problem(
                        Problem::PrecheckReadFailed,
                        "The check failed."
                    )),
                    History::Restore
                )
                .await
                .unwrap()
                .is_none(),
            "late failure after {control}"
        );
        assert!(
            fixture
                .store
                .finish_scheduled(run.id, Report::Completed("Late report".into()))
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(fixture.messages().await.is_empty());
    assert!(fixture.plans().await.iter().all(|plan| !plan.running));
    let snapshot = fixture
        .store
        .conversation_snapshot(fixture.bot)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(snapshot).unwrap()["items"],
        serde_json::json!([])
    );
}

#[tokio::test]
async fn cancellation_revokes_action_eligibility_before_rig_dispatch() {
    let fixture = Fixture::new().await;
    let plan = fixture.plan(once(), file_check()).await;
    let run = fixture.start(&plan).await;
    let finding = fixture
        .store
        .complete_precheck(run.id, Ok(CHANGED.to_owned()), History::Live)
        .await
        .unwrap()
        .unwrap();
    assert!(finding.action.is_some());
    assert!(fixture.store.precheck_action_is_active(run.id).unwrap());
    assert!(
        fixture
            .store
            .delete_scheduled(fixture.bot, plan.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(!fixture.store.precheck_action_is_active(run.id).unwrap());
    assert!(
        fixture
            .store
            .finish_scheduled(run.id, Report::Completed("Late report".into()))
            .await
            .unwrap()
            .is_none()
    );
    assert!(fixture.messages().await.is_empty());
}

#[tokio::test]
async fn a_second_restart_retains_the_interrupted_run_without_timeline_activity() {
    let mut fixture = Fixture::new().await;
    let plan = fixture.plan(recurring(), file_check()).await;
    let first = fixture.start(&plan).await;

    fixture.restart();
    let [rerun]: [Run; 1] = fixture
        .store
        .recover_scheduled()
        .await
        .unwrap()
        .try_into()
        .unwrap_or_else(|_| panic!("expected one automatic rerun"));
    assert_ne!(rerun.id, first.id);
    assert!(matches!(rerun.stage, Stage::Precheck(_)));
    fixture.restart();
    assert!(fixture.store.recover_scheduled().await.unwrap().is_empty());
    let failures = fixture
        .store
        .scheduled_run_failures(fixture.bot)
        .await
        .unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!((failures[0].task, failures[0].run), (plan.id, rerun.id));
    assert_eq!(
        failures[0].problem.problem,
        metheus_protocol::ProblemKind::Daemon(Problem::ScheduledRunInterrupted)
    );
    let snapshot = fixture
        .store
        .conversation_snapshot(fixture.bot)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(snapshot).unwrap()["items"],
        serde_json::json!([])
    );
    assert!(fixture.messages().await.is_empty());
}

#[tokio::test]
async fn a_legacy_detached_precheck_is_retained_as_interrupted_on_restart() {
    let mut fixture = Fixture::new().await;
    let plan = fixture.plan(once(), file_check()).await;
    let run = fixture.start_legacy_detached_precheck(&plan).await;
    assert!(fixture.plans().await.is_empty());

    fixture.restart();
    assert!(fixture.store.recover_scheduled().await.unwrap().is_empty());
    assert!(!fixture.store.precheck_is_active(run.id).unwrap());
    let failures = fixture
        .store
        .scheduled_run_failures(fixture.bot)
        .await
        .unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!((failures[0].task, failures[0].run), (plan.id, run.id));
    assert!(failures[0].deleted_one_time_plan);
    assert!(fixture.messages().await.is_empty());
}

#[tokio::test]
async fn a_detached_precheck_failure_recovers_before_action_dispatch() {
    let mut fixture = Fixture::new().await;
    let plan = fixture.plan(once(), file_check()).await;
    let run = fixture.start_legacy_detached_precheck(&plan).await;
    let mut failure = activity_problems::problem(
        Problem::PrecheckInputTooLarge { limit_kib: 1024 },
        "The Precheck file exceeds the 1 MiB limit.",
    );
    failure.output = Some("Input detail: [REDACTED]".to_owned());
    fixture
        .store
        .complete_precheck(run.id, Err(failure.clone()), History::Live)
        .await
        .unwrap()
        .unwrap();
    fixture.restart();
    let [rerun]: [Run; 1] = fixture
        .store
        .recover_scheduled()
        .await
        .unwrap()
        .try_into()
        .unwrap_or_else(|_| panic!("expected one automatic rerun"));
    let Stage::Action(action) = rerun.stage else {
        panic!("expected to recover the saved failure without another Precheck");
    };
    let Some(Finding::Failure { problem }) = action.finding else {
        panic!("expected a failure finding");
    };
    assert_eq!(problem, failure);
    fixture.settle_precheck_report(rerun.id).await;
    assert!(
        fixture
            .store
            .scheduled_run_failures(fixture.bot)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(fixture.messages().await, ["The release check failed."]);
}

#[tokio::test]
async fn a_script_with_custom_rules_uses_existing_manual_approval_without_a_model() {
    let fixture = Fixture::new().await;
    let plan = fixture.plan(once(), version_script()).await;
    let run = fixture.start(&plan).await;
    let Stage::Precheck(check) = run.stage else {
        panic!("expected a Precheck")
    };
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().canonicalize().unwrap();
    fixture.store.save_bot_permissions(serde_json::from_value(json!({
        "mode": "automatic_review", "alwaysAsk": ["Ask before reading release.json"], "allowWithoutAsking": [],
    })).unwrap()).await.unwrap();

    let store = fixture.store.clone();
    let bot = fixture.bot;
    let mut events = store.watch_events();
    let scope = run.task.execution(run.id);
    let worker = tokio::spawn(async move { check.observe(&store, bot, scope, Some(path)).await });
    let approval = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let pending = fixture
                .store
                .events_after(bot, 0)
                .await
                .unwrap()
                .into_iter()
                .find(|event| event.name == "approval");
            if let Some(event) = pending {
                break serde_json::from_str::<Value>(&event.data).unwrap();
            }
            events.changed().await.unwrap();
        }
    })
    .await
    .expect("manual approval should be published");
    assert_eq!(approval["status"], "pending");
    let operation = approval["operation"].as_str().unwrap();
    assert!(operation.contains("release.json") && operation.contains("channel.txt"));
    assert!(!worker.is_finished());
    let id = approval["id"].as_str().unwrap().parse().unwrap();
    assert!(
        fixture
            .store
            .resolve_approval(bot, id, crate::approvals::Decision::Deny, None)
            .await
            .unwrap()
    );
    assert_eq!(
        worker.await.unwrap(),
        Err(activity_problems::problem(
            Problem::PrecheckReadDenied,
            "The Precheck read was denied or its approval expired."
        ))
    );
}

fn assert_finding(stage: Stage) {
    let Stage::Action(action) = stage else {
        panic!("expected an Action")
    };
    let ActionRun { finding, model, .. } = *action;
    assert!(model.is_none(), "fixture has no provider");
    assert_eq!(
        serde_json::to_value(finding.unwrap()).unwrap(),
        json!({
            "kind":"file_sha256", "path":"version.txt", "previousSha256": INITIAL, "currentSha256": CHANGED,
        })
    );
}
