mod recurrence;

use anyhow::{Context, Result};
use chrono::{DateTime, LocalResult, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use recurrence::Recurrence;
use rig_ecs::model::Connection as RigConnection;
use rusqlite::{Connection, OptionalExtension, Row, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    History, ReplyOrigin, RestoredConversation, Store, SubagentFailure, events, insert_reply,
    restore_conversation, tools,
};

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    List,
    Create,
    Edit,
    Cancel,
    Enable,
    Disable,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Arguments {
    pub(crate) action: Action,
    /// The plan ID from list, required for edit, cancel, enable, and disable.
    #[schemars(with = "Option<String>")]
    pub(crate) id: Option<Uuid>,
    /// A short name for the work.
    name: Option<String>,
    /// The work to do when the deadline arrives. Include the context needed to do it independently.
    instructions: Option<String>,
    /// The scheduled date and time in YYYY-MM-DDTHH:MM:SS format, in the chosen zone.
    local_time: Option<String>,
    /// The recurring schedule for a new task or the replacement rule for a recurring task.
    recurrence: Option<Recurrence>,
    /// An IANA time zone explicitly requested by the user. Omit it to use the plan's saved zone or UserMemory default.
    time_zone: Option<String>,
    /// A verbatim quote of the latest explicit user request, required for any change.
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
    #[serde(serialize_with = "serialize_occurrence")]
    pub(crate) next_occurrence: Option<DateTime<Utc>>,
    recurrence: Option<Recurrence>,
    enabled: bool,
    pub(crate) running: bool,
    #[serde(skip)]
    anchor: Option<i64>,
    #[serde(skip)]
    active_run: Option<[u8; 16]>,
}

pub(crate) enum Change {
    Arm(Plan),
    Disarm { task: Uuid, run: Option<Uuid> },
}

#[derive(Default)]
pub(crate) struct Trigger {
    pub(crate) next: Option<DateTime<Utc>>,
    pub(crate) run: Option<Run>,
}

pub(crate) struct Finished {
    pub(crate) message: i64,
    pub(crate) change: Option<Change>,
}

pub(crate) struct Run {
    pub(crate) id: Uuid,
    pub(crate) plan: Plan,
    pub(crate) history: Option<RestoredConversation>,
    pub(crate) model: Option<RigConnection>,
}

const COLUMNS: &str = "id, bot_id, name, instructions, time_zone, deadline, running, recurrence, anchor, enabled, active_run";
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
             running INTEGER NOT NULL DEFAULT 0 CHECK (running IN (0, 1)),
             recurrence TEXT,
             anchor INTEGER,
             enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
             active_run BLOB
         );
         CREATE INDEX IF NOT EXISTS scheduled_tasks_by_bot ON scheduled_tasks(bot_id, deadline, id);",
    )?;
    let mut schema = db.prepare("PRAGMA table_info(scheduled_tasks)")?;
    let columns: Vec<String> = schema
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<_>>()?;
    if !columns.iter().any(|column| column == "recurrence") {
        db.execute_batch(
            "ALTER TABLE scheduled_tasks ADD COLUMN recurrence TEXT;
             ALTER TABLE scheduled_tasks ADD COLUMN anchor INTEGER;
             ALTER TABLE scheduled_tasks ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1));
             ALTER TABLE scheduled_tasks ADD COLUMN active_run BLOB;
             UPDATE scheduled_tasks SET deadline = deadline * 1000;",
        )?;
    }
    db.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS scheduled_tasks_by_active_run ON scheduled_tasks(active_run)
         WHERE active_run IS NOT NULL;",
    )
}

fn read(row: &Row<'_>) -> rusqlite::Result<Plan> {
    let deadline = row.get(5)?;
    let enabled: bool = row.get(9)?;
    let next_occurrence = DateTime::from_timestamp_millis(deadline)
        .ok_or(rusqlite::Error::IntegralValueOutOfRange(5, deadline))?;
    let recurrence = row
        .get::<_, Option<String>>(7)?
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                7,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
    Ok(Plan {
        id: Uuid::from_bytes(row.get(0)?),
        bot: Uuid::from_bytes(row.get(1)?),
        name: row.get(2)?,
        instructions: row.get(3)?,
        time_zone: row.get(4)?,
        next_occurrence: enabled.then_some(next_occurrence),
        recurrence,
        enabled,
        running: row.get(6)?,
        anchor: row.get(8)?,
        active_run: row.get(10)?,
    })
}

fn serialize_occurrence<S: serde::Serializer>(
    occurrence: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match occurrence {
        Some(next) if next.timestamp_subsec_millis() == 0 => {
            serializer.serialize_i64(next.timestamp())
        }
        Some(next) => serializer.serialize_f64(next.timestamp_millis() as f64 / 1000.0),
        None => serializer.serialize_none(),
    }
}

fn list(db: &Connection, bot: Option<Uuid>) -> Result<Vec<Plan>> {
    let mut plans = db.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM scheduled_tasks WHERE (?1 IS NULL OR bot_id = ?1) ORDER BY deadline, id"
    ))?;
    Ok(plans
        .query_map([bot.map(|id| *id.as_bytes())], read)?
        .collect::<rusqlite::Result<_>>()?)
}

fn find(db: &Connection, bot: Uuid, id: Uuid) -> Result<Option<Plan>> {
    Ok(db
        .query_row(
            &format!("SELECT {COLUMNS} FROM scheduled_tasks WHERE bot_id = ?1 AND id = ?2"),
            params![bot.as_bytes(), id.as_bytes()],
            read,
        )
        .optional()?)
}

impl Plan {
    pub(crate) fn is_recurring(&self) -> bool {
        self.recurrence.is_some()
    }

    fn next_after(&self, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
        self.recurrence
            .as_ref()
            .zip(self.anchor)
            .and_then(|(rule, anchor)| rule.next_after(now, self.time_zone.parse().ok()?, anchor))
            .context("calculate the next recurring occurrence")
    }

    fn disarm(&self) -> Change {
        Change::Disarm {
            task: self.id,
            run: self.active_run.map(Uuid::from_bytes),
        }
    }

    fn response(&self) -> serde_json::Value {
        let local = self
            .next_occurrence
            .zip(self.time_zone.parse::<Tz>().ok())
            .map(|(next, zone)| next.with_timezone(&zone).to_rfc3339());
        serde_json::json!({"plan": self, "nextLocalOccurrence": local})
    }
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
        }
        if !plan.running && plan.next_occurrence.is_none_or(|next| next > now) {
            continue;
        }
        if plan.recurrence.is_some() {
            let next = plan.next_after(now)?;
            tx.execute(
                "UPDATE scheduled_tasks SET deadline = ?2, running = 0, active_run = NULL WHERE id = ?1",
                params![plan.id.as_bytes(), next.timestamp_millis()],
            )?;
        } else {
            tx.execute(
                "DELETE FROM scheduled_tasks WHERE id = ?1",
                [plan.id.as_bytes()],
            )?;
        }
        changed(&tx, plan.bot)?;
    }
    tx.commit()?;
    Ok(())
}

impl Store {
    pub(crate) async fn scheduled_plans(&self, bot: Option<Uuid>) -> Result<Vec<Plan>> {
        self.run(move |db| list(&db.connection, bot)).await
    }

    pub(crate) async fn cancel_scheduled(&self, bot: Uuid, id: Uuid) -> Result<Option<Change>> {
        let change = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some(plan) = find(&tx, bot, id)?.filter(|plan| plan.recurrence.is_none())
                else {
                    return Ok(None);
                };
                tx.execute("DELETE FROM scheduled_tasks WHERE id = ?1", [id.as_bytes()])?;
                changed(&tx, bot)?;
                tx.commit()?;
                Ok(Some(plan.disarm()))
            })
            .await?;
        if change.is_some() {
            self.events_changed();
        }
        Ok(change)
    }

    pub(crate) async fn toggle_scheduled(
        &self,
        bot: Uuid,
        id: Uuid,
        enabled: bool,
    ) -> Result<Option<(serde_json::Value, Option<Change>)>> {
        let result = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some(mut plan) = find(&tx, bot, id)?.filter(|plan| plan.recurrence.is_some())
                else {
                    return Ok(None);
                };
                if plan.enabled == enabled {
                    return Ok(Some((plan.response(), None)));
                }
                let disarm = plan.disarm();
                plan.enabled = enabled;
                plan.next_occurrence = enabled.then(|| plan.next_after(Utc::now())).transpose()?;
                plan.running = false;
                plan.active_run = None;
                tx.execute(
                    "UPDATE scheduled_tasks SET enabled = ?2, deadline = COALESCE(?3, deadline),
                 running = 0, active_run = NULL WHERE id = ?1",
                    params![
                        id.as_bytes(),
                        enabled,
                        plan.next_occurrence.map(|next| next.timestamp_millis())
                    ],
                )?;
                changed(&tx, bot)?;
                tx.commit()?;
                let output = plan.response();
                let change = if enabled { Change::Arm(plan) } else { disarm };
                Ok(Some((output, Some(change))))
            })
            .await?;
        if matches!(result, Some((_, Some(_)))) {
            self.events_changed();
        }
        Ok(result)
    }

    pub(crate) async fn manage_scheduled(
        &self,
        bot: Uuid,
        args: Arguments,
    ) -> Result<(serde_json::Value, Option<Change>)> {
        use serde_json::json;

        if matches!(
            args.action,
            Action::Cancel | Action::Enable | Action::Disable
        ) {
            let Some(id) = args.id else {
                return Ok((
                    json!({"error": "Identify the plan using its ID from list."}),
                    None,
                ));
            };
            if matches!(args.action, Action::Cancel) {
                return Ok(match self.cancel_scheduled(bot, id).await? {
                    Some(change) => (json!({"cancelled": id}), Some(change)),
                    None => (
                        json!({"error": "Identify a one-time plan from list. Use disable for a recurring plan."}),
                        None,
                    ),
                });
            }
            return Ok(self
                .toggle_scheduled(bot, id, matches!(args.action, Action::Enable))
                .await?
                .unwrap_or_else(|| {
                    (
                        json!({"error": "Identify a recurring plan from list."}),
                        None,
                    )
                }));
        }

        let memory = self.user_memory().clone();
        let (output, change) = self.run(move |db| {
            let now = Utc::now();
            let default_zone = memory.time_zone();
            let error = |message: &str| Ok((json!({"error": message}), None));
            let tx = db.connection.transaction()?;
            if matches!(args.action, Action::List) {
                let plans = list(&tx, Some(bot))?;
                let requested = args.time_zone.as_deref().or(default_zone.as_deref());
                let local_now = requested.and_then(|zone| zone.parse::<Tz>().ok())
                    .map(|zone| now.with_timezone(&zone).to_rfc3339());
                return Ok((json!({"plans": plans, "utcNow": now, "localNow": local_now,
                    "timeZone": requested, "timeZoneRequired": local_now.is_none()}), None));
            }
            let previous = if matches!(args.action, Action::Edit) {
                let Some(plan) = args.id.map(|id| find(&tx, bot, id)).transpose()?.flatten() else {
                    return error("Identify one current plan by its ID from list.");
                };
                if plan.recurrence.is_none() && (plan.running || plan.next_occurrence <= Some(now)) {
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
            let prior_rule = previous.as_ref().and_then(|plan| plan.recurrence.as_ref());
            let timing_changed = args.recurrence.is_some() || args.time_zone.is_some();
            let recurrence = args.recurrence.or_else(|| prior_rule.cloned());
            if let Some(rule) = &recurrence {
                if args.local_time.is_some() || (previous.is_some() && prior_rule.is_none()) {
                    return error("Use recurrence without a one-time date. Create a new task to change a one-time plan into a recurring plan.");
                }
                if let Err(reason) = rule.validate() {
                    return error(reason);
                }
            }
            let enabled = previous.as_ref().is_none_or(|plan| plan.enabled);
            let anchor = recurrence.as_ref().map(|_| previous.as_ref().and_then(|plan| plan.anchor).unwrap_or_else(|| now.timestamp_millis()));
            let next_occurrence = if let Some((rule, anchor)) = recurrence.as_ref().zip(anchor) {
                if !enabled {
                    None
                } else if !timing_changed && let Some(plan) = &previous {
                    plan.next_occurrence
                } else {
                    let Some(next) = rule.next_after(now, zone, anchor) else {
                        return error("The rule has no future occurrence in the selected time zone.");
                    };
                    Some(next)
                }
            } else {
                let next = match args.local_time.as_deref() {
                    Some(local) => match deadline(local, zone) {
                        Ok(next) => next,
                        Err(reason) => return error(reason),
                    },
                    None if args.time_zone.is_none() => match previous.as_ref().and_then(|plan| plan.next_occurrence) {
                        Some(next) => next,
                        None => return error("Provide the requested date and time in that time zone, or a recurrence rule."),
                    },
                    None => return error("Provide the local date and time when changing the time zone."),
                };
                if next <= now {
                    return error("The requested occurrence must be in the future.");
                }
                Some(next)
            };
            let name = args.name.or_else(|| previous.as_ref().map(|plan| plan.name.clone()));
            let instructions = args.instructions.or_else(|| previous.as_ref().map(|plan| plan.instructions.clone()));
            let (Some(name), Some(instructions)) = (name, instructions) else {
                return error("Provide a short task name and instructions for the Run.");
            };
            if name.trim().is_empty() || instructions.trim().is_empty() {
                return error("The task name and instructions must be nonempty.");
            }
            let plan = Plan {
                id: previous.as_ref().map_or_else(Uuid::new_v4, |plan| plan.id), bot,
                name, instructions, time_zone: zone.name().to_owned(), next_occurrence,
                recurrence, enabled, anchor,
                running: previous.as_ref().is_some_and(|plan| plan.running),
                active_run: previous.and_then(|plan| plan.active_run),
            };
            let rule = plan.recurrence.as_ref().map(serde_json::to_string).transpose()?;
            tx.execute(
                "INSERT INTO scheduled_tasks (id, bot_id, name, instructions, time_zone, deadline, recurrence, anchor)
                 VALUES (?1, ?2, ?3, ?4, ?5, COALESCE(?6, 0), ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, instructions = excluded.instructions,
                     time_zone = excluded.time_zone, deadline = COALESCE(?6, deadline), recurrence = excluded.recurrence",
                params![plan.id.as_bytes(), bot.as_bytes(), plan.name, plan.instructions, plan.time_zone,
                    next_occurrence.map(|next| next.timestamp_millis()), rule, anchor],
            )?;
            changed(&tx, bot)?;
            tx.commit()?;
            Ok((plan.response(), Some(Change::Arm(plan))))
        }).await?;
        if change.is_some() {
            self.events_changed();
        }
        Ok((output, change))
    }

    pub(crate) async fn start_scheduled(
        &self,
        bot: Uuid,
        id: Uuid,
        deadline: DateTime<Utc>,
        history: History,
    ) -> Result<Trigger> {
        let trigger = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some(plan) =
                    find(&tx, bot, id)?.filter(|plan| plan.next_occurrence == Some(deadline))
                else {
                    return Ok(Trigger::default());
                };
                let next = plan
                    .recurrence
                    .as_ref()
                    .map(|_| plan.next_after(Utc::now().max(deadline)))
                    .transpose()?;
                if let Some(next) = next {
                    tx.execute(
                        "UPDATE scheduled_tasks SET deadline = ?2 WHERE id = ?1",
                        params![id.as_bytes(), next.timestamp_millis()],
                    )?;
                }
                let run = if plan.running {
                    // A deadline passed while the previous Run was still active.
                    None
                } else {
                    let run_id = Uuid::new_v4();
                    tx.execute(
                        "UPDATE scheduled_tasks SET running = 1, active_run = ?2 WHERE id = ?1",
                        params![id.as_bytes(), run_id.as_bytes()],
                    )?;
                    let history = match history {
                        History::Restore => restore_conversation(&tx, bot)?,
                        History::Live => None,
                    };
                    Some(Run {
                        id: run_id,
                        plan,
                        history,
                        model: db.settings.connection(),
                    })
                };
                if next.is_some() || run.is_some() {
                    changed(&tx, bot)?;
                }
                tx.commit()?;
                Ok(Trigger { next, run })
            })
            .await?;
        if trigger.next.is_some() || trigger.run.is_some() {
            self.events_changed();
        }
        Ok(trigger)
    }

    pub(crate) async fn stop_scheduled_run(&self, bot: Uuid, run: Uuid) -> Result<bool> {
        let stopped = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                // Clearing this exact Run makes a later Report ineligible for publication.
                let updated = tx.execute(
                    "UPDATE scheduled_tasks SET running = 0, active_run = NULL
                     WHERE bot_id = ?1 AND active_run = ?2 AND recurrence IS NOT NULL AND enabled = 1",
                    params![bot.as_bytes(), run.as_bytes()],
                )?;
                if updated == 0 {
                    return Ok(false);
                }
                changed(&tx, bot)?;
                tx.commit()?;
                Ok(true)
            })
            .await?;
        if stopped {
            self.events_changed();
        }
        Ok(stopped)
    }

    pub(crate) async fn finish_scheduled(
        &self,
        run: Uuid,
        text: String,
        failure: Option<SubagentFailure>,
    ) -> Result<Option<Finished>> {
        let committed = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                // A Run gets its own identity so a late Report cannot settle a later occurrence.
                let Some(mut plan) = tx
                    .query_row(
                        &format!("SELECT {COLUMNS} FROM scheduled_tasks WHERE active_run = ?1"),
                        [run.as_bytes()],
                        read,
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
                let now = Utc::now();
                let reschedule = if plan.recurrence.is_some() {
                    // After a wake, a Report can settle before Rig processes an already-due alarm.
                    let next = plan
                        .next_occurrence
                        .filter(|&next| next <= now)
                        .map(|_| plan.next_after(now))
                        .transpose()?;
                    tx.execute(
                        "UPDATE scheduled_tasks SET running = 0, active_run = NULL,
                         deadline = COALESCE(?2, deadline) WHERE id = ?1",
                        params![plan.id.as_bytes(), next.map(|date| date.timestamp_millis())],
                    )?;
                    next
                } else {
                    tx.execute(
                        "DELETE FROM scheduled_tasks WHERE id = ?1",
                        [plan.id.as_bytes()],
                    )?;
                    None
                };
                let bot = plan.bot;
                let name = &plan.name;
                let (_, message) = insert_reply(
                    &tx,
                    bot,
                    format!("Scheduled task **{name}**\n\n{text}"),
                    ReplyOrigin::ScheduledTask,
                )?;
                if let Some(failure) = failure {
                    tools::offer_subagent(&tx, bot, failure)?;
                }
                changed(&tx, bot)?;
                tx.commit()?;
                let change = reschedule.map(|next| {
                    plan.next_occurrence = Some(next);
                    plan.running = false;
                    plan.active_run = None;
                    Change::Arm(plan)
                });
                Ok(Some(Finished { message, change }))
            })
            .await?;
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
    use super::{deadline, initialize, list};
    use chrono::DateTime;
    use chrono_tz::America::New_York;
    use rusqlite::{Connection, params};
    use uuid::Uuid;

    #[test]
    fn one_time_calendar_deadlines_resolve_dst_transitions() {
        let repeated = deadline("2026-11-01T01:30:00", New_York).unwrap();
        assert_eq!(repeated.to_rfc3339(), "2026-11-01T05:30:00+00:00");
        assert!(deadline("2026-03-08T02:30:00", New_York).is_err());
    }

    #[test]
    fn existing_one_time_deadlines_keep_their_occurrence_on_upgrade() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE scheduled_tasks (
                id BLOB PRIMARY KEY, bot_id BLOB, name TEXT, instructions TEXT,
                time_zone TEXT, deadline INTEGER, running INTEGER
             );",
        )
        .unwrap();
        let id = Uuid::new_v4();
        let bot = Uuid::new_v4();
        let deadline = 1_900_000_000;
        db.execute(
            "INSERT INTO scheduled_tasks VALUES (?1, ?2, 'Parcel', 'Check the parcel', 'Etc/UTC', ?3, 0)",
            params![id.as_bytes(), bot.as_bytes(), deadline],
        ).unwrap();
        initialize(&db).unwrap();
        initialize(&db).unwrap();
        let plans = list(&db, Some(bot)).unwrap();
        assert_eq!(plans[0].id, id);
        assert_eq!(
            plans[0].next_occurrence,
            DateTime::from_timestamp_secs(deadline)
        );
        assert!(plans[0].enabled);
        assert!(plans[0].recurrence.is_none());
    }
}
