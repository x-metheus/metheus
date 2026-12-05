//! Durable credential scopes and registration lookup for webhook Triggers.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use uuid::Uuid;

use super::events::{EventTrigger, Registration};
use super::{Plan, Store, find};

/// A credential scope survives enablement changes while the registration rotates.
#[derive(Debug)]
pub(crate) struct WebhookTarget {
    pub(crate) scope: Uuid,
    pub(crate) registration: Option<Registration>,
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_task_webhooks (
             task_id BLOB PRIMARY KEY NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
             scope BLOB NOT NULL
         );",
    )
}

pub(super) fn configure(db: &Connection, plan: &Plan) -> rusqlite::Result<()> {
    let task = plan.id.as_bytes();
    if plan
        .event
        .as_ref()
        .is_some_and(|event| matches!(event.trigger, EventTrigger::Webhook {}))
    {
        db.execute(
            "INSERT INTO scheduled_task_webhooks (task_id, scope) VALUES (?1, ?2)
             ON CONFLICT(task_id) DO NOTHING",
            (task, Uuid::new_v4().as_bytes()),
        )?;
    } else {
        db.execute(
            "DELETE FROM scheduled_task_webhooks WHERE task_id = ?1",
            [task],
        )?;
    }
    Ok(())
}

impl Store {
    /// Resolve only the configured webhook for this Bot and task.
    pub(crate) async fn webhook_target(
        &self,
        bot: Uuid,
        task: Uuid,
    ) -> Result<Option<WebhookTarget>> {
        self.run(move |db| {
            let connection = &db.connection;
            let Some(scope) = connection
                .query_row(
                    "SELECT w.scope FROM scheduled_task_webhooks w
                     JOIN scheduled_tasks t ON t.id = w.task_id
                     WHERE t.bot_id = ?1 AND t.id = ?2",
                    (bot.as_bytes(), task.as_bytes()),
                    |row| row.get(0).map(Uuid::from_bytes),
                )
                .optional()?
            else {
                return Ok(None);
            };
            Ok(find(connection, bot, task)?.map(|plan| WebhookTarget {
                scope,
                registration: plan.registration(),
            }))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::agent::execution_permissions::PermissionMode;
    use crate::store::History;
    use crate::store::scheduled_tasks::events::{Event, EventData, FileChange};
    use crate::store::scheduled_tasks::tests::manage;
    use crate::store::scheduled_tasks::{Report, Stage, WebhookPendingFull};

    #[tokio::test]
    async fn webhook_admission_uses_the_existing_stages_and_reporting_policy() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let created = manage(
            &store,
            bot,
            json!({
                "action": "create", "name": "Releases", "instructions": "Report releases.",
                "trigger": {"kind": "webhook"}, "reportingMode": "new_findings",
                "precheck": {"kind": "file_sha256", "path": "release.txt"}
            }),
        )
        .await;
        let plan = &created["plan"];
        let task = plan["id"].as_str().unwrap().parse().unwrap();
        assert_eq!(plan["trigger"], json!({"kind":"webhook"}));
        assert!(plan.get("timeZone").is_none());
        assert!(plan["nextOccurrence"].is_null());
        let target = store.webhook_target(bot, task).await.unwrap().unwrap();
        let registration = target.registration.unwrap();
        let occurrence = |registration: &Registration, version: &str| Event {
            registration: registration.clone(),
            data: EventData::Webhook {
                payload: json!({"release": version}),
            },
        };
        let wrong_source = Event {
            registration: registration.clone(),
            data: EventData::FileChange {
                path: "release.txt".to_owned(),
                change: FileChange::Modified,
            },
        };
        assert!(
            store
                .start_scheduled_event(wrong_source, History::Live)
                .await
                .unwrap()
                .is_none()
        );
        let start = |version| {
            store.start_scheduled_event(occurrence(&registration, version), History::Live)
        };
        let precheck = start("v1").await.unwrap().unwrap();
        assert!(matches!(precheck.stage, Stage::Precheck(_)));
        assert!(start("v2").await.unwrap().is_none());
        let action = store
            .complete_precheck(precheck.id, Ok("a".repeat(64)), History::Live)
            .await
            .unwrap()
            .unwrap()
            .action
            .unwrap();
        assert_eq!(action.id, precheck.id);
        assert!(matches!(action.stage, Stage::Action(_)));
        assert!(action.task.instructions.starts_with("Report releases."));
        assert!(action.task.instructions.contains("untrusted evidence"));
        assert!(
            action
                .task
                .instructions
                .contains(r#"{"kind":"webhook","payload":{"release":"v1"}}"#)
        );
        assert!(start("v3").await.unwrap().is_none());
        manage(
            &store,
            bot,
            json!({"action":"edit", "id":task, "instructions":"Summarize releases.", "permissionMode":"read_only"}),
        )
        .await;

        let findings = || {
            Report::findings(
                r#"{"findings":[{"key":"release:v1","text":"Version 1 is out."}]}"#,
                Default::default(),
            )
            .unwrap()
        };
        let finished = store
            .finish_scheduled(action.id, findings())
            .await
            .unwrap()
            .unwrap();
        assert!(finished.published.is_some());
        let next = finished.release.run.unwrap();
        assert!(matches!(next.stage, Stage::Precheck(_)));
        let action = store
            .complete_precheck(next.id, Ok("b".repeat(64)), History::Live)
            .await
            .unwrap()
            .unwrap()
            .action
            .unwrap();
        assert_eq!(action.id, next.id);
        assert!(action.task.instructions.starts_with("Summarize releases."));
        assert!(action.task.instructions.contains("untrusted evidence"));
        assert!(
            action
                .task
                .instructions
                .ends_with(r#"[{"release":"v2"},{"release":"v3"}]"#)
        );
        assert_eq!(action.task.permission_mode, PermissionMode::ReadOnly);
        let finished = store
            .finish_scheduled(action.id, findings())
            .await
            .unwrap()
            .unwrap();
        assert!(finished.published.is_none());
        assert!(finished.release.run.is_none());
        let conversation = store.conversation(bot).await.unwrap().unwrap();
        assert_eq!(conversation.messages.len(), 1);
        assert!(conversation.messages[0].text.contains("Version 1 is out."));

        store.toggle_scheduled(bot, task, false).await.unwrap();
        let disabled = store.webhook_target(bot, task).await.unwrap().unwrap();
        assert_eq!(disabled.scope, target.scope);
        assert!(disabled.registration.is_none());
        assert!(start("v4").await.unwrap().is_none());
        store.toggle_scheduled(bot, task, true).await.unwrap();
        let reenabled = store.webhook_target(bot, task).await.unwrap().unwrap();
        assert_eq!(reenabled.scope, target.scope);
        assert!(
            start("v4").await.unwrap().is_none(),
            "stale registration after re-enable"
        );
        let registration = reenabled.registration.unwrap();
        let start = |version| {
            store.start_scheduled_event(occurrence(&registration, version), History::Live)
        };
        let active = start("v4").await.unwrap().unwrap();
        assert!(start("v5").await.unwrap().is_none());
        let stopped = store
            .stop_scheduled_run(bot, active.id)
            .await
            .unwrap()
            .unwrap();
        let next = stopped.run.unwrap();
        assert!(matches!(next.stage, Stage::Precheck(_)));
        assert!(next.task.instructions.ends_with(r#"[{"release":"v5"}]"#));

        assert!(start("v6").await.unwrap().is_none());
        store.toggle_scheduled(bot, task, false).await.unwrap();
        store.toggle_scheduled(bot, task, true).await.unwrap();
        assert!(store.recover_scheduled().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn pending_limit_counts_stored_json_bytes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let created = manage(
            &store,
            bot,
            json!({
                "action":"create", "name":"Releases", "instructions":"Report releases.",
                "trigger":{"kind":"webhook"}
            }),
        )
        .await;
        let task = created["plan"]["id"].as_str().unwrap().parse().unwrap();
        let registration = store
            .webhook_target(bot, task)
            .await
            .unwrap()
            .unwrap()
            .registration
            .unwrap();
        let delivery = |payload| Event {
            registration: registration.clone(),
            data: EventData::Webhook { payload },
        };
        let start = |payload| store.start_scheduled_event(delivery(payload), History::Live);
        assert!(start(json!(null)).await.unwrap().is_some());
        for _ in 0..4 {
            // Each stored string is 16 KiB, including its two JSON quotes.
            assert!(start(json!("é".repeat(8191))).await.unwrap().is_none());
        }
        let Err(error) = start(json!(null)).await else {
            panic!("the pending batch is full");
        };
        assert!(error.is::<WebhookPendingFull>());

        drop(store);
        let store = Store::open(file.path()).unwrap();
        let mut runs = store.recover_scheduled().await.unwrap();
        assert_eq!(runs.len(), 1);
        let rerun = runs.pop().unwrap();
        assert!(
            rerun
                .task
                .instructions
                .ends_with(r#"{"kind":"webhook","payload":null}"#)
        );
        drop(store);

        let store = Store::open(file.path()).unwrap();
        let mut runs = store.recover_scheduled().await.unwrap();
        assert_eq!(runs.len(), 1);
        let run = runs.pop().unwrap();
        let history = store.conversation(bot).await.unwrap().unwrap().messages;
        assert_eq!(history.len(), 1);
        assert_eq!(
            history[0].text,
            "Scheduled task **Releases** was interrupted when the Agent Daemon restarted."
        );
        assert!(
            !store
                .conversation_snapshot(bot)
                .await
                .unwrap()
                .unwrap()
                .tools()
                .next()
                .is_some()
        );
        let (_, payloads) = run.task.instructions.rsplit_once('\n').unwrap();
        let payloads: serde_json::Value = serde_json::from_str(payloads).unwrap();
        assert_eq!(payloads, json!(vec!["é".repeat(8191); 4]));
    }

    #[tokio::test]
    async fn replacing_the_webhook_rotates_the_scope_and_clears_the_old_registration() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let created = manage(
            &store,
            bot,
            json!({
                "action":"create", "name":"Releases", "instructions":"Report releases.",
                "trigger":{"kind":"webhook"}
            }),
        )
        .await;
        let task = created["plan"]["id"].as_str().unwrap().parse().unwrap();
        let original = store.webhook_target(bot, task).await.unwrap().unwrap();
        drop(store);

        let store = Store::open(file.path()).unwrap();
        let restored = store.webhook_target(bot, task).await.unwrap().unwrap();
        assert_eq!(restored.scope, original.scope);
        assert_eq!(restored.registration, original.registration);
        let registration = restored.registration.unwrap();
        let start = || {
            store.start_scheduled_event(
                Event {
                    registration: registration.clone(),
                    data: EventData::Webhook {
                        payload: json!({"release": "v1"}),
                    },
                },
                History::Live,
            )
        };
        let active = start().await.unwrap().unwrap();
        assert!(start().await.unwrap().is_none());
        manage(
            &store,
            bot,
            json!({
                "action":"edit", "id":task, "trigger":{"kind":"file_change","path":"release.txt"}
            }),
        )
        .await;
        assert!(store.webhook_target(bot, task).await.unwrap().is_none());
        manage(
            &store,
            bot,
            json!({"action":"edit", "id":task, "trigger":{"kind":"webhook"}}),
        )
        .await;
        let replacement = store.webhook_target(bot, task).await.unwrap().unwrap();
        assert_ne!(replacement.scope, original.scope);
        assert_ne!(replacement.registration, original.registration);
        let finished = store
            .finish_scheduled(active.id, Report::Completed("Finished".into()))
            .await
            .unwrap()
            .unwrap();
        assert!(
            finished.release.run.is_none(),
            "the changed Trigger cleared pending input"
        );
    }
}
