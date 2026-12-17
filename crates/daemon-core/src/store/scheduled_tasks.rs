#[cfg(test)]
mod autonomous_tests;
#[cfg(test)]
mod event_tests;
pub mod events;
mod pauses;
mod pending;
#[cfg(test)]
mod precheck_tests;
pub(crate) mod prechecks;
mod recurrence;
mod reporting;
mod run_inputs;
pub(crate) mod webhooks;

use anyhow::{Context, Result};
use chrono::{DateTime, LocalResult, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use events::{Event, EventData, EventTrigger, Registration};
use metheus_protocol::{NotificationDestination, Problem, ProblemBody};
use recurrence::Recurrence;
use run_inputs::{Attempt, Recheck, TriggerInput};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

use super::bot_computer::Pauses;
pub(crate) use pending::WebhookPendingFull;
pub(super) use reporting::{FindingScope, findings_reply};
pub use reporting::{INVALID_FINDINGS, Published, Report};

#[cfg(test)]
use super::SubagentFailure;
use super::recovery::{self, ReceiptOwner, ScheduledRunFailure, SettingsShortcut};
use super::{
    History, ReplyOrigin, RestoredConversation, Store,
    autonomous_tasks::{self, DutyRevisionId},
    events as conversation_events, notifications, restore_conversation, settle_reply,
};
use crate::execution_scope::{ExecutionScope, PermissionMode, ReportingMode, TaskRequest};
use crate::logging::{ActivityKind, TerminalStatus};
use crate::mcp::resources::Authorization as ResourceAuthorization;
use crate::precheck::{Definition, Finding};
use crate::settings::ModelAdmissionSnapshot;
use crate::shutdown::Shutdown;
use crate::store::work::{self, TurnFailure, UserMessageSource};

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    List,
    ListMcpResources,
    Create,
    Edit,
    Cancel,
    Delete,
    Enable,
    Disable,
}

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Arguments {
    pub action: Action,
    /// Plan ID from list for edit, cancel, delete, enable or disable.
    #[schemars(with = "Option<String>")]
    pub(crate) id: Option<Uuid>,
    /// Short name. Required on create.
    name: Option<String>,
    /// Self-contained Run brief. Required on create.
    instructions: Option<String>,
    /// Model-free change check. The first observation is a finding without a baseline. Omit on edit to keep.
    precheck: Option<Definition>,
    /// Remove the Precheck on edit.
    clear_precheck: Option<bool>,
    /// Omit time settings with an event Trigger. Omit Trigger and timing on edit to keep them.
    pub trigger: Option<EventTrigger>,
    /// MCP Connection ID for list_mcp_resources.
    #[schemars(with = "Option<String>")]
    pub connection: Option<Uuid>,
    #[serde(skip)]
    #[schemars(skip)]
    pub resource_authorization: Option<ResourceAuthorization>,
    /// One-time local date and time (YYYY-MM-DDTHH:MM:SS).
    local_time: Option<String>,
    /// Use local HH:MM:SS for calendar rules. Intervals first fire one interval after creation.
    recurrence: Option<Recurrence>,
    /// User-requested IANA zone. Defaults to the saved plan zone, then UserMemory.
    time_zone: Option<String>,
    /// Omit on edit to keep. Default on create is every_action. For new_findings, include the user's finding criteria in instructions.
    reporting_mode: Option<ReportingMode>,
    /// Omit on edit to keep. Default on create is normal.
    permission_mode: Option<PermissionMode>,
    /// Verbatim quote of the current explicit user request. Required except for list.
    pub evidence: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "ScheduledTask", rename_all = "camelCase")]
pub struct Plan {
    pub(crate) id: Uuid,
    #[serde(skip)]
    pub(crate) bot: Uuid,
    pub(crate) name: String,
    pub(crate) instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    precheck: Option<Definition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    time_zone: Option<String>,
    #[serde(flatten)]
    event: Option<EventSchedule>,
    pub(crate) reporting_mode: ReportingMode,
    pub(crate) permission_mode: PermissionMode,
    #[serde(skip)]
    request: Option<TaskRequest>,
    #[serde(serialize_with = "serialize_occurrence")]
    #[cfg_attr(feature = "specta", specta(type = Option<specta_typescript::Number>))]
    pub next_occurrence: Option<DateTime<Utc>>,
    recurrence: Option<Recurrence>,
    enabled: bool,
    pub(crate) running: bool,
    #[serde(skip)]
    anchor: Option<i64>,
    #[serde(skip)]
    active_run: Option<[u8; 16]>,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
struct EventSchedule {
    trigger: EventTrigger,
    #[serde(skip)]
    revision: Uuid,
}

pub enum Change {
    Arm(Box<Plan>),
    Disarm { task: Uuid, run: Option<Uuid> },
}

#[derive(Default)]
pub struct Trigger {
    pub(crate) next: Option<DateTime<Utc>>,
    pub run: Option<Run>,
}

pub(crate) enum EventAdmission {
    ShuttingDown,
    Rejected,
    Pending,
    Started(Run),
}

#[derive(Default)]
pub(crate) struct Release {
    pub(crate) change: Option<Change>,
    pub(crate) run: Option<Run>,
}

pub(crate) struct Finished {
    pub(crate) published: Option<Published>,
    pub(crate) release: Release,
}

pub struct Run {
    pub id: Uuid,
    pub bot: Uuid,
    pub task: Task,
    pub stage: Stage,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Task {
    pub id: Uuid,
    pub name: String,
    /// The model brief, including any untrusted trigger data.
    pub instructions: String,
    /// Original plan text for destination selection, before composing the brief.
    #[serde(default)]
    pub saved_instructions: String,
    pub recurring: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    after_handback: bool,
    #[serde(default)]
    pub(crate) reporting_mode: ReportingMode,
    #[serde(default)]
    pub(crate) permission_mode: PermissionMode,
    #[serde(default)]
    request: Option<TaskRequest>,
}

impl Task {
    /// Bind the task snapshot to the admitted Run before dispatch.
    pub fn execution(&self, run: Uuid) -> ExecutionScope {
        ExecutionScope {
            task: self.id,
            run,
            mode: self.permission_mode,
            request: self.request,
            reporting_mode: self.reporting_mode,
            precheck_failure: false,
            after_handback: self.after_handback,
        }
    }
}

pub enum Stage {
    Precheck(Definition),
    Action(Box<ActionRun>),
}

pub struct ActionRun {
    pub history: Option<RestoredConversation>,
    pub model: Option<ModelAdmissionSnapshot>,
    pub finding: Option<Finding>,
    pub completed_effects: Vec<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ScheduledTasksList {
    plans: Vec<Plan>,
    failures: Vec<ScheduledRunFailure>,
}

const COLUMNS: &str = "id, bot_id, name, instructions, time_zone, deadline, running, recurrence, anchor, enabled, active_run,
    EXISTS (SELECT 1 FROM scheduled_task_new_findings_mode WHERE task_id = scheduled_tasks.id),
    (SELECT definition FROM scheduled_prechecks WHERE task_id = scheduled_tasks.id),
    read_only, request_message_id, event_trigger, event_revision, duty_revision_id";
const ZONE_REQUIRED: &str = "Ask the user which IANA time zone to use, such as Europe/Paris.";

fn read(row: &Row<'_>) -> rusqlite::Result<Plan> {
    let deadline = row.get(5)?;
    let enabled: bool = row.get(9)?;
    let request = match row.get::<_, Option<i64>>(17)? {
        Some(id) => Some(TaskRequest::Duties(DutyRevisionId(id))),
        None => row.get::<_, Option<i64>>(14)?.map(TaskRequest::Message),
    };
    let autonomous = matches!(request, Some(TaskRequest::Duties(_)));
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
    let event = match row.get_ref(15)? {
        rusqlite::types::ValueRef::Null => None,
        _ => Some(EventSchedule {
            trigger: prechecks::from_column(row, 15)?,
            revision: Uuid::from_bytes(row.get(16)?),
        }),
    };
    Ok(Plan {
        id: Uuid::from_bytes(row.get(0)?),
        bot: Uuid::from_bytes(row.get(1)?),
        name: row.get(2)?,
        instructions: row.get(3)?,
        time_zone: if event.is_none() {
            Some(row.get(4)?)
        } else {
            None
        },
        next_occurrence: (enabled && event.is_none()).then_some(next_occurrence),
        event,
        recurrence,
        enabled,
        running: row.get(6)?,
        anchor: row.get(8)?,
        active_run: row.get(10)?,
        reporting_mode: if autonomous || row.get(11)? {
            ReportingMode::NewFindings
        } else {
            ReportingMode::EveryAction
        },
        precheck: match row.get_ref(12)? {
            rusqlite::types::ValueRef::Null => None,
            _ => Some(prechecks::from_column(row, 12)?),
        },
        permission_mode: if autonomous || row.get(13)? {
            PermissionMode::ReadOnly
        } else {
            PermissionMode::Normal
        },
        request,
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
    fn is_ongoing(&self) -> bool {
        self.recurrence.is_some() || self.event.is_some()
    }

    fn trigger_authorized(&self, db: &Connection) -> Result<bool> {
        match self.event.as_ref().map(|event| &event.trigger) {
            Some(EventTrigger::McpResource {
                connection,
                scope_revision,
                uri,
            }) => match scope_revision {
                Some(scope) => super::mcp::resource_can_resume(db, *connection, *scope, uri),
                None => Ok(false),
            },
            _ => Ok(true),
        }
    }

    pub(crate) fn registration(&self) -> Option<Registration> {
        let event = self.event.as_ref().filter(|_| self.enabled)?;
        Some(Registration {
            bot: self.bot,
            task: self.id,
            revision: event.revision,
            trigger: event.trigger.clone(),
        })
    }

    fn task(&self) -> Task {
        Task {
            id: self.id,
            name: self.name.clone(),
            instructions: self.instructions.clone(),
            saved_instructions: self.instructions.clone(),
            recurring: self.is_ongoing(),
            after_handback: false,
            reporting_mode: self.reporting_mode,
            permission_mode: self.permission_mode,
            request: self.request,
        }
    }

    fn next_after(&self, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
        self.recurrence
            .as_ref()
            .zip(self.anchor)
            .and_then(|(rule, anchor)| {
                rule.next_after(now, self.time_zone.as_deref()?.parse().ok()?, anchor)
            })
            .context("calculate the next recurring occurrence")
    }

    fn trigger_changed(&self, previous: &Self) -> bool {
        self.event.as_ref().map(|event| event.revision)
            != previous.event.as_ref().map(|event| event.revision)
            || self.recurrence != previous.recurrence
            || self.time_zone != previous.time_zone
            || (!self.is_ongoing() && self.next_occurrence != previous.next_occurrence)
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
            .zip(
                self.time_zone
                    .as_deref()
                    .and_then(|zone| zone.parse::<Tz>().ok()),
            )
            .map(|(next, zone)| next.with_timezone(&zone).to_rfc3339());
        serde_json::json!({"plan": self, "nextLocalOccurrence": local})
    }
}

pub(super) fn changed(db: &Connection, bot: Uuid) -> Result<()> {
    conversation_events::append(db, bot, "scheduled_tasks", "null".to_owned())?;
    Ok(())
}

pub(super) fn run_is_active(db: &Connection, bot: Uuid, run: Uuid) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (SELECT 1 FROM scheduled_tasks WHERE bot_id = ?1 AND active_run = ?2)
             OR EXISTS (SELECT 1 FROM scheduled_precheck_runs WHERE bot_id = ?1 AND id = ?2)",
        params![bot.as_bytes(), run.as_bytes()],
        |row| row.get(0),
    )
}

pub(crate) fn execution_authorized(
    db: &Connection,
    bot: Uuid,
    scope: ExecutionScope,
) -> Result<bool> {
    let Some(plan) = find(db, bot, scope.task)? else {
        // A confirmed retry of a failed one-time Precheck can outlive its plan.
        return Ok(prechecks::is_detached(db, bot, scope.run)?);
    };
    Ok(plan.enabled
        && plan.active_run == Some(*scope.run.as_bytes())
        && plan.request == scope.request
        && plan.permission_mode == scope.mode
        && plan.trigger_authorized(db)?)
}

fn record_interrupted_run(
    tx: &Transaction<'_>,
    bot: Uuid,
    run: Uuid,
    task: Task,
    now: DateTime<Utc>,
) -> Result<()> {
    let problem = crate::activity_problems::problem(
        Problem::ScheduledRunInterrupted,
        "The Agent Daemon restarted before the Run could finish, and the Run could not rerun.",
    );
    record_terminal_failure(tx, bot, run, &task, now, &problem)
}

fn record_terminal_failure(
    tx: &Transaction<'_>,
    bot: Uuid,
    run: Uuid,
    task: &Task,
    now: DateTime<Utc>,
    problem: &ProblemBody,
) -> Result<()> {
    let failure = ScheduledRunFailure {
        task: task.id,
        run,
        task_name: Some(task.name.clone()),
        problem: problem.clone(),
        failed_at: Some(now.timestamp_millis()),
        deleted_one_time_plan: !task.recurring,
        settings_shortcut: SettingsShortcut::for_problem(&problem.problem),
    };
    recovery::clear_effect_receipts(tx, bot, ReceiptOwner::ScheduledRun(run))?;
    recovery::record_scheduled_failure(tx, bot, &failure)?;
    notifications::append_actionable_failure(tx, bot, NotificationDestination::ScheduledTasks)
}

fn restart(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    model: Option<ModelAdmissionSnapshot>,
    handback: Option<Uuid>,
    pauses: &Pauses,
) -> Result<Vec<Run>> {
    let eligible = |bot| handback.map_or_else(|| !pauses.holds(bot), |target| target == bot);
    let mut reruns = prechecks::recover_detached(tx, model.clone(), eligible, handback.is_some())?;
    let mut recheck_pending = HashSet::new();
    for plan in list(tx, handback)? {
        let due = handback.is_none() && plan.next_occurrence.is_some_and(|next| next <= now);
        if !plan.running && !due {
            continue;
        }
        if due && plan.recurrence.is_some() {
            tx.execute(
                "UPDATE scheduled_tasks SET deadline = ?2 WHERE id = ?1",
                params![plan.id.as_bytes(), plan.next_after(now)?.timestamp_millis()],
            )?;
        }
        // An accepted one-time Trigger is durable even if we restart between
        // handback and dispatch. Unaccepted deadlines still expire offline.
        if !plan.is_ongoing() && !plan.running && pending::exists(tx, plan.id)? {
            continue;
        }
        if plan.running && !eligible(plan.bot) {
            continue;
        }
        if let Some(id) = plan.active_run.map(Uuid::from_bytes) {
            // The one rerun may be spent, but the accepted batch behind it
            // still crossed handback. Keep that fact until this transaction
            // admits the batch, even after clearing the old active_run_input.
            if plan.enabled
                && let Some(attempt) = run_inputs::load(tx, id)?
            {
                if attempt.recheck == Some(Recheck::RunAndPending) {
                    recheck_pending.insert(plan.id);
                }
                if let Some(run) = rerun(tx, &plan, id, attempt, model.clone(), handback.is_some())?
                {
                    reruns.push(run);
                    changed(tx, plan.bot)?;
                    continue;
                }
            }
            record_interrupted_run(tx, plan.bot, id, plan.task(), now)?;
            prechecks::clear(tx, id)?;
        } else if plan.running {
            record_interrupted_run(tx, plan.bot, Uuid::new_v4(), plan.task(), now)?;
        }
        if plan.is_ongoing() {
            tx.execute(
                "UPDATE scheduled_tasks SET running = 0, active_run = NULL, active_run_input = NULL
                 WHERE id = ?1",
                [plan.id.as_bytes()],
            )?;
        } else {
            tx.execute(
                "DELETE FROM scheduled_tasks WHERE id = ?1",
                [plan.id.as_bytes()],
            )?;
        }
        changed(tx, plan.bot)?;
    }
    // Explicit handback admits pending work in resume_scheduled instead.
    if handback.is_none() {
        let plans = tx
            .prepare(&format!(
                "SELECT {COLUMNS} FROM scheduled_tasks WHERE enabled = 1 AND running = 0
                 AND EXISTS (SELECT 1 FROM scheduled_pending_triggers WHERE task_id = scheduled_tasks.id)"
            ))?
            .query_map([], read)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for plan in plans {
            let admission = pauses.admission(plan.bot);
            let admission = if admission == Admission::Ready && recheck_pending.contains(&plan.id) {
                Admission::Handback
            } else {
                admission
            };
            if let Some(run) = admit_pending(tx, &plan, model.clone(), admission)? {
                changed(tx, plan.bot)?;
                reruns.push(run);
            }
        }
    }
    Ok(reruns)
}

impl Store {
    pub async fn scheduled_plans(&self, bot: Option<Uuid>) -> Result<Vec<Plan>> {
        self.run(move |db| list(&db.connection, bot)).await
    }

    pub async fn scheduled_tasks_list(&self, bot: Uuid) -> Result<ScheduledTasksList> {
        self.run(move |db| {
            Ok(ScheduledTasksList {
                plans: list(&db.connection, Some(bot))?,
                failures: recovery::scheduled_run_failures(&db.connection, bot)?,
            })
        })
        .await
    }

    /// Arm confirmation for the completed effects of an Action before its next attempt.
    pub fn prepare_scheduled_action_retry(&self, bot: Uuid, run: Uuid) -> Result<Vec<String>> {
        let db = self.db.checkout()?;
        let owner = ReceiptOwner::ScheduledRun(run);
        let receipts = recovery::effect_receipts(&db.connection, bot, owner)?;
        recovery::require_completed_effect_confirmation(&db.connection, bot, owner)?;
        Ok(recovery::completed_effect_labels(receipts))
    }

    /// At startup, admit interrupted Runs first, then Triggers for idle tasks.
    pub async fn recover_scheduled(&self) -> Result<Vec<Run>> {
        let runs = self
            .run(|db| {
                let tx = db.connection.transaction()?;
                let runs = restart(
                    &tx,
                    Utc::now(),
                    db.settings.admission_snapshot(),
                    None,
                    &db.scheduled_pauses,
                )?;
                tx.commit()?;
                Ok(runs)
            })
            .await?;
        self.events_changed();
        Ok(runs)
    }

    pub async fn delete_scheduled(&self, bot: Uuid, id: Uuid) -> Result<Option<Change>> {
        self.remove_scheduled(bot, id, Action::Delete).await
    }

    async fn remove_scheduled(
        &self,
        bot: Uuid,
        id: Uuid,
        action: Action,
    ) -> Result<Option<Change>> {
        let live = self.live.clone();
        let change = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some(plan) = find(&tx, bot, id)?
                    .filter(|plan| matches!(action, Action::Delete) || !plan.is_ongoing())
                else {
                    return Ok(None);
                };
                let finished = stop_action(&tx, bot, plan.active_run.map(Uuid::from_bytes))?;
                tx.execute("DELETE FROM scheduled_tasks WHERE id = ?1", [id.as_bytes()])?;
                changed(&tx, bot)?;
                tx.commit()?;
                live.report_consumed(bot, &finished);
                Ok(Some(plan.disarm()))
            })
            .await?;
        if change.is_some() {
            self.events_changed();
        }
        Ok(change)
    }

    pub async fn toggle_scheduled(
        &self,
        bot: Uuid,
        id: Uuid,
        enabled: bool,
    ) -> Result<Option<(serde_json::Value, Option<Change>)>> {
        let live = self.live.clone();
        let result = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some(mut plan) = find(&tx, bot, id)?.filter(Plan::is_ongoing) else {
                    return Ok(None);
                };
                if plan.enabled == enabled {
                    return Ok(Some((plan.response(), None)));
                }
                let disarm = plan.disarm();
                let finished = stop_action(&tx, bot, plan.active_run.map(Uuid::from_bytes))?;
                if !enabled {
                    pending::clear(&tx, id)?;
                }
                plan.enabled = enabled;
                plan.next_occurrence = (enabled && plan.recurrence.is_some())
                    .then(|| plan.next_after(Utc::now()))
                    .transpose()?;
                if let Some(event) = &mut plan.event {
                    event.revision = Uuid::new_v4();
                }
                plan.running = false;
                plan.active_run = None;
                tx.execute(
                    "UPDATE scheduled_tasks SET enabled = ?2, deadline = COALESCE(?3, deadline),
                     running = 0, active_run = NULL, active_run_input = NULL, event_revision = ?4
                     WHERE id = ?1",
                    params![
                        id.as_bytes(),
                        enabled,
                        plan.next_occurrence.map(|next| next.timestamp_millis()),
                        plan.event.as_ref().map(|event| *event.revision.as_bytes()),
                    ],
                )?;
                changed(&tx, bot)?;
                tx.commit()?;
                live.report_consumed(bot, &finished);
                let output = plan.response();
                let change = if enabled {
                    Change::Arm(Box::new(plan))
                } else {
                    disarm
                };
                Ok(Some((output, Some(change))))
            })
            .await?;
        if matches!(result, Some((_, Some(_)))) {
            self.events_changed();
        }
        Ok(result)
    }

    pub async fn manage_scheduled(
        &self,
        bot: Uuid,
        args: Arguments,
        source: Option<UserMessageSource>,
    ) -> Result<(serde_json::Value, Option<Change>)> {
        self.save_scheduled(bot, args, source, None).await
    }

    /// Persist a proposal admitted from a claimed, still-current duty revision.
    pub(crate) async fn create_autonomous_task(
        &self,
        bot: Uuid,
        revision: DutyRevisionId,
        args: Arguments,
    ) -> Result<Option<Change>> {
        if !matches!(args.action, Action::Create) || args.id.is_some() {
            return Ok(None);
        }
        Ok(self
            .save_scheduled(bot, args, None, Some(revision))
            .await?
            .1)
    }

    async fn save_scheduled(
        &self,
        bot: Uuid,
        args: Arguments,
        source: Option<UserMessageSource>,
        autonomous_revision: Option<DutyRevisionId>,
    ) -> Result<(serde_json::Value, Option<Change>)> {
        use serde_json::json;

        if matches!(
            args.action,
            Action::Cancel | Action::Delete | Action::Enable | Action::Disable
        ) {
            let Some(id) = args.id else {
                return Ok((
                    json!({"error": "Identify the plan using its ID from list."}),
                    None,
                ));
            };
            if matches!(args.action, Action::Cancel | Action::Delete) {
                let (key, instruction) = match args.action {
                    Action::Delete => ("deleted", "Identify one current plan by its ID from list."),
                    _ => (
                        "cancelled",
                        "Identify a one-time plan from list. Use disable or delete for an ongoing plan.",
                    ),
                };
                return Ok(match self.remove_scheduled(bot, id, args.action).await? {
                    Some(change) => (json!({(key): id}), Some(change)),
                    None => (json!({"error": instruction}), None),
                });
            }
            return Ok(self
                .toggle_scheduled(bot, id, matches!(args.action, Action::Enable))
                .await?
                .unwrap_or_else(|| {
                    (
                        json!({"error": "Identify an ongoing plan from list."}),
                        None,
                    )
                }));
        }

        let memory = self.user_memory().clone();
        let shutdown = self.shutdown().clone();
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
            if matches!(args.action, Action::ListMcpResources) {
                return error("Use the MCP resource discovery result to select a resource.");
            }
            if let Some(EventTrigger::McpResource { connection, scope_revision, .. }) = &args.trigger {
                let Some(authorization) = args.resource_authorization.as_ref().filter(|authorization| {
                    authorization.connection() == *connection && Some(authorization.scope_revision()) == *scope_revision
                }) else {
                    return error("Select an available resource from the chosen MCP Connection.");
                };
                if !super::mcp::resource_authorized(&tx, authorization)? {
                    return error("The MCP Connection changed. Select the resource again.");
                }
            }
            let previous = if matches!(args.action, Action::Edit) {
                let Some(plan) = args.id.map(|id| find(&tx, bot, id)).transpose()?.flatten() else {
                    return error("Identify one current plan by its ID from list.");
                };
                if !plan.is_ongoing() && (plan.running || plan.next_occurrence <= Some(now)) {
                    return error("This one-time plan has no future occurrence to edit. Use work_status and redirect_work to correct its active Run.");
                }
                Some(plan)
            } else {
                None
            };
            // Shutdown can start while a proposal is waiting for the SQLite lock.
            if autonomous_revision.is_some() && shutdown.requested() {
                return error("Autonomous task creation is unavailable during shutdown.");
            }
            if let Some(revision) = autonomous_revision
                && (!autonomous_tasks::eligible(&tx, bot)?
                    || !matches!(autonomous_tasks::latest(&tx, bot)?, Some((current, _, 1)) if current == revision))
            {
                return error("Autonomous task creation is unavailable for this duty.");
            }
            let request = autonomous_revision.map(TaskRequest::Duties)
                .or_else(|| previous.as_ref().and_then(|plan| plan.request));
            let autonomous = matches!(request, Some(TaskRequest::Duties(_)));
            let Timing { time_zone, next_occurrence, recurrence, anchor, event } =
                match Timing::resolve(&args, previous.as_ref(), default_zone.as_deref(), now) {
                    Ok(timing) => timing,
                    Err(reason) => return error(reason),
                };
            let enabled = previous.as_ref().is_none_or(|plan| plan.enabled);
            let name = args.name.or_else(|| previous.as_ref().map(|plan| plan.name.clone()));
            let instructions = args.instructions.or_else(|| previous.as_ref().map(|plan| plan.instructions.clone()));
            let (Some(name), Some(instructions)) = (name, instructions) else {
                return error("Provide a short task name and instructions for the Run.");
            };
            if name.trim().is_empty() || instructions.trim().is_empty() {
                return error("The task name and instructions must be nonempty.");
            }
            let reporting_mode = if autonomous {
                ReportingMode::NewFindings
            } else {
                args.reporting_mode.or_else(|| previous.as_ref().map(|plan| plan.reporting_mode))
                    .unwrap_or_default()
            };
            let clear_precheck = args.clear_precheck.unwrap_or(false);
            if clear_precheck && (previous.is_none() || args.precheck.is_some()) {
                return error("Use clearPrecheck on edit without supplying a replacement Precheck.");
            }
            if let Some(precheck) = &args.precheck && let Err(reason) = precheck.validate() {
                return error(reason);
            }
            let prior_precheck = previous.as_ref().and_then(|plan| plan.precheck.as_ref());
            let precheck = if clear_precheck { None } else { args.precheck.or_else(|| prior_precheck.cloned()) };
            let update_precheck = precheck.as_ref() != prior_precheck;
            let permission_mode = if autonomous {
                PermissionMode::ReadOnly
            } else {
                args.permission_mode.or_else(|| previous.as_ref().map(|plan| plan.permission_mode))
                    .unwrap_or_default()
            };
            // A schedule, name, or reporting edit does not replace the request that authorized the work.
            let request = if autonomous || previous.as_ref().is_some_and(|plan| {
                plan.instructions == instructions && plan.permission_mode == permission_mode && !update_precheck
            }) {
                request
            } else {
                source.filter(|source| source.bot == bot).map(|source| TaskRequest::Message(source.message_id))
            };
            let (message_id, duty_revision) = match request {
                Some(TaskRequest::Message(id)) => (Some(id), None),
                Some(TaskRequest::Duties(revision)) => (None, Some(revision.0)),
                None => (None, None),
            };
            let plan = Plan {
                id: previous.as_ref().map_or_else(Uuid::new_v4, |plan| plan.id), bot,
                name, instructions, precheck, time_zone, next_occurrence,
                recurrence, enabled, anchor, reporting_mode, permission_mode, request, event,
                running: previous.as_ref().is_some_and(|plan| plan.running),
                active_run: previous.as_ref().and_then(|plan| plan.active_run),
            };
            if previous.as_ref().is_some_and(|previous| plan.trigger_changed(previous)) {
                pending::clear(&tx, plan.id)?;
            }
            let rule = plan.recurrence.as_ref().map(serde_json::to_string).transpose()?;
            let event_trigger = plan.event.as_ref().map(|event| serde_json::to_string(&event.trigger)).transpose()?;
            tx.execute(
                "INSERT INTO scheduled_tasks
                 (id, bot_id, name, instructions, time_zone, deadline, recurrence, anchor,
                  read_only, request_message_id, event_trigger, event_revision, duty_revision_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, COALESCE(?6, 0), ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, instructions = excluded.instructions,
                     time_zone = excluded.time_zone, deadline = COALESCE(?6, deadline), recurrence = excluded.recurrence,
                     anchor = excluded.anchor, read_only = excluded.read_only, request_message_id = excluded.request_message_id,
                     event_trigger = excluded.event_trigger, event_revision = excluded.event_revision",
                params![plan.id.as_bytes(), bot.as_bytes(), plan.name, plan.instructions,
                    plan.time_zone.as_deref().unwrap_or_default(), next_occurrence.map(|next| next.timestamp_millis()), rule, anchor,
                    plan.permission_mode == PermissionMode::ReadOnly, message_id,
                    event_trigger, plan.event.as_ref().map(|event| *event.revision.as_bytes()),
                    duty_revision],
            )?;
            webhooks::configure(&tx, &plan)?;
            if let Some(revision) = autonomous_revision {
                tx.execute("UPDATE bot_duty_revisions SET planning_state = 2 WHERE id = ?1", [revision.0])?;
            }
            match (autonomous, args.reporting_mode) {
                (true, _) | (false, Some(ReportingMode::NewFindings)) => {
                    tx.execute(
                        "INSERT INTO scheduled_task_new_findings_mode (task_id) VALUES (?1)
                         ON CONFLICT(task_id) DO NOTHING",
                        [plan.id.as_bytes()],
                    )?;
                }
                (false, Some(ReportingMode::EveryAction)) => {
                    tx.execute(
                        "DELETE FROM scheduled_task_new_findings_mode WHERE task_id = ?1",
                        [plan.id.as_bytes()],
                    )?;
                }
                (false, None) => {}
            }
            if update_precheck {
                prechecks::configure(&tx, plan.id, plan.precheck.as_ref())?;
            }
            changed(&tx, bot)?;
            tx.commit()?;
            Ok((plan.response(), Some(Change::Arm(Box::new(plan)))))
        }).await?;
        if change.is_some() {
            self.events_changed();
        }
        Ok((output, change))
    }

    pub async fn start_scheduled(
        &self,
        bot: Uuid,
        id: Uuid,
        deadline: DateTime<Utc>,
        history: History,
    ) -> Result<Trigger> {
        let shutdown = self.shutdown().clone();
        let trigger = self
            .run(move |db| {
                if shutdown.requested() {
                    return Ok(Trigger::default());
                }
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
                let run = admit_run(
                    &tx,
                    &plan,
                    history,
                    db.settings.admission_snapshot(),
                    RunInput::Time(deadline),
                    db.scheduled_pauses.admission(bot),
                )?;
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

    pub(crate) async fn start_scheduled_event(
        &self,
        event: Event,
        history: History,
    ) -> Result<Option<Run>> {
        match self.admit_scheduled_event(event, history).await? {
            EventAdmission::Started(run) => Ok(Some(run)),
            EventAdmission::Pending | EventAdmission::Rejected | EventAdmission::ShuttingDown => {
                Ok(None)
            }
        }
    }

    pub(crate) async fn admit_scheduled_event(
        &self,
        event: Event,
        history: History,
    ) -> Result<EventAdmission> {
        let shutdown = self.shutdown().clone();
        let admission = self
            .run(move |db| {
                if shutdown.requested() {
                    return Ok(EventAdmission::ShuttingDown);
                }
                let tx = db.connection.transaction()?;
                let Registration { bot, task, .. } = event.registration;
                let Some(plan) = find(&tx, bot, task)?.filter(|plan| {
                    plan.registration()
                        .is_some_and(|current| event.matches(&current))
                }) else {
                    return Ok(EventAdmission::Rejected);
                };
                if let EventData::McpResource {
                    authorization,
                    live,
                    ..
                } = &event.data
                    && (live.strong_count() == 0
                        || !super::mcp::resource_authorized(&tx, authorization)?)
                {
                    return Ok(EventAdmission::Rejected);
                }
                let run = admit_run(
                    &tx,
                    &plan,
                    history,
                    db.settings.admission_snapshot(),
                    RunInput::Event(event),
                    db.scheduled_pauses.admission(bot),
                )?;
                if run.is_some() {
                    changed(&tx, bot)?;
                }
                tx.commit()?;
                Ok(run.map_or(EventAdmission::Pending, EventAdmission::Started))
            })
            .await?;
        if matches!(admission, EventAdmission::Started(_)) {
            self.events_changed();
        }
        Ok(admission)
    }

    pub fn scheduled_action_is_active(&self, run: Uuid) -> Result<bool> {
        let db = self.db.checkout()?;
        Ok(db.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM scheduled_tasks WHERE active_run = ?1 AND enabled = 1)",
            [run.as_bytes()],
            |row| row.get(0),
        )?)
    }

    pub(crate) async fn stop_scheduled_run(&self, bot: Uuid, run: Uuid) -> Result<Option<Release>> {
        let shutdown = self.shutdown().clone();
        let live = self.live.clone();
        let stopped = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                // Release this exact Run so a later Report cannot settle its successor.
                let plan = tx
                    .query_row(
                        &format!(
                            "SELECT {COLUMNS} FROM scheduled_tasks
                             WHERE bot_id = ?1 AND active_run = ?2 AND enabled = 1
                             AND (recurrence IS NOT NULL OR event_trigger IS NOT NULL)"
                        ),
                        params![bot.as_bytes(), run.as_bytes()],
                        read,
                    )
                    .optional()?;
                if plan.is_none() && !prechecks::is_detached(&tx, bot, run)? {
                    if !prechecks::is_checking(&tx, run, Some(bot))? {
                        return Ok(None);
                    }
                    // Stopping a one-time Precheck consumes its sole occurrence.
                    let removed = tx.execute(
                        "DELETE FROM scheduled_tasks WHERE bot_id = ?1 AND active_run = ?2
                         AND recurrence IS NULL AND event_trigger IS NULL",
                        params![bot.as_bytes(), run.as_bytes()],
                    )?;
                    if removed == 0 {
                        return Ok(None);
                    }
                }
                let finished = stop_action(&tx, bot, Some(run))?;
                let release = plan
                    .map(|plan| {
                        release_plan(
                            &tx,
                            plan,
                            db.settings.admission_snapshot(),
                            &shutdown,
                            &db.scheduled_pauses,
                        )
                    })
                    .transpose()?
                    .unwrap_or_default();
                changed(&tx, bot)?;
                tx.commit()?;
                live.report_consumed(bot, &finished);
                Ok(Some(release))
            })
            .await?;
        if stopped.is_some() {
            self.events_changed();
        }
        Ok(stopped)
    }

    pub(crate) async fn finish_scheduled(
        &self,
        run: Uuid,
        report: Report,
        correction: Option<work::ReportCoverage>,
    ) -> Result<Option<Finished>> {
        let shutdown = self.shutdown().clone();
        let live = self.live.clone();
        let committed = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                // A Run gets its own identity so a late Report cannot settle a later occurrence.
                if prechecks::is_checking(&tx, run, None)? {
                    return Ok(None);
                }
                let plan = tx
                    .query_row(
                        &format!("SELECT {COLUMNS} FROM scheduled_tasks WHERE active_run = ?1"),
                        [run.as_bytes()],
                        read,
                    )
                    .optional()?;
                let (bot, task, precheck_failure) =
                    if let Some((bot, input)) = prechecks::action_owner(&tx, run)? {
                        let failed = input.failed();
                        (bot, input.check.task, failed)
                    } else if let Some(plan) = &plan {
                        (plan.bot, plan.task(), false)
                    } else {
                        return Ok(None);
                    };
                let task_id = plan.as_ref().map(|plan| plan.id);
                let mut scope = task.execution(run);
                scope.precheck_failure = precheck_failure;
                let (reply, failure) = prepare_reply(&tx, bot, &task, task_id, scope, report)?;
                let committed = if let Some(reply) = reply {
                    settle_reply(
                        &tx,
                        &mut db.library,
                        bot,
                        &reply,
                        ReplyOrigin::ScheduledTask,
                    )?
                    .map(|(_, message)| (message, reply))
                } else {
                    None
                };
                let now = Utc::now();
                if let Some(problem) = &failure {
                    record_terminal_failure(&tx, bot, run, &task, now, problem)?;
                } else {
                    recovery::clear_effect_receipts(&tx, bot, ReceiptOwner::ScheduledRun(run))?;
                    if task.recurring {
                        recovery::clear_scheduled_failures(
                            &tx,
                            bot,
                            task.id,
                            now.timestamp_millis(),
                        )?;
                    }
                }
                prechecks::clear(&tx, run)?;
                let release = plan
                    .map(|plan| {
                        release_plan(
                            &tx,
                            plan,
                            db.settings.admission_snapshot(),
                            &shutdown,
                            &db.scheduled_pauses,
                        )
                    })
                    .transpose()?
                    .unwrap_or_default();
                // A Run can succeed without publishing. Only the admitted Run can
                // settle its corrections, atomically with the result and release.
                let finished = if let Some(correction) = correction {
                    let outcome = match failure {
                        Some(_) => Err(TurnFailure::BotFailed),
                        None => Ok(()),
                    };
                    work::settle_run(&tx, bot, correction, outcome)?
                } else {
                    Vec::new()
                };
                changed(&tx, bot)?;
                tx.commit()?;
                let published = committed.map(|(message, mut reply)| {
                    super::knowledge::assets::StagedFile::publish(
                        std::mem::take(&mut reply.parts.attachments),
                        db,
                    );
                    Published::for_background_reply(message, &task.name, reply)
                });
                live.report_consumed(bot, &finished);
                Ok(Some((Finished { published, release }, bot, failure)))
            })
            .await?;
        Ok(committed.map(|(finished, bot, failure)| {
            let status = if failure.is_some() {
                TerminalStatus::Failed
            } else {
                TerminalStatus::Completed
            };
            self.activities.finish(
                bot,
                run,
                ActivityKind::ScheduledTask,
                status,
                failure.as_ref().map(|problem| &problem.problem),
            );
            self.events_changed();
            finished
        }))
    }
}

enum RunInput {
    Time(DateTime<Utc>),
    Event(Event),
    Pending(Vec<String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    Ready,
    Held,
    Handback,
}

fn admit_pending(
    tx: &Transaction<'_>,
    plan: &Plan,
    model: Option<ModelAdmissionSnapshot>,
    admission: Admission,
) -> Result<Option<Run>> {
    if !plan.enabled || plan.running || admission == Admission::Held {
        return Ok(None);
    }
    let inputs = pending::take(tx, plan.id)?;
    if inputs.is_empty() || (admission == Admission::Handback && !plan.trigger_authorized(tx)?) {
        return Ok(None);
    }
    admit_run(
        tx,
        plan,
        History::Restore,
        model,
        RunInput::Pending(inputs),
        admission,
    )
}

fn admit_run(
    tx: &Transaction<'_>,
    plan: &Plan,
    history: History,
    model: Option<ModelAdmissionSnapshot>,
    input: RunInput,
    admission: Admission,
) -> Result<Option<Run>> {
    if plan.running || admission == Admission::Held {
        match input {
            RunInput::Event(Event {
                data: EventData::Webhook { payload },
                ..
            }) => pending::append_webhook(tx, plan.id, payload)?,
            RunInput::Event(event) => pending::replace(tx, plan.id, &event.data)?,
            RunInput::Time(deadline) if !plan.running || plan.recurrence.is_some() => {
                pending::replace_time(tx, plan.id, deadline)?;
            }
            RunInput::Time(_) | RunInput::Pending(_) => {}
        }
        return Ok(None);
    }
    let id = Uuid::new_v4();
    let bot = plan.bot;
    let trigger = match input {
        RunInput::Time(deadline) => TriggerInput::Time(deadline),
        RunInput::Event(event) => {
            let data = serde_json::to_string(&event.data)?;
            if matches!(event.data, EventData::Webhook { .. }) {
                TriggerInput::Webhook(data)
            } else {
                TriggerInput::Event(data)
            }
        }
        RunInput::Pending(_) if !plan.is_ongoing() => {
            TriggerInput::Time(plan.next_occurrence.context("missing one-time deadline")?)
        }
        RunInput::Pending(inputs)
            if plan
                .event
                .as_ref()
                .is_some_and(|event| matches!(event.trigger, EventTrigger::Webhook {})) =>
        {
            TriggerInput::WebhookBatch(inputs)
        }
        RunInput::Pending(mut inputs) => {
            TriggerInput::Event(inputs.pop().context("missing pending Trigger input")?)
        }
    };
    let attempt = Attempt {
        trigger: Some(trigger),
        rerun: false,
        recheck: (admission == Admission::Handback).then_some(Recheck::Run),
    };
    let mut task = plan.task();
    task.after_handback = attempt.recheck.is_some();
    task.instructions = attempt.brief(task.instructions, plan.precheck.is_some());
    activate_run(tx, plan.id, id, &attempt)?;
    let stage = if let Some(definition) = plan.precheck.clone() {
        prechecks::admit(tx, id, bot, &task, definition)?
    } else {
        action_stage(tx, bot, id, history, model, None)?
    };
    Ok(Some(Run {
        id,
        bot,
        task,
        stage,
    }))
}

fn activate_run(db: &Connection, task: Uuid, id: Uuid, attempt: &Attempt) -> Result<()> {
    let input = serde_json::to_string(attempt)?;
    db.execute(
        "UPDATE scheduled_tasks SET running = 1, active_run = ?2, active_run_input = ?3
         WHERE id = ?1",
        params![task.as_bytes(), id.as_bytes(), input],
    )?;
    Ok(())
}

fn action_stage(
    db: &Connection,
    bot: Uuid,
    run: Uuid,
    history: History,
    model: Option<ModelAdmissionSnapshot>,
    finding: Option<Finding>,
) -> Result<Stage> {
    let history = match history {
        History::Restore => restore_conversation(db, bot)?,
        History::Live => None,
    };
    Ok(Stage::Action(Box::new(ActionRun {
        history,
        model,
        finding,
        completed_effects: recovery::completed_effect_labels(recovery::effect_receipts(
            db,
            bot,
            ReceiptOwner::ScheduledRun(run),
        )?),
    })))
}

fn rerun(
    tx: &Transaction<'_>,
    plan: &Plan,
    interrupted: Uuid,
    mut attempt: Attempt,
    model: Option<ModelAdmissionSnapshot>,
    after_handback: bool,
) -> Result<Option<Run>> {
    if attempt.rerun {
        return Ok(None);
    };
    if (after_handback || attempt.recheck.is_some()) && !plan.trigger_authorized(tx)? {
        return Ok(None);
    }
    attempt.rerun = true;
    let precheck = prechecks::interrupted(tx, interrupted)?;
    let mut task = plan.task();
    task.after_handback = after_handback || attempt.recheck.is_some();
    task.instructions = attempt.brief(task.instructions, precheck.is_some());
    let id = Uuid::new_v4();
    let bot = plan.bot;
    recovery::transfer_effect_receipts(
        tx,
        bot,
        ReceiptOwner::ScheduledRun(interrupted),
        ReceiptOwner::ScheduledRun(id),
    )?;
    prechecks::clear(tx, interrupted)?;
    activate_run(tx, task.id, id, &attempt)?;
    let stage = if let Some(input) = precheck {
        prechecks::resume(tx, id, bot, input, &task, model)?
    } else {
        action_stage(tx, bot, id, History::Restore, model, None)?
    };
    Ok(Some(Run {
        id,
        bot,
        task,
        stage,
    }))
}

fn prepare_reply(
    tx: &Transaction<'_>,
    bot: Uuid,
    task: &Task,
    task_id: Option<Uuid>,
    scope: ExecutionScope,
    report: Report,
) -> Result<(Option<super::Reply>, Option<ProblemBody>)> {
    let report = match report {
        Report::Completed(reply) if scope.is_autonomous() && scope.reports_new_findings() => {
            Report::findings(reply).unwrap_or(Report::InvalidFindings)
        }
        report => report,
    };
    let reply = match report {
        Report::Completed(reply) => reply,
        Report::Findings(findings, reply) => {
            let scope = if scope.is_autonomous() {
                FindingScope::Autonomous { bot, task: task.id }
            } else {
                FindingScope::Plan(task_id)
            };
            let Some(reply) = findings_reply(tx, scope, findings, reply)? else {
                return Ok((None, None));
            };
            reply
        }
        Report::Failed(failure) => {
            let problem = ProblemBody::new(
                failure.problem_code,
                "The Scheduled Task Action failed.".into(),
            );
            return Ok((None, Some(problem)));
        }
        Report::InvalidFindings => {
            let problem = crate::activity_problems::problem(
                Problem::ScheduledActionInvalidFindings,
                INVALID_FINDINGS,
            );
            return Ok((None, Some(problem)));
        }
    };
    Ok((Some(reply), None))
}

fn stop_action(tx: &rusqlite::Transaction<'_>, bot: Uuid, run: Option<Uuid>) -> Result<Vec<i64>> {
    let Some(run) = run else {
        return Ok(Vec::new());
    };
    prechecks::clear(tx, run)?;
    recovery::clear_effect_receipts(tx, bot, ReceiptOwner::ScheduledRun(run))?;
    work::stop_run(tx, bot, run)
}

fn release_plan(
    tx: &Transaction<'_>,
    mut plan: Plan,
    model: Option<ModelAdmissionSnapshot>,
    shutdown: &Shutdown,
    pauses: &Pauses,
) -> Result<Release> {
    if !plan.is_ongoing() {
        tx.execute(
            "DELETE FROM scheduled_tasks WHERE id = ?1",
            [plan.id.as_bytes()],
        )?;
        return Ok(Release::default());
    }
    if shutdown.requested() {
        // Preserve pending occurrences for startup recovery while committing this settlement.
        tx.execute(
            "UPDATE scheduled_tasks SET running = 0, active_run = NULL, active_run_input = NULL
             WHERE id = ?1",
            [plan.id.as_bytes()],
        )?;
        return Ok(Release::default());
    }
    let mut admission = pauses.admission(plan.bot);
    if admission == Admission::Ready
        && let Some(id) = plan.active_run.map(Uuid::from_bytes)
        && pending::exists(tx, plan.id)?
        && run_inputs::load(tx, id)?.and_then(|attempt| attempt.recheck)
            == Some(Recheck::RunAndPending)
    {
        admission = Admission::Handback;
    }
    // After a wake, work can settle before Rig processes an already-due alarm.
    let now = Utc::now();
    let next = if let Some(deadline) = plan.next_occurrence.filter(|&next| next <= now) {
        pending::replace_time(tx, plan.id, deadline)?;
        Some(plan.next_after(now)?)
    } else {
        None
    };
    tx.execute(
        "UPDATE scheduled_tasks SET running = 0, active_run = NULL, active_run_input = NULL,
         deadline = COALESCE(?2, deadline) WHERE id = ?1",
        params![plan.id.as_bytes(), next.map(|date| date.timestamp_millis())],
    )?;
    plan.running = false;
    plan.active_run = None;
    let run = admit_pending(tx, &plan, model, admission)?;
    let change = next.map(|next| {
        plan.next_occurrence = Some(next);
        Change::Arm(Box::new(plan))
    });
    Ok(Release { change, run })
}

#[derive(Default)]
struct Timing {
    time_zone: Option<String>,
    next_occurrence: Option<DateTime<Utc>>,
    recurrence: Option<Recurrence>,
    anchor: Option<i64>,
    event: Option<EventSchedule>,
}

impl Timing {
    fn resolve(
        args: &Arguments,
        previous: Option<&Plan>,
        default_zone: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Self, &'static str> {
        let prior_event = previous.and_then(|plan| plan.event.as_ref());
        if let Some(trigger) = &args.trigger {
            trigger.validate()?;
            if args.local_time.is_some() || args.recurrence.is_some() || args.time_zone.is_some() {
                return Err("Supply either an event Trigger or a time rule with its time zone.");
            }
            if previous.is_some_and(|plan| !plan.is_ongoing()) {
                return Err("Create a new task to replace a one-time plan with an event Trigger.");
            }
            let event = prior_event
                .filter(|previous| previous.trigger == *trigger)
                .cloned()
                .unwrap_or_else(|| EventSchedule {
                    trigger: trigger.clone(),
                    revision: Uuid::new_v4(),
                });
            return Ok(Self {
                event: Some(event),
                ..Self::default()
            });
        }
        if let Some(event) = prior_event
            && args.recurrence.is_none()
        {
            if args.local_time.is_some() || args.time_zone.is_some() {
                return Err("Use a recurrence rule to replace an event Trigger with a time rule.");
            }
            return Ok(Self {
                event: Some(event.clone()),
                ..Self::default()
            });
        }

        let zone_name = args
            .time_zone
            .as_deref()
            .or_else(|| previous.and_then(|plan| plan.time_zone.as_deref()))
            .or(default_zone);
        let zone = zone_name
            .and_then(|zone| zone.parse::<Tz>().ok())
            .ok_or(ZONE_REQUIRED)?;
        let recurrence = args
            .recurrence
            .clone()
            .or_else(|| previous.and_then(|plan| plan.recurrence.clone()));
        let (anchor, next_occurrence) = if let Some(rule) = &recurrence {
            if args.local_time.is_some() || previous.is_some_and(|plan| !plan.is_ongoing()) {
                return Err(
                    "Use recurrence without a one-time date. Create a new task to change a one-time plan into a recurring plan.",
                );
            }
            rule.validate()?;
            let anchor = previous
                .and_then(|plan| plan.anchor)
                .unwrap_or_else(|| now.timestamp_millis());
            let next = if previous.is_some_and(|plan| !plan.enabled) {
                None
            } else if let Some(plan) = previous
                && plan.recurrence.as_ref() == Some(rule)
                && plan.time_zone.as_deref() == Some(zone.name())
            {
                plan.next_occurrence
            } else {
                Some(
                    rule.next_after(now, zone, anchor)
                        .ok_or("The rule has no future occurrence in the selected time zone.")?,
                )
            };
            (Some(anchor), next)
        } else {
            let next = match args.local_time.as_deref() {
                Some(local) => deadline(local, zone)?,
                None if args.time_zone.is_none() => previous.and_then(|plan| plan.next_occurrence)
                    .ok_or("Provide the requested date and time in that time zone, or a recurrence rule.")?,
                None => return Err("Provide the local date and time when changing the time zone."),
            };
            if next <= now {
                return Err("The requested occurrence must be in the future.");
            }
            (None, Some(next))
        };
        Ok(Self {
            time_zone: Some(zone.name().to_owned()),
            next_occurrence,
            recurrence,
            anchor,
            event: None,
        })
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
    use super::{History, PermissionMode, Report, ReportingMode, Store, SubagentFailure, deadline};
    use chrono::{TimeDelta, Utc};
    use chrono_tz::America::New_York;
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    use uuid::Uuid;

    #[tokio::test]
    async fn a_time_occurrence_due_at_release_runs_once() {
        for stop in [false, true] {
            let file = tempfile::NamedTempFile::new().unwrap();
            let store = Store::open(file.path()).unwrap();
            let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
            let task = create_task(&store, bot).await;
            let run = start_run(&store, bot, task).await;
            // Make an alarm due without dispatching it or waiting for the wall clock.
            let due = Utc::now() - TimeDelta::seconds(10);
            let due = chrono::DateTime::from_timestamp_millis(due.timestamp_millis()).unwrap();
            Connection::open(file.path())
                .unwrap()
                .execute(
                    "UPDATE scheduled_tasks SET deadline = ?2 WHERE id = ?1",
                    params![task.as_bytes(), due.timestamp_millis()],
                )
                .unwrap();

            let release = if stop {
                store.stop_scheduled_run(bot, run).await.unwrap().unwrap()
            } else {
                store
                    .finish_scheduled(run, findings(&[]), None)
                    .await
                    .unwrap()
                    .unwrap()
                    .release
            };
            let follow_up = release
                .run
                .expect("a due occurrence starts a follow-up Run");
            assert_ne!(follow_up.id, run);
            let Some(super::Change::Arm(plan)) = release.change else {
                panic!("release arms the next future alarm");
            };
            assert!(plan.next_occurrence > Some(Utc::now()));
            let stale = store
                .start_scheduled(bot, task, due, History::Live)
                .await
                .unwrap();
            assert!(stale.next.is_none() && stale.run.is_none());
            let finished = store
                .finish_scheduled(follow_up.id, findings(&[]), None)
                .await
                .unwrap()
                .unwrap();
            assert!(finished.release.run.is_none());
        }
    }

    #[tokio::test]
    async fn pending_time_keeps_the_latest_occurrence_and_clears_on_rule_change() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let task = create_task(&store, bot).await;
        let run = start_run(&store, bot, task).await;
        let overlap = |deadline| store.start_scheduled(bot, task, deadline, History::Live);
        let first = store.scheduled_plans(Some(bot)).await.unwrap()[0]
            .next_occurrence
            .unwrap();
        let recorded = overlap(first).await.unwrap();
        assert!(recorded.run.is_none());
        let latest = recorded.next.unwrap();
        let recorded = overlap(latest).await.unwrap();
        assert!(recorded.run.is_none());
        manage(
            &store,
            bot,
            json!({"action":"edit", "id":task, "recurrence":{"kind":"interval", "seconds":3600}}),
        )
        .await;
        assert_eq!(
            store.scheduled_plans(Some(bot)).await.unwrap()[0].next_occurrence,
            recorded.next
        );
        let finished = store
            .finish_scheduled(run, findings(&[]), None)
            .await
            .unwrap()
            .unwrap();
        let follow_up = finished.release.run.unwrap();
        let (_, input) = follow_up.task.instructions.rsplit_once('\n').unwrap();
        let input: Value = serde_json::from_str(input).unwrap();
        assert_eq!(input, json!({"kind": "time", "occurrence": latest}));

        assert!(overlap(recorded.next.unwrap()).await.unwrap().run.is_none());
        manage(
            &store,
            bot,
            json!({"action":"edit", "id":task, "recurrence":{"kind":"interval", "seconds":7200}}),
        )
        .await;
        let finished = store
            .finish_scheduled(follow_up.id, findings(&[]), None)
            .await
            .unwrap()
            .unwrap();
        assert!(finished.release.run.is_none());
    }

    #[tokio::test]
    async fn task_reporting_defaults_and_can_be_edited() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let created = manage(
            &store,
            bot,
            serde_json::json!({
                "action": "create", "name": "Releases", "instructions": "Check for releases",
                "timeZone": "Etc/UTC", "recurrence": {"kind": "interval", "seconds": 3600}
            }),
        )
        .await;
        assert_eq!(created["plan"]["reportingMode"], "every_action");
        assert_eq!(created["plan"]["permissionMode"], "normal");
        let id = &created["plan"]["id"];
        let edited = manage(
            &store,
            bot,
            serde_json::json!({"action": "edit", "id": id, "reportingMode": "new_findings"}),
        )
        .await;
        assert_eq!(edited["plan"]["reportingMode"], "new_findings");
        let renamed = manage(
            &store,
            bot,
            serde_json::json!({"action": "edit", "id": id, "name": "Stable releases"}),
        )
        .await;
        assert_eq!(renamed["plan"]["reportingMode"], "new_findings");
        let reset = manage(
            &store,
            bot,
            serde_json::json!({"action": "edit", "id": id, "reportingMode": "every_action"}),
        )
        .await;
        assert_eq!(reset["plan"]["reportingMode"], "every_action");

        let task = id.as_str().unwrap().parse().unwrap();
        for answer in ["Still at version 1.", "Still at version 1.", ""] {
            let run = start_run(&store, bot, task).await;
            let completion = Report::Completed(answer.into());
            let result = store
                .finish_scheduled(run, completion, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.published.is_some(), !answer.is_empty());
        }
        assert_eq!(
            store
                .conversation(bot)
                .await
                .unwrap()
                .unwrap()
                .messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            ["Still at version 1.", "Still at version 1."]
        );
    }

    #[tokio::test]
    async fn repeated_findings_stay_quiet_across_daemon_restarts() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let task = create_task(&store, bot).await;
        let run = start_run(&store, bot, task).await;
        let quiet = store
            .finish_scheduled(run, findings(&[]), None)
            .await
            .unwrap()
            .unwrap();
        assert!(quiet.published.is_none());
        assert!(!store.scheduled_plans(Some(bot)).await.unwrap()[0].running);

        let run = start_run(&store, bot, task).await;
        let first = store
            .finish_scheduled(run, findings(&[("project:v1", "Version 1 is out.")]), None)
            .await
            .unwrap()
            .unwrap()
            .published
            .unwrap();
        assert_eq!(first.text, "Version 1 is out.");
        drop(store);

        let store = Store::open(file.path()).unwrap();
        assert_eq!(
            store.scheduled_plans(Some(bot)).await.unwrap()[0].reporting_mode,
            ReportingMode::NewFindings,
        );
        let run = start_run(&store, bot, task).await;
        let repeat = store
            .finish_scheduled(
                run,
                findings(&[("project:v1", "A new v1 release is available.")]),
                None,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(repeat.published.is_none());

        let run = start_run(&store, bot, task).await;
        let second = store
            .finish_scheduled(
                run,
                findings(&[
                    ("project:v1", "Still at version 1."),
                    ("project:v2", "Version 2 is out."),
                ]),
                None,
            )
            .await
            .unwrap()
            .unwrap()
            .published
            .unwrap();
        assert_eq!(second.text, "Version 2 is out.");
        let history = store.conversation(bot).await.unwrap().unwrap().messages;
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].id, first.message);
        assert_eq!(history[1].id, second.message);

        let other_task = create_task(&store, bot).await;
        let run = start_run(&store, bot, other_task).await;
        let result = store
            .finish_scheduled(run, findings(&[("project:v1", "Version 1 is out.")]), None)
            .await
            .unwrap()
            .unwrap();
        assert!(result.published.is_some());
    }

    #[tokio::test]
    async fn failed_publication_leaves_finding_eligible() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let task = create_task(&store, bot).await;
        let run = start_run(&store, bot, task).await;
        let db = Connection::open(file.path()).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_publication BEFORE INSERT ON conversation_events
             WHEN NEW.name = 'committed'
             BEGIN SELECT RAISE(ABORT, 'publication failed'); END;",
        )
        .unwrap();
        let report = [("project:v1", "Version 1 is out.")];
        assert!(
            store
                .finish_scheduled(run, findings(&report), None)
                .await
                .is_err()
        );
        assert!(
            store
                .conversation(bot)
                .await
                .unwrap()
                .unwrap()
                .messages
                .is_empty()
        );
        assert!(store.scheduled_plans(Some(bot)).await.unwrap()[0].running);

        db.execute_batch("DROP TRIGGER fail_publication;").unwrap();
        let completion = store
            .finish_scheduled(run, findings(&report), None)
            .await
            .unwrap()
            .unwrap();
        assert!(completion.published.is_some());
        assert_eq!(
            store
                .conversation(bot)
                .await
                .unwrap()
                .unwrap()
                .messages
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn action_failure_survives_plan_deletion_and_restart() {
        use crate::store::{LiveEvent, notifications::Kind};
        use metheus_protocol::{NotificationDestination, Problem, ProblemKind};

        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let task = create_task(&store, bot).await;
        let updated = manage(
            &store,
            bot,
            serde_json::json!({
                "action": "edit", "id": task, "permissionMode": "read_only",
            }),
        )
        .await;
        assert_eq!(updated["plan"]["permissionMode"], "read_only");
        let plan = store
            .scheduled_plans(Some(bot))
            .await
            .unwrap()
            .pop()
            .unwrap();
        let run = store
            .start_scheduled(bot, task, plan.next_occurrence.unwrap(), History::Live)
            .await
            .unwrap()
            .run
            .unwrap();
        let scope = run.task.execution(run.id);
        assert_eq!(scope.mode, PermissionMode::ReadOnly);
        let updated = manage(&store, bot, serde_json::json!({
            "action": "edit", "id": task, "permissionMode": "normal", "instructions": "New instructions",
        })).await;
        assert_eq!(updated["plan"]["permissionMode"], "normal");
        let boundary = store.live_event_boundary().await.unwrap();
        let failure = SubagentFailure::new("The model request timed out.".to_owned())
            .with_problem(Problem::TurnProviderUnavailable);
        let outcome = store
            .finish_scheduled(run.id, Report::Failed(Box::new(failure)), None)
            .await
            .unwrap()
            .unwrap();
        assert!(outcome.published.is_none());
        let snapshot = store.conversation_snapshot(bot).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(snapshot).unwrap()["items"],
            serde_json::json!([])
        );
        let live = store.live_events_after(boundary).await.unwrap();
        let [LiveEvent::Notification(notice)] = live.as_slice() else {
            panic!("expected one Device Notification for the failed Run");
        };
        assert_eq!(notice.bot, bot);
        assert_eq!(notice.kind, Kind::ActionableFailure);
        assert_eq!(notice.destination, NotificationDestination::ScheduledTasks);
        assert!(store.delete_scheduled(bot, task).await.unwrap().is_some());
        drop(store);

        let store = Store::open(file.path()).unwrap();
        let [failure]: [crate::store::recovery::ScheduledRunFailure; 1] = store
            .scheduled_run_failures(bot)
            .await
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!((failure.task, failure.run), (task, run.id));
        assert_eq!(failure.task_name.as_deref(), Some("Releases"));
        assert!(!failure.deleted_one_time_plan);
        assert_eq!(
            failure.problem.problem,
            ProblemKind::Daemon(Problem::TurnProviderUnavailable)
        );
        let restored = store.live_events_after(boundary).await.unwrap();
        let [LiveEvent::Notification(saved)] = restored.as_slice() else {
            panic!("expected the original Device Notification after restart");
        };
        assert_eq!(json!(saved), json!(notice));
    }

    async fn create_task(store: &Store, bot: Uuid) -> Uuid {
        let created = manage(
            store,
            bot,
            serde_json::json!({
                "action": "create", "name": "Releases", "instructions": "Check for releases",
                "timeZone": "Etc/UTC", "recurrence": {"kind": "interval", "seconds": 3600},
                "reportingMode": "new_findings"
            }),
        )
        .await;
        created["plan"]["id"].as_str().unwrap().parse().unwrap()
    }

    async fn start_run(store: &Store, bot: Uuid, task: Uuid) -> Uuid {
        let plan = store
            .scheduled_plans(Some(bot))
            .await
            .unwrap()
            .into_iter()
            .find(|plan| plan.id == task)
            .unwrap();
        store
            .start_scheduled(bot, task, plan.next_occurrence.unwrap(), History::Live)
            .await
            .unwrap()
            .run
            .unwrap()
            .id
    }

    fn findings(entries: &[(&str, &str)]) -> Report {
        let entries: Vec<_> = entries
            .iter()
            .map(|(key, text)| serde_json::json!({"key":key,"text":text}))
            .collect();
        Report::findings(serde_json::json!({"findings":entries}).to_string().into()).unwrap()
    }

    pub(super) async fn manage(
        store: &Store,
        bot: Uuid,
        request: serde_json::Value,
    ) -> serde_json::Value {
        let args = serde_json::from_value(request).unwrap();
        store.manage_scheduled(bot, args, None).await.unwrap().0
    }

    #[test]
    fn one_time_calendar_deadlines_resolve_dst_transitions() {
        let repeated = deadline("2026-11-01T01:30:00", New_York).unwrap();
        assert_eq!(repeated.to_rfc3339(), "2026-11-01T05:30:00+00:00");
        assert!(deadline("2026-03-08T02:30:00", New_York).is_err());
    }
}
