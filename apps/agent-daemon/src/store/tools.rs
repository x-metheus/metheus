//! Conversation tool progress and one-use retry confirmations.

use anyhow::Result;
use metheus_protocol::{Problem, ProblemBody};
use rig_basics::subagents::SpawnSubagent;
use rig_core::message::ToolFunction;
use rig_ecs::model::Connection as RigConnection;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::scheduled_tasks::{
    FindingScope, Published, Report as ScheduledReport, Run, findings_reply,
    prechecks::{self, PrecheckInput},
};
use super::{
    History, Reply, ReplyOrigin, RestoredConversation, Role, Store, notifications, restore_conversation,
    settle_reply, timeline,
};
use crate::activity_problems;
use crate::agent::conversation::UserMessageSource;
use crate::agent::execution_permissions::{ExecutionScope, PermissionMode};
use crate::desktop_tools::{Desktops, Target, is_desktop_tool};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolProgress {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) status: ToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) problem: Option<ProblemBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<ActivityKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) retry: Option<ToolOffer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retry_of: Option<Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) subagent: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) credential_recovery: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ActivityKind {
    Precheck,
    ScheduledTask,
    Subagent,
}

impl ToolProgress {
    pub(crate) fn is_scheduled_action(&self) -> bool {
        matches!(self.kind, Some(ActivityKind::ScheduledTask))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolOffer {
    pub(crate) desktop: bool,
    pub(crate) outcome_unknown: bool,
}

/// The durable inputs contain no provider frames, approval tokens, or live session IDs.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct ToolInput {
    pub(crate) function: ToolFunction,
    pub(crate) destination: ToolDestination,
    pub(crate) source: Option<i64>,
    pub(crate) recall_through: Option<i64>,
    pub(crate) may_change_external_state: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) execution: Option<ExecutionScope>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) enum ToolDestination {
    Daemon,
    Desktop(Uuid),
    Mcp(crate::mcp::Binding),
}

impl ToolInput {
    pub(crate) fn offer(&self, potentially_started: bool) -> ToolOffer {
        ToolOffer {
            desktop: matches!(self.destination, ToolDestination::Desktop(_)),
            outcome_unknown: potentially_started && self.may_change_external_state,
        }
    }
}

pub(crate) struct ToolRetry {
    pub(crate) bot: Uuid,
    pub(crate) event: ToolProgress,
    pub(crate) input: ToolInput,
    pub(crate) desktop: Option<Target>,
    pub(crate) capture_turn: Option<(Option<RestoredConversation>, RigConnection)>,
}

/// An execution snapshot, independent of its original Agent or Scheduled Task.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct SubagentInput {
    pub(crate) spawn: SpawnSubagent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) execution: Option<ExecutionScope>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum RetryInput {
    Tool(ToolInput),
    Subagent(SubagentInput),
    Precheck(PrecheckInput),
}

pub(crate) struct SubagentFailure {
    pub(crate) input: SubagentInput,
    pub(crate) reason: String,
    pub(crate) problem_code: Problem,
    pub(crate) outcome_unknown: bool,
    pub(crate) credential_recovery: bool,
}

impl SubagentFailure {
    pub(crate) fn new(
        mut spawn: SpawnSubagent,
        reason: String,
        outcome_unknown: bool,
        execution: Option<ExecutionScope>,
    ) -> Self {
        // The new attempt uses the active connection and gets its own Rig identity.
        spawn.id = None;
        spawn.model = None;
        spawn.extra.clear();
        Self {
            input: SubagentInput { spawn, execution },
            reason,
            problem_code: Problem::ToolSubagentFailed,
            outcome_unknown,
            credential_recovery: false,
        }
    }

    pub(crate) fn with_problem(mut self, code: Problem) -> Self {
        self.problem_code = code;
        self
    }

    pub(crate) fn reply_text(&self) -> String {
        format!("Failed: {}", self.reason)
    }

    fn apply(&self, event: &mut ToolProgress) {
        event.status = ToolStatus::Failed;
        event.problem = Some(ProblemBody::new(
            self.problem_code.clone(),
            self.reason.clone().into(),
        ));
        event.credential_recovery = self.credential_recovery;
        event.retry = Some(ToolOffer {
            desktop: false,
            outcome_unknown: self.outcome_unknown,
        });
    }
}

pub(crate) enum SubagentReport {
    Completed(Reply),
    Failed(Box<SubagentFailure>),
}

pub(crate) struct SubagentRetry {
    pub(crate) bot: Uuid,
    pub(crate) event: ToolProgress,
    pub(crate) input: SubagentInput,
    pub(crate) history: Option<RestoredConversation>,
    pub(crate) model: RigConnection,
}

pub(crate) enum ToolConfirmation {
    Accepted(Box<ToolRetry>),
    Subagent(Box<SubagentRetry>),
    Precheck(Run),
    Unconfigured,
    Unavailable,
    DesktopRequired,
}

pub(super) fn recover_interrupted(tx: &Transaction<'_>) -> Result<()> {
    let interrupted = tx
        .prepare(
            "SELECT t.bot_id, t.data, retry.input
             FROM conversation_timeline t LEFT JOIN tool_retry_inputs retry USING (position)
             WHERE t.kind = 'tool' AND t.settled = 0 ORDER BY t.position",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (bot, data, input) in interrupted {
        let bot = Uuid::from_slice(&bot)?;
        let mut event: ToolProgress = serde_json::from_str(&data)?;
        event.status = ToolStatus::Interrupted;
        if let Some(input) = input {
            event.retry = Some(match serde_json::from_str::<RetryInput>(&input)? {
                RetryInput::Tool(input) => input.offer(true),
                RetryInput::Subagent(input) => ToolOffer {
                    desktop: false,
                    outcome_unknown: input
                        .execution
                        .is_none_or(|scope| scope.mode == PermissionMode::Normal),
                },
                RetryInput::Precheck(input) => {
                    event.kind = Some(ActivityKind::Precheck);
                    event.name = input.task.name;
                    ToolOffer {
                        desktop: false,
                        outcome_unknown: false,
                    }
                }
            });
        }
        event.problem.get_or_insert_with(|| match event.kind {
            Some(ActivityKind::Precheck) => precheck_interrupted(),
            Some(ActivityKind::ScheduledTask | ActivityKind::Subagent) | None => {
                activity_problems::problem(
                    Problem::ToolInterruptedByRestart,
                    "The Agent Daemon restarted during this call.",
                )
            }
        });
        append_outcome(tx, bot, &event)?;
    }
    Ok(())
}

pub(super) fn interrupt_scheduled_run(
    tx: &Transaction<'_>,
    bot: Uuid,
    run: Option<Uuid>,
    name: &str,
) -> Result<()> {
    // Retry attempts already have their own Precheck activity settled during store recovery.
    if let Some(run) = run
        && prechecks::is_checking(tx, run, Some(bot))?
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM conversation_timeline
             WHERE bot_id = ?1 AND kind = 'tool' AND item_id = ?2 AND settled = 1)",
            params![bot.as_bytes(), run.to_string()],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    let event = ToolProgress {
        id: Uuid::new_v4(),
        name: name.to_owned(),
        status: ToolStatus::Interrupted,
        device: None,
        reason: None,
        problem: Some(activity_problems::problem(
            Problem::ScheduledRunInterrupted,
            "The Agent Daemon restarted before the Run could finish, and the Run could not rerun.",
        )),
        kind: Some(ActivityKind::ScheduledTask),
        retry: None,
        retry_of: None,
        subagent: false,
        credential_recovery: false,
    };
    append_outcome(tx, bot, &event)
}

fn legacy_action_offer(tx: &Transaction<'_>, bot: Uuid, position: i64) -> Result<bool> {
    // Follow prior confirmations to the original offer. Older Actions wrote their failure
    // message next to it. Credential recovery wrote the offer first to target its activity ID.
    Ok(tx.query_row(
        "WITH RECURSIVE attempts(position, data) AS (
             SELECT position, data FROM conversation_timeline WHERE position = ?1
             UNION ALL
             SELECT t.position, t.data FROM conversation_timeline t JOIN attempts a
             ON t.bot_id = ?2 AND t.kind = 'tool' AND t.position < a.position
             AND t.item_id = json_extract(a.data, '$.retryOf')
         )
         SELECT EXISTS (
             SELECT 1 FROM attempts a JOIN conversation_timeline t
             ON t.position = a.position + CASE json_extract(a.data, '$.credentialRecovery')
                 WHEN 1 THEN 1 ELSE -1 END
             AND t.bot_id = ?2 AND t.kind = 'message'
             JOIN messages m ON m.id = t.message_id AND m.role = ?3
             WHERE json_extract(a.data, '$.retryOf') IS NULL
             AND json_extract(a.data, '$.kind') IS NULL
             AND m.text = 'Scheduled task **' || json_extract(a.data, '$.name') || '**'
                 || char(10, 10) || 'Failed: '
                 || coalesce(json_extract(a.data, '$.problem.message'), json_extract(a.data, '$.reason'))
         )",
        params![position, bot.as_bytes(), Role::Assistant as i64],
        |row| row.get(0),
    )?)
}

fn precheck_interrupted() -> ProblemBody {
    activity_problems::problem(
        Problem::PrecheckInterruptedByRestart,
        "The Agent Daemon restarted during the Precheck.",
    )
}

pub(super) fn append_running(
    tx: &Transaction<'_>,
    bot: Uuid,
    event: &ToolProgress,
    input: Option<&RetryInput>,
) -> Result<()> {
    let position = append_progress(tx, bot, event)?;
    if let Some(input) = input {
        save_input(tx, position, input)?;
    }
    Ok(())
}

pub(super) fn append_progress(db: &Connection, bot: Uuid, event: &ToolProgress) -> Result<i64> {
    let position = timeline::save_tool(db, bot, event)?;
    timeline::publish_item(db, bot, position, true)?;
    Ok(position)
}

fn save_input(db: &Connection, position: i64, input: &RetryInput) -> Result<()> {
    db.execute(
        "INSERT INTO tool_retry_inputs (position, input) VALUES (?1, ?2)
         ON CONFLICT(position) DO UPDATE SET input = excluded.input",
        params![position, serde_json::to_string(input)?],
    )?;
    Ok(())
}

fn append_outcome(db: &Connection, bot: Uuid, event: &ToolProgress) -> Result<()> {
    let position = append_progress(db, bot, event)?;
    if event.retry.is_none() {
        db.execute(
            "DELETE FROM tool_retry_inputs WHERE position = ?1",
            [position],
        )?;
    }
    Ok(())
}

/// Publish a failure and its retry input in the surrounding result transaction.
pub(super) fn offer_subagent(
    tx: &Transaction<'_>,
    bot: Uuid,
    failure: SubagentFailure,
) -> Result<()> {
    let mut event = subagent_failure_activity(&failure);
    // Subagents can inherit a Run's permissions without being the Action that owns it.
    if failure.input.execution.is_some() {
        event.kind = Some(ActivityKind::Subagent);
    }
    record_subagent_failure(tx, bot, event, failure)
}

/// Settle an initial or confirmed Action attempt in the caller's transaction.
pub(super) fn settle_action_failure(
    tx: &Transaction<'_>,
    bot: Uuid,
    attempt: Option<ToolProgress>,
    failure: SubagentFailure,
) -> Result<()> {
    let mut event = attempt.unwrap_or_else(|| subagent_failure_activity(&failure));
    event.kind = Some(ActivityKind::ScheduledTask);
    let id = event.id;
    let credential_recovery = failure.credential_recovery;
    record_subagent_failure(tx, bot, event, failure)?;
    if credential_recovery {
        notifications::append_credential_failure(tx, bot, id)
    } else {
        notifications::append(tx, bot, notifications::Kind::ActionableFailure)
    }
}

fn subagent_failure_activity(failure: &SubagentFailure) -> ToolProgress {
    ToolProgress {
        id: Uuid::new_v4(),
        name: failure.input.spawn.title.clone(),
        status: ToolStatus::Failed,
        device: None,
        reason: None,
        problem: None,
        kind: None,
        retry: None,
        retry_of: None,
        subagent: true,
        credential_recovery: false,
    }
}

fn record_subagent_failure(
    tx: &Transaction<'_>,
    bot: Uuid,
    mut event: ToolProgress,
    failure: SubagentFailure,
) -> Result<()> {
    failure.apply(&mut event);
    let position = append_progress(tx, bot, &event)?;
    save_input(tx, position, &RetryInput::Subagent(failure.input))
}

pub(super) fn offer_precheck(
    tx: &Transaction<'_>,
    bot: Uuid,
    run: Uuid,
    input: PrecheckInput,
    problem: ProblemBody,
) -> Result<()> {
    let mut event = running_attempt(tx, bot, run)?
        .map(|(_, event)| event)
        .unwrap_or_else(|| ToolProgress {
            id: run,
            name: input.task.name.clone(),
            status: ToolStatus::Failed,
            device: None,
            reason: None,
            problem: None,
            kind: None,
            retry: None,
            retry_of: None,
            subagent: false,
            credential_recovery: false,
        });
    event.status = ToolStatus::Failed;
    event.kind = Some(ActivityKind::Precheck);
    event.name.clone_from(&input.task.name);
    event.problem = Some(problem);
    event.retry = Some(ToolOffer {
        desktop: false,
        outcome_unknown: false,
    });
    let position = append_progress(tx, bot, &event)?;
    save_input(tx, position, &RetryInput::Precheck(input))
}

pub(super) fn rerun_precheck_attempt(
    tx: &Transaction<'_>,
    bot: Uuid,
    interrupted: Uuid,
    run: Uuid,
    task_name: &str,
) -> Result<()> {
    let consumed = tx.execute(
        "DELETE FROM tool_retry_inputs WHERE position = (
             SELECT position FROM conversation_timeline
             WHERE bot_id = ?1 AND kind = 'tool' AND item_id = ?2 AND settled = 1
         )",
        params![bot.as_bytes(), interrupted.to_string()],
    )?;
    if consumed != 0 {
        let event = ToolProgress {
            id: run,
            name: task_name.to_owned(),
            status: ToolStatus::Running,
            device: None,
            reason: None,
            problem: None,
            kind: Some(ActivityKind::Precheck),
            retry: None,
            retry_of: Some(interrupted),
            subagent: false,
            credential_recovery: false,
        };
        // A second restart stops the automatic rerun without restoring a Retry offer.
        append_running(tx, bot, &event, None)?;
    }
    Ok(())
}

pub(super) fn finish_precheck_attempt(
    db: &Connection,
    bot: Uuid,
    run: Uuid,
    status: ToolStatus,
) -> Result<()> {
    if let Some((_, mut event)) = running_attempt(db, bot, run)? {
        event.status = status;
        append_outcome(db, bot, &event)?;
    }
    Ok(())
}

pub(super) fn running_attempt(
    db: &Connection,
    bot: Uuid,
    call: Uuid,
) -> Result<Option<(i64, ToolProgress)>> {
    let row: Option<(i64, String)> = db
        .prepare_cached(
            "SELECT position, data FROM conversation_timeline
         WHERE bot_id = ?1 AND kind = 'tool' AND item_id = ?2 AND settled = 0",
        )?
        .query_row(params![bot.as_bytes(), call.to_string()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    row.map(|(position, data)| Ok((position, serde_json::from_str(&data)?)))
        .transpose()
}

pub(super) fn has_interrupted_desktop_tool(
    db: &Connection,
    bot: Uuid,
    matches: impl Fn(&ToolInput, Uuid) -> bool,
) -> Result<bool> {
    let mut query = db.prepare_cached(
        "SELECT retry.input FROM tool_retry_inputs AS retry
         JOIN conversation_timeline t USING (position)
         WHERE t.bot_id = ?1 AND json_extract(t.data, '$.status') = 'interrupted'
           AND json_type(retry.input, '$.destination.Desktop') IS NOT NULL",
    )?;
    let mut rows = query.query([bot.as_bytes()])?;
    while let Some(row) = rows.next()? {
        let input: String = row.get(0)?;
        if let RetryInput::Tool(input) = serde_json::from_str(&input)?
            && let ToolDestination::Desktop(device) = input.destination
            && is_desktop_tool(input.function.name.as_str())
            && matches(&input, device)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Store {
    pub(crate) fn desktop_retry_required(
        &self,
        source: UserMessageSource,
        device: Uuid,
        function: &ToolFunction,
    ) -> Result<bool> {
        crate::logging::agent_wait("desktop_retry_required", || {
            let db = self.0.lock().expect("SQLite connection lock poisoned");
            has_interrupted_desktop_tool(&db.connection, source.bot, |input, original| {
                device == original
                    && (input.source == Some(source.message_id)
                        || (input.function.name == function.name
                            && input
                                .function
                                .arguments
                                .iter()
                                .filter(|(key, _)| key.as_str() != "device")
                                .eq(function
                                    .arguments
                                    .iter()
                                    .filter(|(key, _)| key.as_str() != "device"))))
            })
        })
    }

    pub(crate) async fn finish_subagent(
        &self,
        bot: Uuid,
        attempt: Option<ToolProgress>,
        report: SubagentReport,
        execution: Option<ExecutionScope>,
        source: Option<super::work::Report>,
    ) -> Result<Option<Published>> {
        let message = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let message = if let Some(mut event) = attempt {
                    let Some((position, _)) = running_attempt(&tx, bot, event.id)? else {
                        return Ok(None);
                    };
                    let scheduled_action = event.is_scheduled_action();
                    let (answer, origin) = match report {
                        SubagentReport::Failed(failure) if scheduled_action => {
                            settle_action_failure(&tx, bot, Some(event), *failure)?;
                            tx.commit()?;
                            return Ok(None);
                        }
                        SubagentReport::Failed(failure) => {
                            let origin = if failure.credential_recovery {
                                ReplyOrigin::CredentialFailure(event.id)
                            } else {
                                ReplyOrigin::BackgroundFailure
                            };
                            let answer = failure.reply_text().into();
                            failure.apply(&mut event);
                            save_input(&tx, position, &RetryInput::Subagent(failure.input))?;
                            (answer, origin)
                        }
                        SubagentReport::Completed(mut answer) => {
                            if matches!(event.status, ToolStatus::Running) {
                                event.status = ToolStatus::Completed;
                            } else if matches!(event.status, ToolStatus::Cancelled) {
                                answer.parts = Default::default();
                            }
                            (answer, ReplyOrigin::SubagentRetry)
                        }
                    };
                    append_outcome(&tx, bot, &event)?;
                    let answer = if let Some(scope) = execution.filter(|scope| scope.reports_new_findings())
                        && matches!(origin, ReplyOrigin::SubagentRetry)
                    {
                        if matches!(event.status, ToolStatus::Cancelled) {
                            None
                        } else {
                            let Some(findings) = ScheduledReport::parse_findings(&answer) else {
                                anyhow::bail!("Scheduled Task retry did not provide a findings report");
                            };
                            let finding_scope = if scope.autonomous {
                                FindingScope::Autonomous { bot, task: scope.task }
                            } else {
                                let plan_exists: bool = tx.query_row(
                                    "SELECT EXISTS (SELECT 1 FROM scheduled_tasks WHERE id = ?1 AND bot_id = ?2)",
                                    params![scope.task.as_bytes(), bot.as_bytes()],
                                    |row| row.get(0),
                                )?;
                                FindingScope::Plan(plan_exists.then_some(scope.task))
                            };
                            findings_reply(&tx, finding_scope, findings, answer)?
                        }
                    } else {
                        Some(answer)
                    };
                    if let Some(answer) = answer {
                        settle_reply(
                            &tx,
                            bot,
                            &answer,
                            origin,
                            (!scheduled_action).then_some(format_args!("Retry of Subagent **{}**", event.name)),
                        )?.map(|(_, message)| Published::for_background_reply(message, &event.name, answer))
                    } else {
                        None
                    }
                } else {
                    // An ordinary delegated report enters the parent Agent's model context.
                    let text = match report {
                        SubagentReport::Completed(answer) => {
                            debug_assert!(answer.parts.is_empty(), "delegated reports cannot store reply parts");
                            answer.text
                        }
                        SubagentReport::Failed(failure) => {
                            let text = failure.reply_text();
                            offer_subagent(&tx, bot, *failure)?;
                            notifications::append(&tx, bot, notifications::Kind::ActionableFailure)?;
                            text
                        }
                    };
                    source.map(|report| {
                        let message = super::observations::insert_report(&tx, bot, report, &text)?;
                        Ok::<_, rusqlite::Error>(Published { message, text })
                    }).transpose()?
                };
                tx.commit()?;
                Ok(message)
            })
            .await?;
        self.events_changed();
        Ok(message)
    }

    pub(crate) async fn record_tool(
        &self,
        bot: Uuid,
        event: ToolProgress,
        input: Option<ToolInput>,
    ) -> Result<bool> {
        let changed = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                if matches!(event.status, ToolStatus::Running) {
                    let exists = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM bots WHERE id = ?1)",
                        [bot.as_bytes()],
                        |row| row.get::<_, bool>(0),
                    )?;
                    if !exists {
                        return Ok(false);
                    }
                    append_running(&tx, bot, &event, input.map(RetryInput::Tool).as_ref())?;
                } else {
                    if running_attempt(&tx, bot, event.id)?.is_none() {
                        return Ok(false);
                    }
                    append_outcome(&tx, bot, &event)?;
                    if event.retry.is_some()
                        && matches!(event.status, ToolStatus::Failed | ToolStatus::Interrupted)
                    {
                        notifications::append(&tx, bot, notifications::Kind::ActionableFailure)?;
                    }
                }
                tx.commit()?;
                Ok(true)
            })
            .await?;
        if changed {
            self.events_changed();
        }
        Ok(changed)
    }

    pub(crate) async fn confirm_tool_retry(
        &self,
        bot: Uuid,
        call: Uuid,
        caller: Option<Uuid>,
        desktops: Desktops,
        history: History,
    ) -> Result<ToolConfirmation> {
        let confirmation = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                if let Some(caller) = caller
                    && !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM paired_devices WHERE id = ?1 AND revoked_at IS NULL)",
                        [caller.as_bytes()],
                        |row| row.get::<_, bool>(0),
                    )?
                {
                    return Ok(ToolConfirmation::Unavailable);
                }
                let Some((position, input, offer)) = tx
                    .query_row(
                        "SELECT position, retry.input, t.data FROM tool_retry_inputs retry
                         JOIN conversation_timeline t USING (position)
                         WHERE t.bot_id = ?1 AND t.item_id = ?2 AND t.settled = 1
                             AND json_type(t.data, '$.retry') = 'object'",
                        params![bot.as_bytes(), call.to_string()],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
                    )
                    .optional()?
                else {
                    return Ok(ToolConfirmation::Unavailable);
                };
                let input: RetryInput = serde_json::from_str(&input)?;
                let desktop = if let RetryInput::Tool(ToolInput {
                    destination: ToolDestination::Desktop(original),
                    function,
                    ..
                }) = &input
                {
                    if !is_desktop_tool(function.name.as_str()) {
                        return Ok(ToolConfirmation::Unavailable);
                    }
                    if caller.is_none() {
                        return Ok(ToolConfirmation::DesktopRequired);
                    }
                    let name = tx
                        .query_row(
                            "SELECT name FROM paired_devices WHERE id = ?1 AND revoked_at IS NULL",
                            [original.as_bytes()],
                            |row| row.get(0),
                        )
                        .optional()?;
                    let Some(target) =
                        name.and_then(|name| desktops.retry_target(bot, *original, name))
                    else {
                        return Ok(ToolConfirmation::DesktopRequired);
                    };
                    Some(target)
                } else {
                    None
                };
                let offer: ToolProgress = serde_json::from_str(&offer)?;
                let (name, kind) = match &input {
                    RetryInput::Precheck(input) => (input.task.name.clone(), Some(ActivityKind::Precheck)),
                    RetryInput::Subagent(input) if offer.kind.is_none() && input.execution.is_some()
                        && legacy_action_offer(&tx, bot, position)? => (offer.name, Some(ActivityKind::ScheduledTask)),
                    _ => (offer.name, offer.kind),
                };
                let event = ToolProgress {
                    id: Uuid::new_v4(),
                    name,
                    status: ToolStatus::Running,
                    device: offer.device.clone(),
                    reason: None,
                    problem: None,
                    kind,
                    retry: None,
                    retry_of: Some(call),
                    subagent: offer.subagent,
                    credential_recovery: offer.credential_recovery,
                };
                tx.execute("DELETE FROM tool_retry_inputs WHERE position = ?1", [position])?;
                // The confirmation and new attempt commit together. An exit before dispatch
                // reports interruption on startup without replaying the attempt.
                append_running(&tx, bot, &event, Some(&input))?;
                let accepted = match input {
                    RetryInput::Precheck(input) => {
                        let Some(run) = prechecks::retry(&tx, event.id, bot, input)? else {
                            return Ok(ToolConfirmation::Unavailable);
                        };
                        ToolConfirmation::Precheck(run)
                    }
                    RetryInput::Tool(input) => {
                        let capture_turn = if input.function.name.as_str()
                            == crate::credential_requests::TOOL
                            && input.execution.is_none()
                        {
                            let Some(model) = db.settings.connection() else {
                                return Ok(ToolConfirmation::Unconfigured);
                            };
                            let history = match history {
                                History::Restore => restore_conversation(&tx, bot)?,
                                History::Live => None,
                            };
                            Some((history, model))
                        } else {
                            None
                        };
                        ToolConfirmation::Accepted(Box::new(ToolRetry {
                            bot,
                            event,
                            input,
                            desktop,
                            capture_turn,
                        }))
                    }
                    RetryInput::Subagent(input) => {
                        let Some(model) = db.settings.connection() else {
                            return Ok(ToolConfirmation::Unconfigured);
                        };
                        let history = match history {
                            History::Restore => restore_conversation(&tx, bot)?,
                            History::Live => None,
                        };
                        ToolConfirmation::Subagent(Box::new(SubagentRetry {
                            bot,
                            event,
                            input,
                            history,
                            model,
                        }))
                    }
                };
                tx.commit()?;
                Ok(accepted)
            })
            .await?;
        if matches!(
            confirmation,
            ToolConfirmation::Accepted(_)
                | ToolConfirmation::Subagent(_)
                | ToolConfirmation::Precheck(_)
        ) {
            self.events_changed();
        }
        Ok(confirmation)
    }
}

#[cfg(test)]
mod tests {
    use rig_core::message::ToolName;
    use serde_json::{Value, json};

    use super::*;

    #[tokio::test]
    async fn legacy_actions_and_delegated_subagents_keep_their_retry_behavior() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Watcher".into()).await.unwrap().id;
        let settings = serde_json::from_value(json!({
            "provider": "openai", "model": "gpt-4o", "apiKey": "unit-test-provider-key",
        }))
        .unwrap();
        store
            .update_settings(settings, Default::default())
            .await
            .unwrap();
        let scope = ExecutionScope {
            task: Uuid::new_v4(),
            run: Uuid::new_v4(),
            mode: PermissionMode::Normal,
            request: None,
            autonomous: false,
            reporting_mode: Default::default(),
            precheck_failure: false,
        };
        let failure = move || {
            SubagentFailure::new(
                SpawnSubagent::task("Watch deliveries", "Check the depot."),
                "The model did not answer.".to_owned(),
                false,
                Some(scope),
            )
        };
        // Older offers held the same activity and execution scope for both kinds of work.
        for scheduled in [true, false] {
            let offer = store.run(move |db| {
                let tx = db.connection.transaction()?;
                let failure = failure();
                if scheduled {
                    settle_reply(&tx, bot, &"Scheduled task **Watch deliveries**\n\nFailed: The model did not answer.".into(),
                        ReplyOrigin::BackgroundFailure, None)?;
                }
                let event = subagent_failure_activity(&failure);
                let id = event.id;
                record_subagent_failure(&tx, bot, event, failure)?;
                tx.commit()?;
                Ok(id)
            }).await.unwrap();
            let ToolConfirmation::Subagent(retry) = store
                .confirm_tool_retry(
                    bot,
                    offer,
                    None,
                    Desktops::new(store.clone()),
                    History::Live,
                )
                .await
                .unwrap()
            else {
                panic!("expected the legacy offer to be retryable");
            };
            let result = store
                .finish_subagent(
                    bot,
                    Some(retry.event),
                    SubagentReport::Failed(Box::new(failure())),
                    Some(scope),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(result.is_none(), scheduled);
        }
    }

    #[tokio::test]
    async fn a_scheduled_action_retry_respects_the_tasks_reporting_mode() {
        use crate::store::scheduled_tasks::ReportingMode;

        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Watcher".into()).await.unwrap().id;
        let args = serde_json::from_value(json!({
            "action": "create", "name": "Releases", "instructions": "Look for releases",
            "timeZone": "Etc/UTC", "recurrence": {"kind": "interval", "seconds": 3600},
            "reportingMode": "new_findings"
        }))
        .unwrap();
        store.manage_scheduled(bot, args, None).await.unwrap();
        let mut plans = store.scheduled_plans(Some(bot)).await.unwrap();
        let plan = plans.pop().unwrap();
        let run = store
            .start_scheduled(bot, plan.id, plan.next_occurrence.unwrap(), History::Live)
            .await
            .unwrap()
            .run
            .unwrap();
        let scope = run.task.execution(run.id);
        assert_eq!(scope.reporting_mode, ReportingMode::NewFindings);
        assert!(!scope.autonomous);
        let render =
            |text: &str| json!({"findings": [{"key": "release:1.0", "text": text}]}).to_string();
        store
            .finish_scheduled(
                run.id,
                ScheduledReport::findings(render("Version 1 is out.").into()).unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
        let event = ToolProgress {
            id: Uuid::new_v4(),
            name: "Releases".into(),
            status: ToolStatus::Running,
            device: None,
            reason: None,
            problem: None,
            kind: Some(ActivityKind::ScheduledTask),
            retry: None,
            retry_of: Some(Uuid::new_v4()),
            subagent: true,
            credential_recovery: false,
        };
        assert!(store.record_tool(bot, event.clone(), None).await.unwrap());
        assert!(
            store
                .finish_subagent(
                    bot,
                    Some(event.clone()),
                    SubagentReport::Completed(render("A new v1 release.").into()),
                    Some(scope),
                    None,
                )
                .await
                .unwrap()
                .is_none()
        );

        let next_attempt = ToolProgress {
            id: Uuid::new_v4(),
            ..event
        };
        assert!(
            store
                .record_tool(bot, next_attempt.clone(), None)
                .await
                .unwrap()
        );
        let scope = ExecutionScope {
            reporting_mode: ReportingMode::EveryAction,
            ..scope
        };
        let published = store
            .finish_subagent(
                bot,
                Some(next_attempt),
                SubagentReport::Completed("".into()),
                Some(scope),
                None,
            )
            .await
            .unwrap();
        assert!(published.is_none());
        let messages = store.conversation(bot).await.unwrap().unwrap().messages;
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, "Version 1 is out.");
    }

    #[tokio::test]
    async fn a_confirmed_tool_retry_restores_the_execution_scope_after_restart() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store.create_bot("Watcher".to_owned()).await.unwrap().id;
        let scope = ExecutionScope {
            task: Uuid::new_v4(),
            run: Uuid::new_v4(),
            mode: PermissionMode::ReadOnly,
            request: Some(42),
            autonomous: false,
            reporting_mode: Default::default(),
            precheck_failure: false,
        };
        let arguments = json!({"path": "version.txt"});
        let input = ToolInput {
            function: ToolFunction::new(ToolName::new("read").unwrap(), arguments.clone()),
            destination: ToolDestination::Daemon,
            source: None,
            recall_through: None,
            may_change_external_state: false,
            execution: Some(scope),
        };
        let call = Uuid::new_v4();
        let event = ToolProgress {
            id: call,
            name: "read".to_owned(),
            status: ToolStatus::Running,
            device: None,
            reason: None,
            problem: None,
            kind: None,
            retry: None,
            retry_of: None,
            subagent: false,
            credential_recovery: false,
        };
        assert!(store.record_tool(bot, event, Some(input)).await.unwrap());
        drop(store);

        let store = Store::open(database.path()).unwrap();
        let confirmed = store
            .confirm_tool_retry(bot, call, None, Desktops::new(store.clone()), History::Live)
            .await
            .unwrap();
        let ToolConfirmation::Accepted(retry) = confirmed else {
            panic!("expected the interrupted read to offer a retry");
        };
        assert_eq!(retry.input.execution, Some(scope));
        assert_eq!(Value::Object(retry.input.function.arguments), arguments);
        assert_eq!(retry.event.retry_of, Some(call));
    }
}
