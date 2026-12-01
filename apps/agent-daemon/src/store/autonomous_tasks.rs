//! Durable authorization and limits for Scheduled Tasks created from Bot duties.

use anyhow::{Result, ensure};
use chrono::{NaiveDate, Utc};
use rig_ecs::model::Connection as Model;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::{Store, user_message_text};
use crate::duties;

/// Disabled plans count toward the limit until they are deleted.
pub(super) const MAX_TASKS: u32 = 3;
/// Planning, Actions, Subagents, approval reviews and retries share this daily allowance.
const DAILY_MODEL_TOKENS: u64 = 200_000;

pub(crate) struct Planning {
    pub(crate) bot: Uuid,
    pub(crate) revision: i64,
    pub(crate) evidence: String,
    pub(crate) time_zone: Option<String>,
    pub(crate) model: Model,
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS bot_autonomous_tasks_disabled (
             bot_id BLOB PRIMARY KEY NOT NULL REFERENCES bots(id) ON DELETE CASCADE
         );
         CREATE TABLE IF NOT EXISTS bot_duty_revisions (
             message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
             bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             evidence TEXT NOT NULL,
             planning_state INTEGER NOT NULL DEFAULT 0 CHECK (planning_state IN (0, 1, 2))
         );
         CREATE INDEX IF NOT EXISTS bot_duty_revisions_by_bot
             ON bot_duty_revisions(bot_id, message_id DESC);
         CREATE TABLE IF NOT EXISTS bot_autonomous_model_budget (
             bot_id BLOB PRIMARY KEY NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             day TEXT NOT NULL,
             reserved INTEGER NOT NULL CHECK (reserved >= 0)
         );",
    )
}

pub(super) fn save_duties(db: &Connection, bot: Uuid, update: duties::Update) -> Result<()> {
    ensure!(
        update.source.bot == bot,
        "duty source belongs to another Bot"
    );
    ensure!(
        !update.evidence.is_empty()
            && user_message_text(db, update.source)?
                .is_some_and(|text| text.contains(&update.evidence)),
        "duty evidence is absent from the user message"
    );
    db.execute(
        "UPDATE bots SET duties = ?2 WHERE id = ?1",
        params![bot.as_bytes(), update.duties],
    )?;
    db.execute(
        "INSERT INTO bot_duty_revisions (message_id, bot_id, evidence) VALUES (?1, ?2, ?3)
         ON CONFLICT(message_id) DO NOTHING",
        params![update.source.message_id, bot.as_bytes(), update.evidence],
    )?;
    Ok(())
}

pub(super) fn approval_text(
    db: &Connection,
    source: crate::approvals::Source,
) -> Result<Option<String>> {
    use crate::approvals::Source;

    match source {
        Source::User(source) => Ok(user_message_text(db, source)?),
        Source::Duties(source) => Ok(db
            .query_row(
                "SELECT evidence FROM bot_duty_revisions WHERE bot_id = ?1 AND message_id = ?2",
                params![source.bot.as_bytes(), source.message_id],
                |row| row.get(0),
            )
            .optional()?),
    }
}

/// Check the switch and saved-task cap under the same lock used to insert a plan.
pub(super) fn eligible(db: &Connection, bot: Uuid) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM bots WHERE id = ?1)
           AND NOT EXISTS(SELECT 1 FROM bot_autonomous_tasks_disabled WHERE bot_id = ?1)
           AND (SELECT count(*) FROM scheduled_autonomous_tasks o
                JOIN scheduled_tasks t ON t.id = o.task_id WHERE t.bot_id = ?1) < ?2",
        params![bot.as_bytes(), MAX_TASKS],
        |row| row.get(0),
    )?)
}

pub(super) fn latest(db: &Connection, bot: Uuid) -> Result<Option<(i64, String, u8)>> {
    Ok(db
        .query_row(
            "SELECT message_id, evidence, planning_state FROM bot_duty_revisions
         WHERE bot_id = ?1 ORDER BY message_id DESC LIMIT 1",
            [bot.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}

impl Store {
    /// Claim one planning call per saved duty revision when a Conversation turn completes.
    pub(crate) async fn claim_autonomous_planning(&self, bot: Uuid) -> Result<Option<Planning>> {
        let memory = self.user_memory().clone();
        self.run(move |db| {
            let Some(model) = db.settings.connection() else {
                return Ok(None);
            };
            let tx = db.connection.transaction()?;
            if !eligible(&tx, bot)? {
                return Ok(None);
            }
            let Some((revision, evidence, 0)) = latest(&tx, bot)? else {
                return Ok(None);
            };
            tx.execute(
                "UPDATE bot_duty_revisions SET planning_state = 1 WHERE message_id = ?1",
                [revision],
            )?;
            tx.commit()?;
            Ok(Some(Planning {
                bot,
                revision,
                evidence,
                time_zone: memory.time_zone(),
                model,
            }))
        })
        .await
    }

    /// Charge before dispatch, including requests whose usage is missing or whose response fails.
    pub(crate) fn reserve_autonomous_tokens(&self, bot: Uuid, tokens: u64) -> Result<bool> {
        let db = self.0.lock().expect("SQLite connection lock poisoned");
        reserve(&db.connection, bot, Utc::now().date_naive(), tokens)
    }

    pub(crate) async fn approval_source_text(
        &self,
        source: crate::approvals::Source,
    ) -> Result<Option<String>> {
        self.run(move |db| approval_text(&db.connection, source))
            .await
    }
}

fn reserve(db: &Connection, bot: Uuid, day: NaiveDate, tokens: u64) -> Result<bool> {
    if tokens > DAILY_MODEL_TOKENS {
        return Ok(false);
    }
    // A clock correction cannot reopen a previously charged day.
    Ok(db.execute(
        "INSERT INTO bot_autonomous_model_budget (bot_id, day, reserved)
         SELECT ?1, ?2, ?3 WHERE EXISTS(SELECT 1 FROM bots WHERE id = ?1)
         ON CONFLICT(bot_id) DO UPDATE SET day = max(day, excluded.day),
             reserved = CASE WHEN day < excluded.day THEN excluded.reserved ELSE reserved + excluded.reserved END
         WHERE day < excluded.day OR reserved + excluded.reserved <= ?4",
        params![bot.as_bytes(), day.to_string(), tokens, DAILY_MODEL_TOKENS],
    )? != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_share_a_durable_budget_and_reset_on_the_next_utc_day() {
        let db = Connection::open_in_memory().unwrap();
        Store::initialize(&db).unwrap();
        let bot = Uuid::new_v4();
        db.execute(
            "INSERT INTO bots (id, name) VALUES (?1, 'Release Bot')",
            [bot.as_bytes()],
        )
        .unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 7, 1).unwrap();
        assert!(reserve(&db, bot, day, 3).unwrap());
        assert!(reserve(&db, bot, day, DAILY_MODEL_TOKENS - 3).unwrap());
        assert!(!reserve(&db, bot, day, 1).unwrap());
        assert!(!reserve(&db, bot, day.pred_opt().unwrap(), 1).unwrap());
        assert!(reserve(&db, bot, day.succ_opt().unwrap(), 1).unwrap());
        assert!(!reserve(&db, Uuid::new_v4(), day, 1).unwrap());
    }
}
