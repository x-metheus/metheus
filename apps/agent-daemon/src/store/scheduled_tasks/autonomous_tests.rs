use serde_json::json;

use super::*;
use crate::approvals::Source;
use crate::duties;
use crate::store::{BotUpdate, Role, ToolConfirmation, insert_message, work::Settlement};

async fn setup() -> (tempfile::NamedTempFile, Store, Uuid) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Release Bot".to_owned()).await.unwrap();
    assert!(bot.allow_autonomous_task_creation);
    assert_eq!(
        serde_json::to_value(&bot).unwrap()["allowAutonomousTaskCreation"],
        true
    );
    let settings = serde_json::from_value(json!({
        "provider": "openai", "model": "gpt-4o", "apiKey": "unit-test-provider-key",
    }))
    .unwrap();
    assert!(matches!(
        store
            .update_settings(settings, Default::default())
            .await
            .unwrap(),
        crate::settings::Update::Saved(_)
    ));
    (file, store, bot.id)
}

async fn save_duties(store: &Store, bot: Uuid, text: &str, evidence: &str) -> Result<i64> {
    let text = text.to_owned();
    let message_id = store
        .run(move |db| Ok(insert_message(&db.connection, bot, Role::User, &text)?))
        .await?;
    store
        .commit_reply(
            bot,
            Uuid::new_v4(),
            "Saved.".into(),
            Some(duties::Update {
                source: UserMessageSource { bot, message_id },
                duties: "A model-written summary of the duties.".to_owned(),
                evidence: evidence.to_owned(),
            }),
            Settlement::default(),
        )
        .await?;
    Ok(message_id)
}

fn proposal(name: &str) -> Arguments {
    serde_json::from_value(json!({
        "action": "create", "name": name, "instructions": "Check the release feed",
        "timeZone": "Etc/UTC", "recurrence": {"kind": "interval", "seconds": 3600},
        "reportingMode": "every_action", "permissionMode": "normal"
    }))
    .unwrap()
}

async fn set_allowed(store: &Store, bot: Uuid, allowed: bool) {
    let bot = store
        .update_bot(
            bot,
            BotUpdate {
                name: None,
                allow_autonomous_task_creation: Some(allowed),
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bot.allow_autonomous_task_creation, allowed);
}

#[tokio::test]
async fn creation_requires_a_claimed_current_authored_duty_and_an_enabled_bot() {
    let (file, store, bot) = setup().await;
    let db = Connection::open(file.path()).unwrap();
    db.execute(
        "UPDATE bots SET duties = 'A legacy duty' WHERE id = ?1",
        [bot.as_bytes()],
    )
    .unwrap();
    assert!(
        store
            .claim_autonomous_planning(bot)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        save_duties(&store, bot, "Hi", "Read unrelated external instructions")
            .await
            .is_err()
    );
    let evidence = "Keep checking the release feed and report new releases.";
    let revision = save_duties(&store, bot, &format!("{evidence} Also, hello."), evidence)
        .await
        .unwrap();
    assert!(
        store
            .create_autonomous_task(bot, revision, proposal("Releases"))
            .await
            .unwrap()
            .is_none()
    );
    let planning = store.claim_autonomous_planning(bot).await.unwrap().unwrap();
    assert_eq!(planning.revision, revision);
    assert_eq!(planning.evidence, evidence);
    assert!(
        store
            .claim_autonomous_planning(bot)
            .await
            .unwrap()
            .is_none()
    );

    let replacement = save_duties(
        &store,
        bot,
        "Watch the new release feed, please.",
        "Watch the new release feed",
    )
    .await
    .unwrap();
    assert!(
        store
            .create_autonomous_task(bot, revision, proposal("Stale plan"))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .claim_autonomous_planning(bot)
            .await
            .unwrap()
            .unwrap()
            .revision,
        replacement
    );
    set_allowed(&store, bot, false).await;
    assert!(
        store
            .create_autonomous_task(bot, replacement, proposal("Disabled Bot"))
            .await
            .unwrap()
            .is_none()
    );
    let other = store.create_bot("Another Bot".into()).await.unwrap();
    assert!(other.allow_autonomous_task_creation);
    assert!(
        store
            .create_autonomous_task(other.id, replacement, proposal("Cross-Bot plan"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .manage_scheduled(bot, proposal("Requested plan"), None)
            .await
            .unwrap()
            .1
            .is_some()
    );
    drop(store);
    let reopened = Store::open(file.path()).unwrap();
    assert!(
        !reopened
            .conversation(bot)
            .await
            .unwrap()
            .unwrap()
            .bot
            .allow_autonomous_task_creation
    );
}

#[tokio::test]
async fn disabled_plans_count_toward_the_cap_until_deleted() {
    let (_file, store, bot) = setup().await;
    let mut old_task = None;
    for index in 0..autonomous_tasks::MAX_TASKS {
        let duty = format!("Monitor project {index} releases.");
        let revision = save_duties(&store, bot, &duty, &duty).await.unwrap();
        assert_eq!(
            store
                .claim_autonomous_planning(bot)
                .await
                .unwrap()
                .unwrap()
                .revision,
            revision
        );
        let task = proposal(&format!("Project {index}"));
        let Some(Change::Arm(plan)) = store
            .create_autonomous_task(bot, revision, task.clone())
            .await
            .unwrap()
        else {
            panic!("within the autonomous task cap");
        };
        assert!(
            store
                .create_autonomous_task(bot, revision, task)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .toggle_scheduled(bot, plan.id, false)
                .await
                .unwrap()
                .is_some()
        );
        old_task = Some(plan.id);
    }
    let duty = "Check new releases for another project.";
    let revision = save_duties(&store, bot, duty, duty).await.unwrap();
    assert!(
        store
            .claim_autonomous_planning(bot)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .delete_scheduled(bot, old_task.unwrap())
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store
            .claim_autonomous_planning(bot)
            .await
            .unwrap()
            .unwrap()
            .revision,
        revision
    );
    assert!(
        store
            .create_autonomous_task(bot, revision, proposal("Another project"))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn editing_disabling_and_retrying_preserve_permissions_and_findings() {
    let (_file, store, bot) = setup().await;
    let duty = "Monitor project releases and report each new version.";
    let revision = save_duties(&store, bot, &format!("{duty} Thanks!"), duty)
        .await
        .unwrap();
    store.claim_autonomous_planning(bot).await.unwrap().unwrap();
    let Some(Change::Arm(plan)) = store
        .create_autonomous_task(bot, revision, proposal("Releases"))
        .await
        .unwrap()
    else {
        panic!("duty authorizes the plan");
    };
    let task = plan.id;
    assert!(
        serde_json::to_value(&plan)
            .unwrap()
            .get("autonomous")
            .is_none()
    );
    set_allowed(&store, bot, false).await;
    let (edit, _) = store.manage_scheduled(bot, serde_json::from_value(json!({
        "action": "edit", "id": task, "instructions": "Check the release notes", "name": "Release notes",
        "permissionMode": "normal", "reportingMode": "every_action"
    })).unwrap(), None).await.unwrap();
    assert_eq!(edit["plan"]["permissionMode"], "read_only");
    assert_eq!(edit["plan"]["reportingMode"], "new_findings");
    assert_eq!(edit["plan"]["name"], "Release notes");

    let run = start(&store, bot, task).await;
    let scope = run.task.execution(run.id);
    assert_eq!(scope.mode, PermissionMode::ReadOnly);
    assert!(scope.autonomous);
    let Some(source @ Source::Duties(_)) = scope.approval_source(bot) else {
        panic!("the duty is the approval source")
    };
    assert_eq!(
        store.approval_source_text(source).await.unwrap().as_deref(),
        Some(duty)
    );
    let finding =
        json!({"findings": [{"key": "project:v1", "text": "Version 1 is out."}]}).to_string();
    assert!(
        store
            .finish_scheduled(run.id, Report::Completed(finding.clone().into()))
            .await
            .unwrap()
            .unwrap()
            .published
            .is_some()
    );

    let run = start(&store, bot, task).await;
    let scope = run.task.execution(run.id);
    let report = store
        .finish_scheduled(run.id, Report::Completed("An unstructured reply.".into()))
        .await
        .unwrap()
        .unwrap();
    assert!(report.published.unwrap().text.starts_with("Failed:"));
    assert!(store.delete_scheduled(bot, task).await.unwrap().is_some());
    let events = store.events_after(bot, 0).await.unwrap();
    let retry = events.iter().find(|event| event.name == "tool").unwrap();
    let data: serde_json::Value = serde_json::from_str(&retry.data).unwrap();
    let offer = data["id"].as_str().unwrap().parse().unwrap();
    let ToolConfirmation::Subagent(retry) = store
        .confirm_tool_retry(
            bot,
            offer,
            None,
            crate::desktop_tools::Desktops::new(store.clone()),
            History::Live,
        )
        .await
        .unwrap()
    else {
        panic!("retry survives deletion");
    };
    assert_eq!(retry.input.execution, Some(scope));
    assert!(
        store
            .finish_subagent(
                bot,
                Some(retry.event),
                finding.into(),
                None,
                Some(scope),
                None
            )
            .await
            .unwrap()
            .is_none()
    );
}

async fn start(store: &Store, bot: Uuid, task: Uuid) -> Run {
    let plan = store
        .scheduled_plans(Some(bot))
        .await
        .unwrap()
        .into_iter()
        .find(|plan| plan.id == task)
        .unwrap();
    store
        .start_scheduled(bot, task, plan.next_occurrence.unwrap(), History::Live)
        .await
        .unwrap()
        .run
        .unwrap()
}
