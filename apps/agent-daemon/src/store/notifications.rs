//! Live Device Notifications share the Conversation event commit order.

use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ConversationEvent, Store, events};

pub(super) const EVENT: &str = "device_notification";
const MAX_SUMMARY_CHARS: usize = 160;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    BackgroundResult,
    ActionableFailure,
    ApprovalRequired,
    DesktopApprovalRequired,
    CredentialRequestRequired,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum StoredNotification {
    CredentialRequest { request_id: Uuid },
    CredentialFailure { tool_id: Uuid },
    BackgroundResult { summary: String },
    Kind(Kind),
}

pub(crate) struct Notification {
    pub(crate) sequence: i64,
    pub(crate) bot: Uuid,
    pub(crate) bot_name: String,
    pub(crate) kind: Kind,
    pub(crate) request_id: Option<Uuid>,
    pub(crate) tool_id: Option<Uuid>,
    pub(crate) summary: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CredentialRecovery {
    bot: Uuid,
    bot_name: String,
    tool_id: Uuid,
}

pub(crate) enum LiveEvent {
    Notification(Notification),
    CredentialRequest(ConversationEvent),
}

impl LiveEvent {
    pub(crate) fn sequence(&self) -> i64 {
        match self {
            Self::Notification(notification) => notification.sequence,
            Self::CredentialRequest(event) => event.id,
        }
    }
}

pub(super) fn append(db: &Connection, bot: Uuid, kind: Kind) -> Result<()> {
    events::append(db, bot, EVENT, serde_json::to_string(&kind)?)?;
    Ok(())
}

pub(super) fn append_background_result(
    db: &Connection,
    bot: Uuid,
    description: Option<&str>,
) -> Result<()> {
    let Some(description) = description else {
        return append(db, bot, Kind::BackgroundResult);
    };
    let mut chars = description.trim().chars();
    let mut summary: String = chars.by_ref().take(MAX_SUMMARY_CHARS).collect();
    if chars.next().is_some() {
        summary.pop();
        summary.push('…');
    }
    let data = serde_json::to_string(&StoredNotification::BackgroundResult { summary })?;
    events::append(db, bot, EVENT, data)?;
    Ok(())
}

pub(super) fn append_credential_request(
    db: &Connection,
    bot: Uuid,
    request_id: Uuid,
) -> Result<()> {
    let data = serde_json::to_string(&StoredNotification::CredentialRequest { request_id })?;
    events::append(db, bot, EVENT, data)?;
    Ok(())
}

pub(super) fn append_credential_failure(db: &Connection, bot: Uuid, tool_id: Uuid) -> Result<()> {
    let data = serde_json::to_string(&StoredNotification::CredentialFailure { tool_id })?;
    events::append(db, bot, EVENT, data)?;
    Ok(())
}

fn read_page(db: &Connection, after: i64) -> Result<Vec<LiveEvent>> {
    let mut select = db.prepare_cached(
        "SELECT e.id, b.id, e.name, e.data, b.name FROM conversation_events e
         JOIN bots b ON b.id = e.bot_id
         WHERE e.name IN ('device_notification', 'credential_request') AND e.id > ?1
         ORDER BY e.id LIMIT 128",
    )?;
    let mut rows = select.query([after])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let sequence = row.get(0)?;
        let name = row.get_ref(2)?.as_str()?;
        let entry = if name == EVENT {
            let (kind, request_id, tool_id, summary) =
                match serde_json::from_str(row.get_ref(3)?.as_str()?)? {
                    StoredNotification::Kind(kind) => (kind, None, None, None),
                    StoredNotification::CredentialRequest { request_id } => (
                        Kind::CredentialRequestRequired,
                        Some(request_id),
                        None,
                        None,
                    ),
                    StoredNotification::CredentialFailure { tool_id } => {
                        (Kind::ActionableFailure, None, Some(tool_id), None)
                    }
                    StoredNotification::BackgroundResult { summary } => {
                        (Kind::BackgroundResult, None, None, Some(summary))
                    }
                };
            LiveEvent::Notification(Notification {
                sequence,
                bot: Uuid::from_bytes(row.get(1)?),
                bot_name: row.get(4)?,
                kind,
                request_id,
                tool_id,
                summary,
            })
        } else {
            LiveEvent::CredentialRequest(ConversationEvent {
                id: sequence,
                name: name.to_owned(),
                data: row.get(3)?,
            })
        };
        entries.push(entry);
    }
    Ok(entries)
}

impl Store {
    pub(crate) async fn live_event_boundary(&self) -> Result<i64> {
        self.run(|db| {
            Ok(db.connection.query_row(
                "SELECT coalesce(max(id), 0) FROM conversation_events",
                [],
                |row| row.get(0),
            )?)
        })
        .await
    }

    pub(crate) async fn live_events_after(&self, after: i64) -> Result<Vec<LiveEvent>> {
        self.run(move |db| read_page(&db.connection, after)).await
    }

    pub(crate) async fn pending_credential_recoveries(&self) -> Result<Vec<CredentialRecovery>> {
        self.run(|db| {
            let mut select = db.connection.prepare_cached(
                "SELECT b.id, b.name, t.item_id FROM tool_retry_inputs r
                 JOIN conversation_timeline t USING (position)
                 JOIN bots b ON b.id = t.bot_id
                 WHERE t.settled = 1 AND json_type(t.data, '$.retry') = 'object'
                   AND json_extract(t.data, '$.credentialRecovery') = 1
                 ORDER BY t.position DESC",
            )?;
            let mut rows = select.query([])?;
            let mut recoveries = Vec::new();
            while let Some(row) = rows.next()? {
                recoveries.push(CredentialRecovery {
                    bot: Uuid::from_bytes(row.get(0)?),
                    bot_name: row.get(1)?,
                    tool_id: Uuid::parse_str(row.get_ref(2)?.as_str()?)?,
                });
            }
            Ok(recoveries)
        })
        .await
    }

    pub(crate) fn record_desktop_approval_notification(
        &self,
        bot: Uuid,
        is_pending: impl FnOnce() -> bool,
    ) -> Result<()> {
        // Desktop dispatch runs on Bevy workers. Lock the store before checking the session,
        // in the same order as retry confirmation.
        let db = self.0.lock().expect("SQLite connection lock poisoned");
        if is_pending() {
            append(&db.connection, bot, Kind::DesktopApprovalRequired)?;
            self.events_changed();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rig_basics::subagents::SpawnSubagent;

    use super::*;
    use crate::store::{ReplyOrigin, SubagentFailure, settle_reply, tools};

    #[tokio::test]
    async fn only_detached_delegated_replies_notify_as_background_results() {
        use crate::store::work::{Report, Settlement};

        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let report = || Report {
            request: "request".into(),
            agent: "delegate".into(),
        };
        let (foreground, _) = store
            .commit_reply(
                bot,
                Uuid::new_v4(),
                "Chat reply".into(),
                None,
                Settlement {
                    started: vec![1],
                    reports: vec![report()],
                    ..Settlement::default()
                },
            )
            .await
            .unwrap();
        let (detached, _) = store
            .commit_reply(
                bot,
                Uuid::new_v4(),
                "Background reply".into(),
                None,
                Settlement {
                    reports: vec![report()],
                    ..Settlement::default()
                },
            )
            .await
            .unwrap();
        assert!(
            !serde_json::from_str::<serde_json::Value>(&foreground.data).unwrap()["background"]
                .is_boolean()
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&detached.data).unwrap()["background"],
            true
        );
        let notifications = store.live_events_after(0).await.unwrap();
        assert_eq!(
            notifications
                .iter()
                .map(|event| match event {
                    LiveEvent::Notification(event) => event.kind,
                    LiveEvent::CredentialRequest(_) => panic!("expected a Device Notification"),
                })
                .collect::<Vec<_>>(),
            [Kind::BackgroundResult]
        );
    }

    #[tokio::test]
    async fn published_results_and_actionable_failures_create_one_notification_each() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        store
            .run(move |db| {
                let tx = db.connection.transaction()?;
                settle_reply(
                    &tx,
                    bot,
                    &"Chat reply".into(),
                    ReplyOrigin::Chat(Uuid::new_v4()),
                    None,
                )?;
                super::super::tools::interrupt_scheduled_run(&tx, bot, None, "Recovered Run")?;
                // A quiet Run can update its schedule without publishing a message.
                events::append(&tx, bot, "scheduled_tasks", "null".into())?;
                events::append(&tx, bot, "tool", r#"{"status":"failed"}"#.into())?;
                settle_reply(
                    &tx,
                    bot,
                    &"New finding".into(),
                    ReplyOrigin::ScheduledTask,
                    None,
                )?;
                let failure = SubagentFailure::new(
                    SpawnSubagent::task("Watch releases", "Check for a new release."),
                    "The model did not answer.".to_owned(),
                    false,
                    None,
                );
                tools::settle_action_failure(&tx, bot, failure)?;
                tx.commit()?;
                Ok(())
            })
            .await
            .unwrap();

        let entries = store.live_events_after(0).await.unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| match entry {
                    LiveEvent::Notification(entry) => entry.kind,
                    LiveEvent::CredentialRequest(_) => panic!("expected a Device Notification"),
                })
                .collect::<Vec<_>>(),
            [Kind::BackgroundResult, Kind::ActionableFailure],
        );
        assert!(
            store
                .live_events_after(entries[1].sequence())
                .await
                .unwrap()
                .is_empty()
        );
    }
}
