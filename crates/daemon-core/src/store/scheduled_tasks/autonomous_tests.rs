use serde_json::json;

use super::*;
use crate::approvals::Source;
use crate::duties;
use crate::store::{BotUpdate, Role, insert_message, work::Settlement};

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

const SUMMARY: &str = "A model-written summary of the duties.";

async fn save_duties(store: &Store, bot: Uuid, text: &str, evidence: &str) -> Result<i64> {
    let message_id = user_message(store, bot, text).await?;
    save_change(
        store,
        bot,
        message_id,
        evidence,
        duties::Change::Add {
            text: SUMMARY.into(),
        },
    )
    .await?;
    Ok(message_id)
}

async fn user_message(store: &Store, bot: Uuid, text: &str) -> Result<i64> {
    let text = text.to_owned();
    store
        .run(move |db| Ok(insert_message(&db.connection, bot, Role::User, &text)?))
        .await
}

async fn save_change(
    store: &Store,
    bot: Uuid,
    message_id: i64,
    evidence: &str,
    change: duties::Change,
) -> Result<()> {
    store
        .commit_reply(
            bot,
            Uuid::new_v4(),
            "Saved.".into(),
            Some(duties::Update {
                source: UserMessageSource { bot, message_id },
                changes: vec![change],
                evidence: evidence.to_owned(),
            }),
            Settlement::default(),
        )
        .await?;
    Ok(())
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
                avatar: None,
                allow_autonomous_task_creation: Some(allowed),
                pin: None,
                space: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bot.allow_autonomous_task_creation, allowed);
}

#[tokio::test]
async fn removing_a_duty_supersedes_pending_and_running_plans_even_after_later_chat() {
    for running in [true, false] {
        let (_file, store, bot) = setup().await;
        let remove = "Stop checking the feed.";
        // Retry an earlier failed message after a newer one added the duty.
        let retry = user_message(&store, bot, remove).await.unwrap();
        let instruction = "Check the release feed each day.";
        save_duties(&store, bot, instruction, instruction)
            .await
            .unwrap();
        let plan = if running {
            Some(store.claim_autonomous_planning(bot).await.unwrap().unwrap())
        } else {
            None
        };
        save_change(
            &store,
            bot,
            retry,
            remove,
            duties::Change::Remove {
                passage: SUMMARY.into(),
            },
        )
        .await
        .unwrap();
        assert!(
            store
                .claim_autonomous_planning(bot)
                .await
                .unwrap()
                .is_none()
        );
        store
            .commit_reply(
                bot,
                Uuid::new_v4(),
                "Hello again.".into(),
                None,
                Settlement::default(),
            )
            .await
            .unwrap();
        assert!(
            store
                .claim_autonomous_planning(bot)
                .await
                .unwrap()
                .is_none()
        );
        if let Some(plan) = plan {
            assert!(
                store
                    .create_autonomous_task(bot, plan.revision, proposal("Stale release check"))
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        assert!(store.scheduled_plans(Some(bot)).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn resumed_work_can_change_duties_again_from_the_same_message() {
    let (_file, store, bot) = setup().await;
    let text = "Watch the feed and tag releases. Actually, drop both.";
    let message_id = save_duties(&store, bot, text, "Watch the feed and tag releases")
        .await
        .unwrap();
    let first = store.claim_autonomous_planning(bot).await.unwrap().unwrap();
    save_change(
        &store,
        bot,
        message_id,
        "tag releases",
        duties::Change::Add {
            text: "Tag releases.".into(),
        },
    )
    .await
    .unwrap();
    let second = store.claim_autonomous_planning(bot).await.unwrap().unwrap();
    assert!(
        store
            .create_autonomous_task(bot, first.revision, proposal("Stale feed check"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(second.revision > first.revision);
    assert_eq!(second.evidence, "tag releases");
    store
        .commit_reply(
            bot,
            Uuid::new_v4(),
            "Removed.".into(),
            Some(duties::Update {
                source: UserMessageSource { bot, message_id },
                changes: vec![
                    duties::Change::Remove {
                        passage: SUMMARY.into(),
                    },
                    duties::Change::Remove {
                        passage: "Tag releases.".into(),
                    },
                ],
                evidence: "drop both".into(),
            }),
            Settlement::default(),
        )
        .await
        .unwrap();
    assert!(
        store
            .create_autonomous_task(bot, second.revision, proposal("Stale release tagging"))
            .await
            .unwrap()
            .is_none()
    );
    // Only the line break between the removed duties was left.
    let bots = store.list_bots().await.unwrap();
    assert_eq!(bots.iter().find(|row| row.id == bot).unwrap().duties, None);
    assert!(
        store
            .claim_autonomous_planning(bot)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_claimed_duty_cannot_create_a_task_after_shutdown_begins() {
    let (_file, store, bot) = setup().await;
    let instruction = "Check the release feed each day.";
    save_duties(&store, bot, instruction, instruction)
        .await
        .unwrap();
    let planning = store.claim_autonomous_planning(bot).await.unwrap().unwrap();

    store.shutdown().request();

    assert!(
        store
            .create_autonomous_task(bot, planning.revision, proposal("Releases"))
            .await
            .unwrap()
            .is_none()
    );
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
    let revision = DutyRevisionId(1);
    save_duties(&store, bot, &format!("{evidence} Also, hello."), evidence)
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

    save_duties(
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
    let replacement = store
        .claim_autonomous_planning(bot)
        .await
        .unwrap()
        .unwrap()
        .revision;
    assert!(replacement > revision);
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
        save_duties(&store, bot, &duty, &duty).await.unwrap();
        let revision = store
            .claim_autonomous_planning(bot)
            .await
            .unwrap()
            .unwrap()
            .revision;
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
    save_duties(&store, bot, duty, duty).await.unwrap();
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
    let revision = store
        .claim_autonomous_planning(bot)
        .await
        .unwrap()
        .unwrap()
        .revision;
    assert!(
        store
            .create_autonomous_task(bot, revision, proposal("Another project"))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn editing_and_disabling_preserve_permissions_findings_and_failures() {
    let (_file, store, bot) = setup().await;
    let duty = "Monitor project releases and report each new version.";
    let second = "Check the calendar too.";
    let message_id = save_duties(&store, bot, &format!("{duty} {second}"), duty)
        .await
        .unwrap();
    let revision = store
        .claim_autonomous_planning(bot)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let Some(Change::Arm(plan)) = store
        .create_autonomous_task(bot, revision, proposal("Releases"))
        .await
        .unwrap()
    else {
        panic!("duty authorizes the plan");
    };
    let task = plan.id;
    save_change(
        &store,
        bot,
        message_id,
        second,
        duties::Change::Add {
            text: second.into(),
        },
    )
    .await
    .unwrap();
    let replies = store.conversation(bot).await.unwrap().unwrap().messages;
    assert_eq!(
        replies
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        ["Saved.", "Saved."]
    );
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
    assert_eq!(scope.request, Some(TaskRequest::Duties(revision)));
    let Some(source @ Source::Duties { .. }) = scope.approval_source(bot) else {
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
            .finish_scheduled(run.id, Report::Completed(finding.into()), None)
            .await
            .unwrap()
            .unwrap()
            .published
            .is_some()
    );

    let snapshot_before =
        serde_json::to_value(store.conversation_snapshot(bot).await.unwrap().unwrap()).unwrap();
    let run = start(&store, bot, task).await;
    let report = store
        .finish_scheduled(
            run.id,
            Report::Completed("An unstructured reply.".into()),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(report.published.is_none());
    assert!(store.delete_scheduled(bot, task).await.unwrap().is_some());
    let snapshot = store.conversation_snapshot(bot).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(snapshot).unwrap()["items"],
        snapshot_before["items"]
    );
    let failures = store.scheduled_run_failures(bot).await.unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!((failures[0].task, failures[0].run), (task, run.id));
    assert_eq!(
        failures[0].problem.problem,
        metheus_protocol::ProblemKind::Daemon(
            metheus_protocol::Problem::ScheduledActionInvalidFindings
        )
    );
}

#[tokio::test]
async fn autonomous_runs_publish_only_new_cards_and_necessary_input() {
    use crate::cards::{CardPart, catalog_version};
    use crate::store::{Reply, notifications::LiveEvent};
    use metheus_protocol::bot_card::BotCardMessages;

    let (_file, store, bot) = setup().await;
    let duty = "Monitor project releases and report each new version.";
    save_duties(&store, bot, duty, duty).await.unwrap();
    let revision = store
        .claim_autonomous_planning(bot)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let Some(Change::Arm(plan)) = store
        .create_autonomous_task(bot, revision, proposal("Releases"))
        .await
        .unwrap()
    else {
        panic!("duty authorizes the plan");
    };
    let boundary = store.live_event_boundary().await.unwrap();
    let release = || {
        let mut reply = Reply::from(r#"{"findings":[{"key":"project:v2"}]}"#);
        let id = Uuid::new_v4();
        reply.parts.cards.push(CardPart::BotCard {
            id,
            summary: "Version 2 is out.".into(),
            catalog_version: catalog_version(),
            revision: 1,
            authorization_scope: None,
            responses: vec![],
            messages: Box::new(BotCardMessages::new(
                id,
                "1.0",
                "https://metheus.app/bot-card/v1",
                serde_json::from_value(
                    json!([{"id":"root","component":"Text","text":"Version 2 is out."}]),
                )
                .unwrap(),
                json!({}),
            )),
        });
        Report::Completed(reply)
    };
    let question = |blocking| {
        let mut reply = Reply::from(r#"{"findings":[]}"#);
        reply.parts.cards.push(
            serde_json::from_value(json!({
                "kind":"question", "id":Uuid::new_v4(), "blocking":blocking,
                "question":{"id":"feed","kind":"text","prompt":"Which feed should I check?"}
            }))
            .unwrap(),
        );
        Report::Completed(reply)
    };

    // A late result cannot claim the key before a successful occurrence.
    let cancelled = start(&store, bot, plan.id).await;
    store
        .stop_scheduled_run(bot, cancelled.id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        store
            .finish_scheduled(cancelled.id, release(), None)
            .await
            .unwrap()
            .is_none()
    );
    for (report, publish) in [
        (release(), true),
        (release(), false),
        (question(false), false),
        (question(true), true),
    ] {
        let run = start(&store, bot, plan.id).await;
        let result = store
            .finish_scheduled(run.id, report, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.published.is_some(), publish);
    }
    let notices = store.live_events_after(boundary).await.unwrap();
    assert_eq!(
        notices
            .iter()
            .map(|event| match event {
                LiveEvent::Notification(notice) => notice.summary.as_deref(),
                _ => panic!("expected a Device Notification"),
            })
            .collect::<Vec<_>>(),
        [
            Some("Version 2 is out."),
            Some("Which feed should I check?")
        ]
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
