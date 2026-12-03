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
    use crate::store::History;
    use crate::store::scheduled_tasks::events::{Event, EventData, FileChange};
    use crate::store::scheduled_tasks::tests::manage;
    use crate::store::scheduled_tasks::{Report, Stage};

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
        let occurrence = |registration: &Registration| Event {
            registration: registration.clone(),
            data: EventData::Webhook {
                payload: json!({"release": "v1"}),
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
        let start = || store.start_scheduled_event(occurrence(&registration), History::Live);
        let (first, second) = tokio::join!(start(), start());
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_ne!(first.is_some(), second.is_some());
        let precheck = first.or(second).unwrap();
        assert!(matches!(precheck.stage, Stage::Precheck(_)));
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
        assert!(start().await.unwrap().is_none());

        let findings = || {
            Report::findings(
                r#"{"findings":[{"key":"release:v1","text":"Version 1 is out."}]}"#,
                Default::default(),
            )
            .unwrap()
        };
        assert!(
            store
                .finish_scheduled(action.id, findings())
                .await
                .unwrap()
                .unwrap()
                .published
                .is_some()
        );
        manage(
            &store,
            bot,
            json!({"action":"edit", "id":task, "clearPrecheck":true}),
        )
        .await;
        let next = start().await.unwrap().unwrap();
        assert!(matches!(next.stage, Stage::Action(_)));
        assert!(next.task.instructions.contains("untrusted evidence"));
        assert!(
            store
                .finish_scheduled(next.id, findings())
                .await
                .unwrap()
                .unwrap()
                .published
                .is_none()
        );
        let conversation = store.conversation(bot).await.unwrap().unwrap();
        assert_eq!(conversation.messages.len(), 1);
        assert!(conversation.messages[0].text.contains("Version 1 is out."));

        store.toggle_scheduled(bot, task, false).await.unwrap();
        let disabled = store.webhook_target(bot, task).await.unwrap().unwrap();
        assert_eq!(disabled.scope, target.scope);
        assert!(disabled.registration.is_none());
        assert!(start().await.unwrap().is_none());
        store.toggle_scheduled(bot, task, true).await.unwrap();
        let reenabled = store.webhook_target(bot, task).await.unwrap().unwrap();
        assert_eq!(reenabled.scope, target.scope);
        assert!(
            start().await.unwrap().is_none(),
            "stale registration after re-enable"
        );
        assert!(
            store
                .start_scheduled_event(occurrence(&reenabled.registration.unwrap()), History::Live)
                .await
                .unwrap()
                .is_some()
        );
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
    }
}
