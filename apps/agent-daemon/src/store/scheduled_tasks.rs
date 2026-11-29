use anyhow::Result;
use chrono::{DateTime, LocalResult, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use rig_ecs::model::Connection as RigConnection;
use rusqlite::{Connection, OptionalExtension, Row, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    History, ReplyOrigin, RestoredConversation, Store, events, insert_reply, restore_conversation,
};

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    List,
    Create,
    Edit,
    Cancel,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Arguments {
    pub(crate) action: Action,
    /// The plan ID from list, required for edit and cancel.
    #[schemars(with = "Option<String>")]
    pub(crate) id: Option<Uuid>,
    /// A short name for the work.
    name: Option<String>,
    /// The work to do when the deadline arrives. Include the context needed to do it independently.
    instructions: Option<String>,
    /// The scheduled date and time in YYYY-MM-DDTHH:MM:SS format, in the chosen zone.
    local_time: Option<String>,
    /// An IANA time zone explicitly requested by the user. Omit it to use the plan's saved zone or UserMemory default.
    time_zone: Option<String>,
    /// A verbatim quote of the latest explicit user request, required to create, edit, or cancel a plan.
    pub(crate) evidence: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Plan {
    pub(crate) id: Uuid,
    #[serde(skip)]
    pub(crate) bot: Uuid,
    pub(crate) name: String,
    pub(crate) instructions: String,
    pub(crate) time_zone: String,
    #[serde(with = "chrono::serde::ts_seconds")]
    pub(crate) next_occurrence: DateTime<Utc>,
    pub(crate) running: bool,
}

pub(crate) enum Change {
    Arm(Plan),
    Cancel(Uuid),
}

pub(crate) struct Run {
    pub(crate) plan: Plan,
    pub(crate) history: Option<RestoredConversation>,
    pub(crate) model: Option<RigConnection>,
}

const COLUMNS: &str = "id, bot_id, name, instructions, time_zone, deadline, running";
const ZONE_REQUIRED: &str = "Ask the user which IANA time zone to use, such as Europe/Paris.";

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_tasks (
             id BLOB PRIMARY KEY NOT NULL,
             bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             name TEXT NOT NULL,
             instructions TEXT NOT NULL,
             time_zone TEXT NOT NULL,
             deadline INTEGER NOT NULL,
             running INTEGER NOT NULL DEFAULT 0 CHECK (running IN (0, 1))
         );
         CREATE INDEX IF NOT EXISTS scheduled_tasks_by_bot ON scheduled_tasks(bot_id, deadline, id);",
    )
}

fn read(row: &Row<'_>) -> rusqlite::Result<Plan> {
    let deadline = row.get(5)?;
    Ok(Plan {
        id: Uuid::from_bytes(row.get(0)?),
        bot: Uuid::from_bytes(row.get(1)?),
        name: row.get(2)?,
        instructions: row.get(3)?,
        time_zone: row.get(4)?,
        next_occurrence: DateTime::from_timestamp_secs(deadline)
            .ok_or(rusqlite::Error::IntegralValueOutOfRange(5, deadline))?,
        running: row.get(6)?,
    })
}

fn list(db: &Connection, bot: Option<Uuid>) -> Result<Vec<Plan>> {
    let mut plans = db.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM scheduled_tasks WHERE (?1 IS NULL OR bot_id = ?1) ORDER BY deadline, id"
    ))?;
    Ok(plans
        .query_map([bot.map(|id| *id.as_bytes())], read)?
        .collect::<rusqlite::Result<_>>()?)
}

fn changed(db: &Connection, bot: Uuid) -> Result<()> {
    events::append(db, bot, "scheduled_tasks", "null".to_owned())?;
    Ok(())
}

pub(super) fn restart(db: &mut Connection, now: DateTime<Utc>) -> Result<()> {
    let tx = db.transaction()?;
    for plan in list(&tx, None)? {
        if plan.running {
            insert_reply(
                &tx,
                plan.bot,
                format!(
                    "Scheduled task **{}** was interrupted when the Agent Daemon restarted.",
                    plan.name
                ),
                ReplyOrigin::ScheduledTask,
            )?;
        } else if plan.next_occurrence > now {
            continue;
        }
        tx.execute(
            "DELETE FROM scheduled_tasks WHERE id = ?1",
            [plan.id.as_bytes()],
        )?;
        changed(&tx, plan.bot)?;
    }
    tx.commit()?;
    Ok(())
}

impl Store {
    pub(crate) async fn scheduled_plans(&self, bot: Option<Uuid>) -> Result<Vec<Plan>> {
        self.run(move |db| list(&db.connection, bot)).await
    }

    pub(crate) async fn cancel_scheduled(&self, bot: Uuid, id: Uuid) -> Result<bool> {
        let deleted = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let deleted = tx.execute(
                    "DELETE FROM scheduled_tasks WHERE bot_id = ?1 AND id = ?2",
                    params![bot.as_bytes(), id.as_bytes()],
                )? != 0;
                if deleted {
                    changed(&tx, bot)?;
                }
                tx.commit()?;
                Ok(deleted)
            })
            .await?;
        if deleted {
            self.events_changed();
        }
        Ok(deleted)
    }

    pub(crate) async fn manage_scheduled(
        &self,
        bot: Uuid,
        args: Arguments,
    ) -> Result<(serde_json::Value, Option<Change>)> {
        use serde_json::json;

        if matches!(args.action, Action::Cancel) {
            let Some(id) = args.id else {
                return Ok((
                    json!({"error": "Identify the plan using its ID from list."}),
                    None,
                ));
            };
            return if self.cancel_scheduled(bot, id).await? {
                Ok((json!({"cancelled": id}), Some(Change::Cancel(id))))
            } else {
                Ok((
                    json!({"error": "No plan with that ID belongs to this Bot."}),
                    None,
                ))
            };
        }

        let memory = self.user_memory().clone();
        let (output, change) = self.run(move |db| {
            let now = Utc::now();
            let default_zone = memory.time_zone();
            let error = |message: &str| Ok((json!({"error": message}), None));
            let tx = db.connection.transaction()?;
            let plans = list(&tx, Some(bot))?;
            if matches!(args.action, Action::List) {
                let requested = args.time_zone.as_deref().or(default_zone.as_deref());
                let local_now = requested.and_then(|zone| zone.parse::<Tz>().ok())
                    .map(|zone| now.with_timezone(&zone).to_rfc3339());
                return Ok((json!({"plans": plans, "utcNow": now, "localNow": local_now,
                    "timeZone": requested, "timeZoneRequired": local_now.is_none()}), None));
            }
            let previous = if matches!(args.action, Action::Edit) {
                let Some(plan) = plans.into_iter().find(|plan| Some(plan.id) == args.id) else {
                    return error("Identify one current plan by its ID from list.");
                };
                if plan.running || plan.next_occurrence <= now {
                    return error("This one-time plan has no future occurrence to edit. Use work_status and redirect_work to correct its active Run.");
                }
                Some(plan)
            } else {
                None
            };
            let zone_name = args.time_zone.as_deref()
                .or_else(|| previous.as_ref().map(|plan| plan.time_zone.as_str()))
                .or(default_zone.as_deref());
            let Some(zone) = zone_name.and_then(|zone| zone.parse::<Tz>().ok()) else {
                return error(ZONE_REQUIRED);
            };
            let next_occurrence = match args.local_time.as_deref() {
                Some(local) => match deadline(local, zone) {
                    Ok(next) => next,
                    Err(reason) => return error(reason),
                },
                None if args.time_zone.is_none() => match &previous {
                    Some(plan) => plan.next_occurrence,
                    None => return error("Provide the requested date and time in that time zone."),
                },
                None => return error("Provide the local date and time when changing the time zone."),
            };
            if next_occurrence <= now {
                return error("The requested occurrence must be in the future.");
            }
            let name = args.name.or_else(|| previous.as_ref().map(|plan| plan.name.clone()));
            let instructions = args.instructions.or_else(|| previous.as_ref().map(|plan| plan.instructions.clone()));
            let (Some(name), Some(instructions)) = (name, instructions) else {
                return error("Provide a short task name and instructions for the Run.");
            };
            if name.trim().is_empty() || instructions.trim().is_empty() {
                return error("The task name and instructions must be nonempty.");
            }
            let plan = Plan {
                id: previous.map_or_else(Uuid::new_v4, |plan| plan.id), bot,
                name, instructions, time_zone: zone.name().to_owned(), next_occurrence, running: false,
            };
            tx.execute(
                "INSERT INTO scheduled_tasks (id, bot_id, name, instructions, time_zone, deadline)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, instructions = excluded.instructions,
                     time_zone = excluded.time_zone, deadline = excluded.deadline",
                params![plan.id.as_bytes(), bot.as_bytes(), plan.name, plan.instructions, plan.time_zone, next_occurrence.timestamp()],
            )?;
            changed(&tx, bot)?;
            tx.commit()?;
            let output = json!({"plan": plan, "nextLocalOccurrence": next_occurrence.with_timezone(&zone).to_rfc3339()});
            Ok((output, Some(Change::Arm(plan))))
        }).await?;
        if change.is_some() {
            self.events_changed();
        }
        Ok((output, change))
    }

    pub(crate) async fn start_scheduled(
        &self,
        id: Uuid,
        deadline: DateTime<Utc>,
        history: History,
    ) -> Result<Option<Run>> {
        let run = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some(plan) = tx
                    .query_row(
                        &format!(
                            "UPDATE scheduled_tasks SET running = 1
                    WHERE id = ?1 AND deadline = ?2 AND running = 0 RETURNING {COLUMNS}"
                        ),
                        params![id.as_bytes(), deadline.timestamp()],
                        read,
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
                let history = match history {
                    History::Restore => restore_conversation(&tx, plan.bot)?,
                    History::Live => None,
                };
                let model = db.settings.connection();
                changed(&tx, plan.bot)?;
                tx.commit()?;
                Ok(Some(Run {
                    plan,
                    history,
                    model,
                }))
            })
            .await?;
        if run.is_some() {
            self.events_changed();
        }
        Ok(run)
    }

    pub(crate) async fn finish_scheduled(&self, id: Uuid, text: String) -> Result<Option<i64>> {
        let committed = self.run(move |db| {
            let tx = db.connection.transaction()?;
            let Some((bot, name)) = tx.query_row(
                "DELETE FROM scheduled_tasks WHERE id = ?1 AND running = 1 RETURNING bot_id, name",
                [id.as_bytes()], |row| Ok((Uuid::from_bytes(row.get(0)?), row.get::<_, String>(1)?)),
            ).optional()? else {
                return Ok(None);
            };
            let (_, message) = insert_reply(
                &tx, bot, format!("Scheduled task **{name}**\n\n{text}"), ReplyOrigin::ScheduledTask,
            )?;
            changed(&tx, bot)?;
            tx.commit()?;
            Ok(Some(message))
        }).await?;
        if committed.is_some() {
            self.events_changed();
        }
        Ok(committed)
    }
}

fn deadline(local: &str, zone: Tz) -> Result<DateTime<Utc>, &'static str> {
    let time = NaiveDateTime::parse_from_str(local, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(local, "%Y-%m-%dT%H:%M"))
        .map_err(
            |_| "Use a local date and time in YYYY-MM-DDTHH:MM:SS format without an offset.",
        )?;
    match zone.from_local_datetime(&time) {
        LocalResult::Single(time) => Ok(time.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, second) => Ok(first.min(second).with_timezone(&Utc)),
        LocalResult::None => Err(
            "That local time does not exist in the selected time zone. Ask the user for another time.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::deadline;
    use chrono_tz::America::New_York;

    #[test]
    fn one_time_calendar_deadlines_resolve_dst_transitions() {
        let repeated = deadline("2026-11-01T01:30:00", New_York).unwrap();
        assert_eq!(repeated.to_rfc3339(), "2026-11-01T05:30:00+00:00");
        assert!(deadline("2026-03-08T02:30:00", New_York).is_err());
    }
}
