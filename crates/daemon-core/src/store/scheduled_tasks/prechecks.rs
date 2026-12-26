//! Durable Precheck configuration, snapshots, and stage transitions.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Release, Run, Stage, Task, action_stage, active_plan, changed, release_plan};
use crate::precheck::{Definition, Finding, Observation};
use crate::settings::ModelAdmissionSnapshot;
use crate::shutdown::Shutdown;
use crate::store::{Database, History, Store, recovery};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RunInput {
    task: Task,
    definition: Definition,
    revision: Uuid,
    previous: Option<String>,
    // An Action must keep the original observation even if the plan is edited.
    observation: Option<Observation>,
}

impl RunInput {
    pub(super) fn into_action(self) -> Option<(Task, bool)> {
        Some((self.task, self.observation?.is_err()))
    }

    fn into_run(
        self,
        db: &Connection,
        bot: Uuid,
        id: Uuid,
        history: History,
        model: Option<ModelAdmissionSnapshot>,
    ) -> Result<Run> {
        let stage = if let Some(observation) = self.observation {
            let finding = match observation {
                Ok(current) => self.definition.finding(self.previous, current)?,
                Err(problem) => Finding::Failure { problem },
            };
            action_stage(db, bot, id, history, model, Some(finding))?
        } else {
            Stage::Precheck(self.definition)
        };
        Ok(Run {
            id,
            bot,
            task: self.task,
            stage,
        })
    }
}

pub(crate) struct Completion {
    pub(crate) action: Option<Run>,
    pub(crate) release: Release,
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
    task: Task,
    definition: Definition,
) -> Result<Run> {
    let (revision, previous) = db.query_row(
        "SELECT revision, observed FROM scheduled_prechecks WHERE task_id = ?1",
        [task.id.as_bytes()],
        |row| Ok((Uuid::from_bytes(row.get(0)?), row.get(1)?)),
    )?;
    let input = RunInput {
        task,
        definition,
        revision,
        previous,
        observation: None,
    };
    insert(db, run, bot, &input)?;
    Ok(Run {
        id: run,
        bot,
        task: input.task,
        stage: Stage::Precheck(input.definition),
    })
}

pub(super) fn load(db: &Connection, run: Uuid) -> Result<Option<RunInput>> {
    Ok(db
        .query_row(
            "SELECT input FROM scheduled_precheck_runs WHERE id = ?1",
            [run.as_bytes()],
            |row| from_column(row, 0),
        )
        .optional()?)
}

pub(super) fn resume(
    db: &Connection,
    run: Uuid,
    bot: Uuid,
    mut input: RunInput,
    task: Task,
    model: Option<ModelAdmissionSnapshot>,
) -> Result<Run> {
    input.task = task;
    insert(db, run, bot, &input)?;
    input.into_run(db, bot, run, History::Restore, model)
}

fn insert(db: &Connection, run: Uuid, bot: Uuid, input: &RunInput) -> Result<()> {
    let stage = if input.observation.is_some() {
        "action"
    } else {
        "precheck"
    };
    db.execute(
        "INSERT INTO scheduled_precheck_runs VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            run.as_bytes(),
            bot.as_bytes(),
            input.task.id.as_bytes(),
            serde_json::to_string(input)?,
            stage,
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

pub(super) fn clear(db: &Connection, run: Uuid) -> rusqlite::Result<()> {
    db.execute(
        "DELETE FROM scheduled_precheck_runs WHERE id = ?1",
        [run.as_bytes()],
    )?;
    Ok(())
}

impl Store {
    /// Check that a queued Precheck has not been cancelled before dispatch.
    pub fn precheck_is_active(&self, run: Uuid) -> Result<bool> {
        let db = self.db.checkout()?;
        Ok(is_checking(&db.connection, run, None)?)
    }

    pub(crate) async fn complete_precheck(
        &self,
        run: Uuid,
        observation: Observation,
        history: History,
    ) -> Result<Option<Completion>> {
        let shutdown = self.shutdown().clone();
        let completed = self
            .run(move |db| complete(db, run, observation, history, &shutdown))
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
    shutdown: &Shutdown,
) -> Result<Option<Completion>> {
    if shutdown.requested() {
        return Ok(None);
    }
    let tx = db.connection.transaction()?;
    let Some(mut input) = load(&tx, run)?.filter(|input| input.observation.is_none()) else {
        return Ok(None);
    };
    let Some(plan) = active_plan(&tx, run)? else {
        return Ok(None);
    };
    let bot = plan.bot;
    if let Ok(current) = &observation {
        if Some(current.as_str()) == input.previous.as_deref() {
            if plan.is_ongoing() {
                recovery::clear_scheduled_failures(
                    &tx,
                    bot,
                    plan.id,
                    chrono::Utc::now().timestamp_millis(),
                )?;
            }
            clear(&tx, run)?;
            let release = release_plan(&tx, plan, &db.settings, shutdown)?;
            changed(&tx, bot)?;
            tx.commit()?;
            return Ok(Some(Completion {
                action: None,
                release,
            }));
        }
        // A retry cannot overwrite a newer observation or an edited check.
        tx.execute(
            "UPDATE scheduled_prechecks SET observed = ?4 WHERE task_id = ?1 AND revision = ?2 AND observed IS ?3",
            params![plan.id.as_bytes(), input.revision.as_bytes(), input.previous, current],
        )?;
    }
    input.observation = Some(observation);
    tx.execute(
        "UPDATE scheduled_precheck_runs SET stage = 'action', input = ?2 WHERE id = ?1",
        params![run.as_bytes(), serde_json::to_string(&input)?],
    )?;
    let action = input.into_run(&tx, bot, run, history, db.settings.admission_snapshot())?;
    tx.commit()?;
    Ok(Some(Completion {
        action: Some(action),
        release: Release::default(),
    }))
}
