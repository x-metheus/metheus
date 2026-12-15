//! Durable authorization and limits for Scheduled Tasks created from Bot duties.

use anyhow::{Result, ensure};
use chrono::{NaiveDate, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::{Store, user_message_text};
use crate::duties;
use crate::settings::ModelAdmissionSnapshot;

/// Disabled plans count toward the limit until they are deleted.
pub(super) const MAX_TASKS: u32 = 3;
/// Planning, Actions, Subagents, approval reviews and retries share this daily allowance.
const DAILY_MODEL_TOKENS: u64 = 200_000;

pub struct Planning {
    pub bot: Uuid,
    pub revision: i64,
    pub evidence: String,
    pub time_zone: Option<String>,
    pub model: ModelAdmissionSnapshot,
}

fn current_duties(db: &Connection, bot: Uuid) -> Result<String> {
    Ok(db.query_row(
        "SELECT COALESCE(duties, '') FROM bots WHERE id = ?1",
        [bot.as_bytes()],
        |row| row.get(0),
    )?)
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
    // Another reply may have committed since the tool previewed these changes.
    let duties = update
        .apply(&current_duties(db, bot)?)
        .map_err(anyhow::Error::msg)?;
    db.execute(
        "UPDATE bots SET duties = NULLIF(?2, '') WHERE id = ?1",
        params![bot.as_bytes(), duties],
    )?;
    // A removal supersedes older proposals but authorizes no new work of its own.
    let planning_state = if update
        .changes
        .iter()
        .all(|change| matches!(change, duties::Change::Remove { .. }))
    {
        2 // already planned
    } else {
        0 // pending
    };
    db.execute(
        "INSERT INTO bot_duty_revisions (message_id, bot_id, evidence, planning_state)
         VALUES (?1, ?2, ?3, ?4)
         -- Resumed work keeps the same source message as its interrupted Turn.
         ON CONFLICT(message_id) DO UPDATE SET
             evidence = excluded.evidence, planning_state = excluded.planning_state",
        params![
            update.source.message_id,
            bot.as_bytes(),
            update.evidence,
            planning_state
        ],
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
    /// Preview a tool call without saving anything before the reply completes.
    pub fn check_duties(&self, update: &duties::Update) -> Result<(), &'static str> {
        let current = self
            .db
            .checkout()
            .and_then(|db| current_duties(&db.connection, update.source.bot))
            .map_err(|_| "Could not load the current duties.")?;
        update.apply(&current).map(drop)
    }

    /// Claim one planning call per saved duty revision when a Conversation turn completes.
    pub(crate) async fn claim_autonomous_planning(&self, bot: Uuid) -> Result<Option<Planning>> {
        let memory = self.user_memory().clone();
        self.run(move |db| {
            let Some(model) = db.settings.admission_snapshot() else {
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
    pub fn reserve_autonomous_tokens(&self, bot: Uuid, tokens: u64) -> Result<bool> {
        let db = self.db.checkout()?;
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
        let db = crate::store::schema::open_in_memory().unwrap();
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
