//! Durable Precheck configuration, snapshots, and stage transitions.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ActionRun, Release, Run, Stage, Task, changed, find, release_plan};
use crate::precheck::{Definition, Observation};
use crate::store::{
    Database, History, ReplyOrigin, Store, ToolStatus, restore_conversation, settle_reply, tools,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PrecheckInput {
    pub(crate) task: Task,
    pub(crate) definition: Definition,
    revision: Uuid,
    previous: Option<String>,
}

pub(crate) struct Completion {
    pub(crate) action: Option<Run>,
    pub(crate) release: Release,
    pub(crate) published: bool,
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_prechecks (
             task_id BLOB PRIMARY KEY NOT NULL REFERENCES scheduled_tasks(id) ON DELETE CASCADE,
             revision BLOB NOT NULL,
             definition TEXT NOT NULL,
             observed TEXT
         );
         CREATE TABLE IF NOT EXISTS scheduled_precheck_runs (
             id BLOB PRIMARY KEY NOT NULL,
             bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             task_id BLOB NOT NULL UNIQUE,
             input TEXT NOT NULL,
             stage TEXT NOT NULL CHECK (stage IN ('precheck', 'action'))
         );",
    )
}

pub(super) fn restart(db: &rusqlite::Transaction<'_>) -> Result<()> {
    for row in db
        .prepare(
            "SELECT r.bot_id, r.input FROM scheduled_precheck_runs r
         LEFT JOIN scheduled_tasks t ON r.task_id = t.id WHERE t.id IS NULL",
        )?
        .query_map([], read_input)?
    {
        let (bot, input) = row?;
        settle_reply(
            db,
            bot,
            &format!(
                "Scheduled task **{}** was interrupted when the Agent Daemon restarted.",
                input.task.name
            )
            .into(),
            ReplyOrigin::InterruptedScheduledTask,
            None,
        )?;
    }
    db.execute("DELETE FROM scheduled_precheck_runs", [])?;
    Ok(())
}

pub(super) fn from_column<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    index: usize,
) -> rusqlite::Result<T> {
    serde_json::from_str(row.get_ref(index)?.as_str()?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

pub(super) fn configure(
    db: &Connection,
    task: Uuid,
    definition: Option<&Definition>,
) -> Result<()> {
    match definition {
        Some(definition) => db.execute(
            "INSERT INTO scheduled_prechecks (task_id, revision, definition, observed)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(task_id) DO UPDATE SET
             revision = excluded.revision, definition = excluded.definition, observed = excluded.observed",
            params![
                task.as_bytes(),
                Uuid::new_v4().as_bytes(),
                serde_json::to_string(definition)?,
                definition.initial_value().map_err(anyhow::Error::msg)?,
            ],
        )?,
        None => db.execute("DELETE FROM scheduled_prechecks WHERE task_id = ?1", [task.as_bytes()])?,
    };
    Ok(())
}

pub(super) fn admit(
    db: &Connection,
    run: Uuid,
    bot: Uuid,
    task: &Task,
    definition: Definition,
) -> Result<Stage> {
    let input = db.query_row(
        "SELECT revision, observed FROM scheduled_prechecks WHERE task_id = ?1",
        [task.id.as_bytes()],
        |row| {
            Ok(PrecheckInput {
                task: task.clone(),
                definition,
                revision: Uuid::from_bytes(row.get(0)?),
                previous: row.get(1)?,
            })
        },
    )?;
    insert(db, run, bot, &input)?;
    Ok(Stage::Precheck(input.definition))
}

fn insert(db: &Connection, run: Uuid, bot: Uuid, input: &PrecheckInput) -> Result<()> {
    db.execute(
        "INSERT INTO scheduled_precheck_runs VALUES (?1, ?2, ?3, ?4, 'precheck')",
        params![
            run.as_bytes(),
            bot.as_bytes(),
            input.task.id.as_bytes(),
            serde_json::to_string(input)?
        ],
    )?;
    Ok(())
}

pub(crate) fn is_checking(db: &Connection, run: Uuid, bot: Option<Uuid>) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM scheduled_precheck_runs
         WHERE id = ?1 AND stage = 'precheck' AND (?2 IS NULL OR bot_id = ?2))",
        params![run.as_bytes(), bot.as_ref().map(Uuid::as_bytes)],
        |row| row.get(0),
    )
}

pub(super) fn action_owner(db: &Connection, run: Uuid) -> Result<Option<(Uuid, PrecheckInput)>> {
    load(db, run, "action")
}

fn load(db: &Connection, run: Uuid, stage: &str) -> Result<Option<(Uuid, PrecheckInput)>> {
    Ok(db
        .query_row(
            "SELECT bot_id, input FROM scheduled_precheck_runs WHERE id = ?1 AND stage = ?2",
            params![run.as_bytes(), stage],
            read_input,
        )
        .optional()?)
}

fn read_input(row: &Row<'_>) -> rusqlite::Result<(Uuid, PrecheckInput)> {
    Ok((Uuid::from_bytes(row.get(0)?), from_column(row, 1)?))
}

pub(super) fn clear(db: &Connection, run: Uuid) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM scheduled_precheck_runs WHERE id = ?1",
        [run.as_bytes()],
    )?;
    Ok(())
}

pub(super) fn cancel(db: &Connection, bot: Uuid, run: Uuid) -> Result<()> {
    clear(db, run)?;
    tools::finish_precheck_attempt(db, bot, run, ToolStatus::Cancelled)?;
    Ok(())
}

pub(super) fn is_detached(db: &Connection, bot: Uuid, run: Uuid) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM scheduled_precheck_runs r
         LEFT JOIN scheduled_tasks t ON t.id = r.task_id
         WHERE r.id = ?1 AND r.bot_id = ?2 AND t.id IS NULL)",
        params![run.as_bytes(), bot.as_bytes()],
        |row| row.get(0),
    )
}

pub(crate) fn retry(
    db: &Connection,
    id: Uuid,
    bot: Uuid,
    input: PrecheckInput,
) -> Result<Option<Run>> {
    let task = &input.task;
    if let Some(plan) = find(db, bot, task.id)? {
        if !plan.enabled || plan.running {
            return Ok(None);
        }
        db.execute(
            "UPDATE scheduled_tasks SET running = 1, active_run = ?2 WHERE id = ?1",
            params![task.id.as_bytes(), id.as_bytes()],
        )?;
        changed(db, bot)?;
    } else if task.recurring
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduled_precheck_runs WHERE task_id = ?1)",
            [task.id.as_bytes()],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(None);
    }
    insert(db, id, bot, &input)?;
    Ok(Some(Run {
        id,
        bot,
        task: input.task,
        stage: Stage::Precheck(input.definition),
    }))
}

impl Store {
    /// Check that a queued Precheck has not been cancelled before dispatch.
    pub(crate) fn precheck_is_active(&self, run: Uuid) -> Result<bool> {
        let db = self.0.lock().expect("SQLite connection lock poisoned");
        Ok(is_checking(&db.connection, run, None)?)
    }

    /// Recheck durable eligibility at Rig's Action spawn gate.
    pub(crate) fn precheck_action_is_active(&self, run: Uuid) -> Result<bool> {
        let db = self.0.lock().expect("SQLite connection lock poisoned");
        Ok(db.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduled_precheck_runs WHERE id = ?1 AND stage = 'action')",
            [run.as_bytes()],
            |row| row.get(0),
        )?)
    }

    pub(crate) async fn complete_precheck(
        &self,
        run: Uuid,
        observation: Observation,
        history: History,
    ) -> Result<Option<Completion>> {
        let completed = self
            .run(move |db| complete(db, run, observation, history))
            .await?;
        if completed.is_some() {
            self.events_changed();
        }
        Ok(completed)
    }
}

fn complete(
    db: &mut Database,
    run: Uuid,
    observation: Observation,
    history: History,
) -> Result<Option<Completion>> {
    let tx = db.connection.transaction()?;
    let Some((bot, input)) = load(&tx, run, "precheck")? else {
        return Ok(None);
    };
    if let Some(current) = observation
        .as_ref()
        .ok()
        .filter(|current| Some(current.as_str()) != input.previous.as_deref())
    {
        // A retry keeps its original baseline. It cannot overwrite a newer observation or an edited check.
        tx.execute(
            "UPDATE scheduled_prechecks SET observed = ?4 WHERE task_id = ?1 AND revision = ?2 AND observed IS ?3",
            params![input.task.id.as_bytes(), input.revision.as_bytes(), input.previous, current],
        )?;
        tx.execute(
            "UPDATE scheduled_precheck_runs SET stage = 'action' WHERE id = ?1",
            [run.as_bytes()],
        )?;
        tools::finish_precheck_attempt(&tx, bot, run, ToolStatus::Completed)?;
        let history = match history {
            History::Restore => restore_conversation(&tx, bot)?,
            History::Live => None,
        };
        let finding = input.definition.finding(input.previous, current.clone())?;
        tx.commit()?;
        return Ok(Some(Completion {
            action: Some(Run {
                id: run,
                bot,
                task: input.task,
                stage: Stage::Action(Box::new(ActionRun {
                    history,
                    model: db.settings.connection(),
                    finding: Some(finding),
                })),
            }),
            release: Release::default(),
            published: false,
        }));
    }
    let plan =
        find(&tx, bot, input.task.id)?.filter(|plan| plan.active_run == Some(*run.as_bytes()));
    clear(&tx, run)?;
    let published = if let Err(reason) = observation {
        settle_reply(
            &tx,
            bot,
            &format!(
                "Scheduled task **{}**\n\nPrecheck failed: {reason} Use Retry in Conversation activity to run this check again.",
                input.task.name,
            ).into(),
            ReplyOrigin::BackgroundFailure,
            None,
        )?;
        tools::offer_precheck(&tx, bot, run, input, reason)?;
        true
    } else {
        tools::finish_precheck_attempt(&tx, bot, run, ToolStatus::Completed)?;
        false
    };
    let release = plan
        .map(|plan| release_plan(&tx, plan, db.settings.connection()))
        .transpose()?
        .unwrap_or_default();
    changed(&tx, bot)?;
    tx.commit()?;
    Ok(Some(Completion {
        action: None,
        release,
        published,
    }))
}
