//! Live Device Notifications share the Conversation event commit order.

use anyhow::Result;
use metheus_protocol::NotificationDestination;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ConversationEvent, Store, events};

pub(super) const EVENT: &str = "device_notification";
const MAX_SUMMARY_CHARS: usize = 160;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "DeviceNotificationKind", rename_all = "snake_case")]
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
    ActionableFailure {
        destination: NotificationDestination,
    },
    CredentialRequest {
        request_id: Uuid,
    },
    BackgroundResult {
        summary: String,
    },
    Kind(Kind),
}

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "DeviceNotification", rename_all = "camelCase")]
pub struct Notification {
    #[serde(serialize_with = "super::timeline::serialize_position")]
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub(crate) sequence: i64,
    pub(crate) bot: Uuid,
    pub(crate) bot_name: String,
    pub(crate) kind: Kind,
    pub(crate) destination: NotificationDestination,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) request_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) summary: Option<String>,
}

pub enum LiveEvent {
    Notification(Notification),
    CredentialRequest(ConversationEvent),
    BotProfileChanged { sequence: i64, bot: Uuid },
}

impl LiveEvent {
    pub fn sequence(&self) -> i64 {
        match self {
            Self::Notification(notification) => notification.sequence,
            Self::CredentialRequest(event) => event.id,
            Self::BotProfileChanged { sequence, .. } => *sequence,
        }
    }
}

pub(super) fn append(db: &Connection, bot: Uuid, kind: Kind) -> Result<()> {
    events::append(db, bot, EVENT, serde_json::to_string(&kind)?)?;
    Ok(())
}

pub(super) fn append_actionable_failure(
    db: &Connection,
    bot: Uuid,
    destination: NotificationDestination,
) -> Result<()> {
    let data = serde_json::to_string(&StoredNotification::ActionableFailure { destination })?;
    events::append(db, bot, EVENT, data)?;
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

fn read_page(db: &Connection, after: i64) -> Result<Vec<LiveEvent>> {
    let mut select = db.prepare_cached(
        "SELECT e.id, b.id, e.name, e.data, b.name FROM conversation_events e
         JOIN bots b ON b.id = e.bot_id
         WHERE e.name IN ('device_notification', 'credential_request', 'bot') AND e.id > ?1
         ORDER BY e.id LIMIT 128",
    )?;
    let mut rows = select.query([after])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let sequence = row.get(0)?;
        let name = row.get_ref(2)?.as_str()?;
        let entry = if name == EVENT {
            let (kind, destination, request_id, summary) =
                match serde_json::from_str(row.get_ref(3)?.as_str()?)? {
                    StoredNotification::Kind(kind) => {
                        (kind, NotificationDestination::Conversation, None, None)
                    }
                    StoredNotification::ActionableFailure { destination } => {
                        (Kind::ActionableFailure, destination, None, None)
                    }
                    StoredNotification::CredentialRequest { request_id } => (
                        Kind::CredentialRequestRequired,
                        NotificationDestination::Conversation,
                        Some(request_id),
                        None,
                    ),
                    StoredNotification::BackgroundResult { summary } => (
                        Kind::BackgroundResult,
                        NotificationDestination::Conversation,
                        None,
                        Some(summary),
                    ),
                };
            LiveEvent::Notification(Notification {
                sequence,
                bot: Uuid::from_bytes(row.get(1)?),
                bot_name: row.get(4)?,
                kind,
                destination,
                request_id,
                summary,
            })
        } else if name == "bot" {
            LiveEvent::BotProfileChanged {
                sequence,
                bot: Uuid::from_bytes(row.get(1)?),
            }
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
    pub async fn live_event_boundary(&self) -> Result<i64> {
        self.run(|db| {
            Ok(db.connection.query_row(
                "SELECT coalesce(max(id), 0) FROM conversation_events",
                [],
                |row| row.get(0),
            )?)
        })
        .await
    }

    pub async fn live_events_after(&self, after: i64) -> Result<Vec<LiveEvent>> {
        self.run(move |db| read_page(&db.connection, after)).await
    }

    pub(crate) fn record_desktop_approval_notification(
        &self,
        bot: Uuid,
        is_pending: impl FnOnce() -> bool,
    ) -> Result<()> {
        // Desktop dispatch runs on Bevy workers. Lock the store before checking the session,
        // in the same order as retry confirmation.
        let db = self.db.checkout()?;
        if is_pending() {
            append(&db.connection, bot, Kind::DesktopApprovalRequired)?;
            self.events_changed();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ReplyOrigin, settle_reply};

    #[tokio::test]
    async fn only_detached_delegated_replies_notify_as_background_results() {
        use crate::store::work::{DelegationId, Report, ReportCoverage, Settlement, SubagentId};

        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
        let report = || ReportCoverage {
            named: Report {
                request: DelegationId(Uuid::new_v4()),
                agent: SubagentId(Uuid::new_v4()),
            },
            additional: vec![],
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
                    _ => panic!("expected a Device Notification"),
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
                    &mut db.library,
                    bot,
                    &"Chat reply".into(),
                    ReplyOrigin::Chat(Uuid::new_v4()),
                )?;
                // A quiet Run can update its schedule without publishing a message.
                events::append(&tx, bot, "scheduled_tasks", "null".into())?;
                settle_reply(
                    &tx,
                    &mut db.library,
                    bot,
                    &"New finding".into(),
                    ReplyOrigin::ScheduledTask,
                )?;
                append(&tx, bot, Kind::ActionableFailure)?;
                append_actionable_failure(&tx, bot, NotificationDestination::ScheduledTasks)?;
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
                    LiveEvent::Notification(entry) => (entry.kind, entry.destination),
                    _ => panic!("expected a Device Notification"),
                })
                .collect::<Vec<_>>(),
            [
                (
                    Kind::BackgroundResult,
                    NotificationDestination::Conversation
                ),
                (
                    Kind::ActionableFailure,
                    NotificationDestination::Conversation
                ),
                (
                    Kind::ActionableFailure,
                    NotificationDestination::ScheduledTasks
                ),
            ],
        );
        assert!(
            store
                .live_events_after(entries[2].sequence())
                .await
                .unwrap()
                .is_empty()
        );
    }
}
