//! Pending Trigger input stored in admission order for each Scheduled Task.

use std::fmt;

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, Transaction, params};
use serde_json::{Value, json};
use uuid::Uuid;

/// Maximum total stored webhook JSON per task.
const WEBHOOK_LIMIT_BYTES: usize = 64 * 1024;

/// The delivery would exceed the task's pending webhook payload limit.
#[derive(Debug)]
pub(crate) struct WebhookPendingFull;

impl fmt::Display for WebhookPendingFull {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("pending webhook payloads exceed the per-task limit")
    }
}

impl std::error::Error for WebhookPendingFull {}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_pending_triggers (
             id INTEGER PRIMARY KEY,
             task_id BLOB NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
             input TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS scheduled_pending_triggers_by_task
         ON scheduled_pending_triggers(task_id, id);",
    )
}

pub(super) fn append_webhook(tx: &Transaction<'_>, task: Uuid, payload: Value) -> Result<()> {
    let input = serde_json::to_string(&payload)?;
    let stored_bytes: usize = tx.query_row(
        "SELECT COALESCE(SUM(length(CAST(input AS BLOB))), 0)
         FROM scheduled_pending_triggers WHERE task_id = ?1",
        [task.as_bytes()],
        |row| row.get(0),
    )?;
    if stored_bytes + input.len() > WEBHOOK_LIMIT_BYTES {
        return Err(WebhookPendingFull.into());
    }
    insert(tx, task, &input)?;
    Ok(())
}

pub(super) fn replace_time(
    tx: &Transaction<'_>,
    task: Uuid,
    deadline: DateTime<Utc>,
) -> Result<()> {
    replace(tx, task, &json!({"kind": "time", "occurrence": deadline}))
}

pub(super) fn replace(
    tx: &Transaction<'_>,
    task: Uuid,
    input: &impl serde::Serialize,
) -> Result<()> {
    let input = serde_json::to_string(input)?;
    clear(tx, task)?;
    insert(tx, task, &input)?;
    Ok(())
}

fn insert(tx: &Transaction<'_>, task: Uuid, input: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO scheduled_pending_triggers (task_id, input) VALUES (?1, ?2)",
        params![task.as_bytes(), input],
    )?;
    Ok(())
}

pub(super) fn take(tx: &Transaction<'_>, task: Uuid) -> rusqlite::Result<Vec<String>> {
    let inputs = tx
        .prepare_cached(
            "SELECT input FROM scheduled_pending_triggers WHERE task_id = ?1 ORDER BY id",
        )?
        .query_map([task.as_bytes()], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !inputs.is_empty() {
        clear(tx, task)?;
    }
    Ok(inputs)
}

pub(super) fn clear(tx: &Transaction<'_>, task: Uuid) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM scheduled_pending_triggers WHERE task_id = ?1",
        [task.as_bytes()],
    )?;
    Ok(())
}
