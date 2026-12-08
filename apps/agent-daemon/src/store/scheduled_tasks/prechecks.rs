//! Durable Precheck configuration, snapshots, and stage transitions.

use anyhow::Result;
use metheus_protocol::ProblemBody;
use rig_ecs::model::Connection as RigConnection;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::run_inputs::{self, Attempt, TriggerInput};
use super::{Release, Run, Stage, Task, action_stage, activate_run, changed, find, release_plan};
use crate::precheck::{Definition, Finding, Observation};
use crate::shutdown::Shutdown;
use crate::store::{Database, History, Store, ToolStatus, tools};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PrecheckInput {
    pub(crate) task: Task,
    pub(crate) definition: Definition,
    revision: Uuid,
    previous: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trigger: Option<TriggerInput>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct RunInput {
    #[serde(flatten)]
    pub(super) check: PrecheckInput,
    // The plan's baseline can change when its Precheck is edited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure: Option<FailureFinding>,
}

impl From<PrecheckInput> for RunInput {
    fn from(check: PrecheckInput) -> Self {
        Self {
            check,
            observed: None,
            failure: None,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct FailureFinding {
    problem: ProblemBody,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rerun: bool,
}

pub(crate) struct Completion {
    pub(crate) action: Option<Run>,
    pub(crate) release: Release,
}

pub(super) fn recover_detached(
    tx: &Transaction<'_>,
    model: Option<RigConnection>,
) -> Result<Vec<Run>> {
    let interrupted = tx
        .prepare(
            "SELECT r.bot_id, r.input, r.id FROM scheduled_precheck_runs r
             LEFT JOIN scheduled_tasks t ON r.task_id = t.id WHERE t.id IS NULL",
        )?
        .query_map([], |row| {
            let (bot, input) = read_input(row)?;
            Ok((bot, input, Uuid::from_bytes(row.get(2)?)))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut reruns = Vec::new();
    for (bot, mut input, run) in interrupted {
        if let Some(failure) = input.failure.as_mut().filter(|failure| !failure.rerun) {
            // A confirmed Precheck retry can fail after its one-time plan was removed.
            failure.rerun = true;
            clear(tx, run)?;
            let mut task = input.check.task.clone();
            task.instructions = Attempt {
                trigger: None,
                rerun: true,
            }
            .brief(task.instructions, true);
            let id = Uuid::new_v4();
            let stage = resume(tx, id, bot, input, &task, model.clone())?;
            reruns.push(Run {
                id,
                bot,
                task,
                stage,
            });
        } else {
            tools::interrupt_scheduled_run(tx, bot, Some(run), &input.check.task.name)?;
            clear(tx, run)?;
        }
    }
    Ok(reruns)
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
                trigger: None,
            })
        },
    )?;
    let input = RunInput::from(input);
    insert(db, run, bot, &input)?;
    Ok(Stage::Precheck(input.check.definition))
}

pub(super) fn interrupted(db: &Connection, run: Uuid) -> Result<Option<RunInput>> {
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
    task: &Task,
    model: Option<RigConnection>,
) -> Result<Stage> {
    input.check.task = task.clone();
    insert(db, run, bot, &input)?;
    let finding = if let Some(failure) = input.failure {
        Finding::Failure {
            problem: failure.problem,
        }
    } else if let Some(current) = input.observed {
        input
            .check
            .definition
            .finding(input.check.previous, current)?
    } else {
        return Ok(Stage::Precheck(input.check.definition));
    };
    action_stage(db, bot, History::Restore, model, Some(finding))
}

impl RunInput {
    pub(super) fn failed(&self) -> bool {
        self.failure.is_some()
    }
}

fn insert(db: &Connection, run: Uuid, bot: Uuid, input: &RunInput) -> Result<()> {
    let stage = if input.observed.is_some() || input.failed() {
        "action"
    } else {
        "precheck"
    };
    db.execute(
        "INSERT INTO scheduled_precheck_runs VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            run.as_bytes(),
            bot.as_bytes(),
            input.check.task.id.as_bytes(),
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

pub(super) fn action_owner(db: &Connection, run: Uuid) -> Result<Option<(Uuid, RunInput)>> {
    load(db, run, "action")
}

fn load(db: &Connection, run: Uuid, stage: &str) -> Result<Option<(Uuid, RunInput)>> {
    Ok(db
        .query_row(
            "SELECT bot_id, input FROM scheduled_precheck_runs WHERE id = ?1 AND stage = ?2",
            params![run.as_bytes(), stage],
            read_input,
        )
        .optional()?)
}

fn read_input(row: &Row<'_>) -> rusqlite::Result<(Uuid, RunInput)> {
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
    mut input: PrecheckInput,
) -> Result<Option<Run>> {
    let task = &input.task;
    if let Some(plan) = find(db, bot, task.id)? {
        if !plan.enabled || plan.running {
            return Ok(None);
        }
        let attempt = Attempt {
            trigger: input.trigger.take(),
            rerun: false,
        };
        activate_run(db, task.id, id, &attempt)?;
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
    let input = RunInput::from(input);
    insert(db, id, bot, &input)?;
    Ok(Some(Run {
        id,
        bot,
        task: input.check.task,
        stage: Stage::Precheck(input.check.definition),
    }))
}

impl Store {
    /// Check that a queued Precheck has not been cancelled before dispatch.
    pub(crate) fn precheck_is_active(&self, run: Uuid) -> Result<bool> {
        let db = self.db.lock().expect("SQLite connection lock poisoned");
        Ok(is_checking(&db.connection, run, None)?)
    }

    /// Recheck durable eligibility at Rig's Action spawn gate.
    pub(crate) fn precheck_action_is_active(&self, run: Uuid) -> Result<bool> {
        let db = self.db.lock().expect("SQLite connection lock poisoned");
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
    let Some((bot, mut input)) = load(&tx, run, "precheck")? else {
        return Ok(None);
    };
    let check = &mut input.check;
    let finding = match observation {
        Ok(current) if Some(current.as_str()) != check.previous.as_deref() => {
            // A retry keeps its original baseline. It cannot overwrite a newer observation or an edited check.
            tx.execute(
                "UPDATE scheduled_prechecks SET observed = ?4 WHERE task_id = ?1 AND revision = ?2 AND observed IS ?3",
                params![check.task.id.as_bytes(), check.revision.as_bytes(), check.previous, current],
            )?;
            let finding = check
                .definition
                .finding(check.previous.clone(), current.clone())?;
            input.observed = Some(current);
            tools::finish_precheck_attempt(&tx, bot, run, ToolStatus::Completed)?;
            Some(finding)
        }
        Err(problem) => {
            if let Some(attempt) = run_inputs::load(&tx, run)? {
                check.trigger = attempt.trigger;
            }
            tools::offer_precheck(&tx, bot, run, check.clone(), problem.clone())?;
            input.failure = Some(FailureFinding {
                problem: problem.clone(),
                rerun: false,
            });
            Some(Finding::Failure { problem })
        }
        Ok(_) => None,
    };
    if let Some(finding) = finding {
        tx.execute(
            "UPDATE scheduled_precheck_runs SET stage = 'action', input = ?2 WHERE id = ?1",
            params![run.as_bytes(), serde_json::to_string(&input)?],
        )?;
        let stage = action_stage(&tx, bot, history, db.settings.connection(), Some(finding))?;
        tx.commit()?;
        return Ok(Some(Completion {
            action: Some(Run {
                id: run,
                bot,
                task: input.check.task,
                stage,
            }),
            release: Release::default(),
        }));
    }
    let plan = find(&tx, bot, input.check.task.id)?
        .filter(|plan| plan.active_run == Some(*run.as_bytes()));
    tools::finish_precheck_attempt(&tx, bot, run, ToolStatus::Completed)?;
    clear(&tx, run)?;
    let release = plan
        .map(|plan| release_plan(&tx, plan, db.settings.connection(), shutdown))
        .transpose()?
        .unwrap_or_default();
    changed(&tx, bot)?;
    tx.commit()?;
    Ok(Some(Completion {
        action: None,
        release,
    }))
}
