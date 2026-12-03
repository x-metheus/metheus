//! Live Device Notifications share the Conversation event commit order.

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Store, events};

pub(super) const EVENT: &str = "device_notification";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    BackgroundResult,
    ActionableFailure,
    ApprovalRequired,
    DesktopApprovalRequired,
}

pub(crate) struct Notification {
    pub(crate) sequence: i64,
    pub(crate) bot_name: String,
    pub(crate) kind: Kind,
}

pub(super) fn append(db: &Connection, bot: Uuid, kind: Kind) -> Result<()> {
    events::append(db, bot, EVENT, serde_json::to_string(&kind)?)?;
    Ok(())
}

pub(super) fn read_page(db: &Connection, after: i64) -> Result<Vec<Notification>> {
    let mut select = db.prepare_cached(
        "SELECT e.id, b.name, e.data FROM conversation_events e
         JOIN bots b ON b.id = e.bot_id
         WHERE e.name = ?1 AND e.id > ?2 ORDER BY e.id LIMIT 128",
    )?;
    let mut rows = select.query(params![EVENT, after])?;
    let mut notifications = Vec::new();
    while let Some(row) = rows.next()? {
        notifications.push(Notification {
            sequence: row.get(0)?,
            bot_name: row.get(1)?,
            kind: serde_json::from_str(row.get_ref(2)?.as_str()?)?,
        });
    }
    Ok(notifications)
}

impl Store {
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
    use super::*;
    use crate::store::{ReplyOrigin, settle_reply};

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
        let (_, notifications) = store
            .conversation_sync_page(0, None, Some(0))
            .await
            .unwrap();
        assert_eq!(
            notifications
                .iter()
                .map(|event| event.kind)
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
                settle_reply(&tx, bot, &"Chat reply".into(), ReplyOrigin::Chat, None)?;
                settle_reply(
                    &tx,
                    bot,
                    &"Recovered Run".into(),
                    ReplyOrigin::InterruptedScheduledTask,
                    None,
                )?;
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
                settle_reply(
                    &tx,
                    bot,
                    &"Run needs attention".into(),
                    ReplyOrigin::BackgroundFailure,
                    None,
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
            .unwrap();

        let (_, entries) = store
            .conversation_sync_page(0, None, Some(0))
            .await
            .unwrap();
        assert_eq!(
            entries.iter().map(|entry| entry.kind).collect::<Vec<_>>(),
            [Kind::BackgroundResult, Kind::ActionableFailure],
        );
        assert!(
            store
                .conversation_sync_page(0, None, Some(entries[1].sequence))
                .await
                .unwrap()
                .1
                .is_empty()
        );
    }
}
