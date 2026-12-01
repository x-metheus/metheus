use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{Connection, Transaction, params};
use uuid::Uuid;

use super::{Role, Store};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Observation {
    pub(crate) after: i64,
    pub(crate) through: i64,
    pub(crate) text: String,
    pub(crate) active: bool,
}

#[derive(Clone)]
pub(crate) struct HistoricalMessage {
    pub(crate) id: i64,
    pub(crate) previous_id: i64,
    pub(crate) role: Role,
    pub(crate) text: String,
    pub(crate) settled: bool,
    pub(crate) eligible: bool,
}

pub(crate) struct MemorySnapshot {
    pub(crate) observations: Vec<Observation>,
    pub(crate) messages: Vec<HistoricalMessage>,
    pub(crate) correction_revision: i64,
}

pub(super) fn initialize(connection: &Connection) -> Result<()> {
    // Import the old generation once. Its original sources remain available to Recall.
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS memory_observations (
             bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             after_id INTEGER NOT NULL,
             through_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
             text TEXT NOT NULL,
             active INTEGER NOT NULL CHECK(active IN (0, 1)),
             PRIMARY KEY (bot_id, through_id),
             CHECK(after_id < through_id)
         );
         CREATE TABLE IF NOT EXISTS memory_reports (
             message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
             sender TEXT NOT NULL,
             request TEXT NOT NULL
         );
         CREATE VIEW IF NOT EXISTS conversation_messages AS
         SELECT m.id, m.bot_id, m.role, m.text FROM messages m
         WHERE NOT EXISTS (SELECT 1 FROM memory_reports r WHERE r.message_id = m.id);
         CREATE TABLE IF NOT EXISTS memory_superseded_reports (
             message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE
         );
         INSERT INTO memory_observations (bot_id, after_id, through_id, text, active)
         SELECT old.bot_id, 0, old.through, old.summary, 1 FROM observations old
         JOIN messages m ON m.id = old.through AND m.bot_id = old.bot_id
         WHERE old.through > 0 AND length(trim(old.summary)) > 0
           AND NOT EXISTS (SELECT 1 FROM memory_observations n WHERE n.bot_id = old.bot_id);
         DELETE FROM observations;",
    )?;
    Ok(())
}

fn correction_revision(connection: &Connection, bot: Uuid) -> rusqlite::Result<i64> {
    connection.query_row(
        "SELECT count(*) FROM memory_superseded_reports r
         JOIN messages m ON m.id = r.message_id WHERE m.bot_id = ?1",
        [bot.as_bytes().as_slice()],
        |row| row.get(0),
    )
}

fn observations(connection: &Connection, bot: Uuid) -> Result<Vec<Observation>> {
    let mut query = connection.prepare_cached(
        "SELECT after_id, through_id, text, active FROM memory_observations
         WHERE bot_id = ?1 ORDER BY through_id",
    )?;
    let rows = query.query_map([bot.as_bytes().as_slice()], |row| {
        Ok(Observation {
            after: row.get(0)?,
            through: row.get(1)?,
            text: row.get(2)?,
            active: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn insert_report(
    tx: &Transaction<'_>,
    bot: Uuid,
    report: super::work::Report,
    text: &str,
) -> rusqlite::Result<i64> {
    let id = super::insert_message(tx, bot, Role::Assistant, text)?;
    tx.execute(
        "INSERT INTO memory_reports (message_id, sender, request) VALUES (?1, ?2, ?3)",
        params![id, report.agent, report.request],
    )?;
    Ok(id)
}

impl Store {
    // Request preparation runs on the dedicated Agent thread. The same lock
    // protects the observation generation and the history it represents.
    pub(crate) fn memory_snapshot(
        &self,
        bot: Uuid,
        superseded: &HashSet<i64>,
        activation: impl FnOnce(&MemorySnapshot) -> Option<i64>,
    ) -> Result<MemorySnapshot> {
        let mut db = self.0.lock().expect("SQLite connection lock poisoned");
        let tx = db.connection.transaction()?;
        let key = bot.as_bytes().as_slice();
        for id in superseded {
            let changed = tx.execute(
                "INSERT OR IGNORE INTO memory_superseded_reports (message_id)
                 SELECT id FROM messages WHERE bot_id = ?1 AND id = ?2",
                params![key, id],
            )?;
            if changed > 0 {
                tx.execute(
                    "DELETE FROM memory_observations
                     WHERE bot_id = ?1 AND after_id < ?2 AND through_id >= ?2",
                    params![key, id],
                )?;
            }
        }
        let observations = observations(&tx, bot)?;
        let messages = {
            let mut query = tx.prepare_cached(
                "SELECT m.id, m.role,
                    CASE WHEN r.message_id IS NOT NULL THEN 'Result superseded by the user''s correction.'
                         WHEN report.message_id IS NOT NULL THEN 'Subagent report from ' || report.sender || ': ' || m.text
                         ELSE m.text END,
                    w.status IS NULL OR w.status NOT IN ('queued', 'running', 'waiting', 'interrupted'),
                    w.status IS NULL OR w.status NOT IN ('queued', 'interrupted'),
                    coalesce((SELECT max(p.id) FROM messages p WHERE p.bot_id = m.bot_id AND p.id < m.id), 0)
                 FROM messages m
                 LEFT JOIN conversation_work w ON w.message_id = m.id
                 LEFT JOIN memory_superseded_reports r ON r.message_id = m.id
                 LEFT JOIN memory_reports report ON report.message_id = m.id
                 WHERE m.bot_id = ?1 AND NOT EXISTS (
                     SELECT 1 FROM memory_observations o WHERE o.bot_id = m.bot_id
                       AND o.active = 1 AND m.id > o.after_id AND m.id <= o.through_id
                 )
                 ORDER BY m.id",
            )?;
            let rows = query.query_map([key], |row| {
                Ok(HistoricalMessage {
                    id: row.get(0)?,
                    role: row.get(1)?,
                    text: row.get(2)?,
                    settled: row.get(3)?,
                    eligible: row.get(4)?,
                    previous_id: row.get(5)?,
                })
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut snapshot = MemorySnapshot {
            observations,
            messages,
            correction_revision: correction_revision(&tx, bot)?,
        };
        if let Some(through) = activation(&snapshot) {
            tx.execute(
                "UPDATE memory_observations SET active = 1
                 WHERE bot_id = ?1 AND active = 0 AND through_id <= ?2",
                params![key, through],
            )?;
            for item in snapshot
                .observations
                .iter_mut()
                .take_while(|item| item.through <= through)
            {
                item.active = true;
            }
        }
        tx.commit()?;
        Ok(snapshot)
    }

    pub(crate) async fn prepare_observation(
        &self,
        bot: Uuid,
        item: Observation,
        revision: i64,
    ) -> Result<()> {
        self.run(move |db| {
            if correction_revision(&db.connection, bot)? != revision {
                return Ok(());
            }
            db.connection.execute(
                "INSERT INTO memory_observations (bot_id, after_id, through_id, text, active)
                 SELECT ?1, ?2, ?3, ?4, 0
                 WHERE EXISTS (SELECT 1 FROM messages WHERE id = ?3 AND bot_id = ?1)
                   AND NOT EXISTS (
                     SELECT 1 FROM memory_observations WHERE bot_id = ?1 AND after_id < ?3 AND through_id > ?2
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM conversation_work w JOIN messages m ON m.id = w.message_id
                       WHERE m.bot_id = ?1 AND m.id > ?2 AND m.id <= ?3
                         AND w.status IN ('queued', 'running', 'waiting', 'interrupted')
                   )",
                params![bot.as_bytes().as_slice(), item.after, item.through, item.text],
            )?;
            Ok(())
        }).await
    }

    pub(crate) async fn reflect_observations(
        &self,
        bot: Uuid,
        prefix: Vec<Observation>,
        text: String,
    ) -> Result<()> {
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            let current = observations(&tx, bot)?;
            if !prefix.is_empty() && current.windows(prefix.len()).any(|items| items == prefix) {
                let first = prefix.first().expect("reflection covers a nonempty prefix");
                let last = prefix.last().expect("reflection covers a nonempty prefix");
                let key = bot.as_bytes().as_slice();
                tx.execute(
                    "DELETE FROM memory_observations WHERE bot_id = ?1 AND through_id > ?2 AND through_id <= ?3",
                    params![key, first.after, last.through],
                )?;
                tx.execute(
                    "INSERT INTO memory_observations (bot_id, after_id, through_id, text, active)
                     VALUES (?1, ?2, ?3, ?4, 1)",
                    params![key, first.after, last.through, text],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }
}
