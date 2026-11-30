use chrono::{Duration, Utc};
use metheus_daemon_instance::Root;
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{History, Store, ToolConfirmation};
use super::{ActionRun, Plan, Report, Run, Stage};
use crate::desktop_tools::Desktops;

const INITIAL: &str = "559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd";
const CHANGED: &str = "df7e70e5021544f4834bbee64a9e3789febc4be81470df629cad6ddb03320a5c";

struct Fixture {
    directory: tempfile::TempDir,
    store: Store,
    bot: Uuid,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = Root::resolve(Some(directory.path())).unwrap();
        root.initialize(Store::initialize).unwrap();
        let (_lock, instance) = root.start().unwrap();
        let store = Store::open(&root.database(), &instance.master_key).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        Self {
            directory,
            store,
            bot,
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
            .manage_scheduled(self.bot, serde_json::from_value(args).unwrap())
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
        let root = Root::resolve(Some(self.directory.path())).unwrap();
        let (_lock, instance) = root.start().unwrap();
        self.store = Store::open(&root.database(), &instance.master_key).unwrap();
    }

    async fn confirm(&self, offer: Uuid) -> ToolConfirmation {
        self.store
            .confirm_tool_retry(
                self.bot,
                offer,
                None,
                Desktops::new(self.store.clone()),
                History::Restore,
            )
            .await
            .unwrap()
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
    assert!(!unchanged.published);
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
            .finish_scheduled(run.id, Report::Completed("Unexpected report".to_owned()))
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
    assert!(
        fixture
            .store
            .finish_scheduled(
                run.id,
                Report::Completed("A release is available.".to_owned())
            )
            .await
            .unwrap()
            .is_some()
    );

    let next = fixture.plans().await.pop().unwrap();
    let second = fixture.start(&next).await;
    let unchanged = fixture
        .store
        .complete_precheck(second.id, Ok(CHANGED.to_owned()), History::Live)
        .await
        .unwrap()
        .unwrap();
    assert!(unchanged.action.is_none());
    assert_eq!(
        fixture.messages().await,
        ["Scheduled task **Release check**\n\nA release is available."]
    );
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
                .complete_precheck(run.id, Err("The check failed."), History::Restore)
                .await
                .unwrap()
                .is_none(),
            "late failure after {control}"
        );
        assert!(
            fixture
                .store
                .finish_scheduled(run.id, Report::Completed("Late report".to_owned()))
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(fixture.messages().await.is_empty());
    assert!(fixture.plans().await.iter().all(|plan| !plan.running));
    assert!(
        !fixture
            .store
            .events_after(fixture.bot, 0)
            .await
            .unwrap()
            .iter()
            .any(|event| event.name == "tool")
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
            .finish_scheduled(run.id, Report::Completed("Late report".to_owned()))
            .await
            .unwrap()
            .is_none()
    );
    assert!(fixture.messages().await.is_empty());
}

#[tokio::test]
async fn confirmed_retry_runs_the_original_precheck_after_one_time_removal_and_restart() {
    let mut fixture = Fixture::new().await;
    let plan = fixture.plan(once(), file_check()).await;
    let failed = fixture.start(&plan).await;
    let Stage::Precheck(first_check) = failed.stage else {
        panic!("expected the initial Precheck");
    };
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().canonicalize().unwrap();
    let observation = first_check
        .observe(&fixture.store, fixture.bot, failed.id, Some(path.clone()))
        .await;
    let reason = *observation.as_ref().unwrap_err();
    let completed = fixture
        .store
        .complete_precheck(failed.id, observation, History::Restore)
        .await
        .unwrap()
        .unwrap();
    assert!(completed.action.is_none());
    assert!(completed.published);
    assert!(fixture.plans().await.is_empty());
    assert!(fixture.messages().await[0].contains(&format!("Precheck failed: {reason}")));
    let events = fixture.store.events_after(fixture.bot, 0).await.unwrap();
    let offer: Value =
        serde_json::from_str(&events.iter().find(|e| e.name == "tool").unwrap().data).unwrap();
    assert_eq!(offer["retry"]["outcomeUnknown"], false);
    let offer = offer["id"].as_str().unwrap().parse().unwrap();

    fixture.restart();
    let ToolConfirmation::Precheck(retry) = fixture.confirm(offer).await else {
        panic!("expected confirmed Precheck retry")
    };
    assert_ne!(retry.id, failed.id);
    assert_eq!(retry.task.id, plan.id);
    let Stage::Precheck(check) = retry.stage else {
        panic!("retry skipped Precheck")
    };
    assert_eq!(check.path(), "version.txt");
    assert!(matches!(
        fixture.confirm(offer).await,
        ToolConfirmation::Unavailable
    ));
    std::fs::write(path.join("version.txt"), b"B").unwrap();
    let observation = check
        .observe(&fixture.store, fixture.bot, retry.id, Some(path))
        .await;
    let action = fixture
        .store
        .complete_precheck(retry.id, observation, History::Restore)
        .await
        .unwrap()
        .unwrap()
        .action
        .unwrap();
    assert_eq!(action.id, retry.id);
    assert_finding(action.stage);
    assert!(
        fixture
            .store
            .finish_scheduled(
                retry.id,
                Report::Completed("The release changed.".to_owned())
            )
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(fixture.messages().await.len(), 2);
    assert!(fixture.plans().await.is_empty());
}

#[tokio::test]
async fn a_precheck_with_custom_rules_uses_existing_manual_approval_without_a_model() {
    let fixture = Fixture::new().await;
    let plan = fixture.plan(once(), file_check()).await;
    let run = fixture.start(&plan).await;
    let Stage::Precheck(check) = run.stage else {
        panic!("expected a Precheck")
    };
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().canonicalize().unwrap();
    std::fs::write(path.join("version.txt"), b"B").unwrap();
    fixture.store.save_bot_permissions(serde_json::from_value(json!({
        "mode": "automatic_review", "alwaysAsk": ["Ask before reading version.txt"], "allowWithoutAsking": [],
    })).unwrap()).await.unwrap();

    let store = fixture.store.clone();
    let bot = fixture.bot;
    let mut events = store.watch_events();
    let worker = tokio::spawn(async move { check.observe(&store, bot, run.id, Some(path)).await });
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
        Err("The Precheck read was denied or its approval expired.")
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
