//! Conversation tool progress and one-use retry confirmations.

use anyhow::Result;
use rig_basics::subagents::SpawnSubagent;
use rig_core::message::ToolFunction;
use rig_ecs::model::Connection as RigConnection;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::scheduled_tasks::{
    FindingScope, Published, Report as ScheduledReport, Run, new_finding_text,
    prechecks::{self, PrecheckInput},
};
use super::{
    History, Reply, ReplyOrigin, RestoredConversation, Store, events, notifications,
    restore_conversation, settle_reply, timeline,
};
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
            outcome_unknown,
            credential_recovery: false,
        }
    }

    fn apply(&self, event: &mut ToolProgress) {
        event.status = ToolStatus::Failed;
        event.reason = Some(self.reason.clone());
        event.credential_recovery = self.credential_recovery;
        event.retry = Some(ToolOffer {
            desktop: false,
            outcome_unknown: self.outcome_unknown,
        });
    }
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

pub(super) fn initialize(db: &Connection) -> Result<()> {
    if timeline::table_exists(db, "running_tools")? {
        db.execute_batch("ALTER TABLE tool_retry_inputs RENAME TO legacy_tool_retry_inputs")?;
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS tool_retry_inputs (
             position INTEGER PRIMARY KEY REFERENCES conversation_timeline(position) ON DELETE CASCADE,
             input TEXT NOT NULL
         );",
    )?;
    if timeline::table_exists(db, "legacy_tool_retry_inputs")? {
        let mut select = db.prepare("SELECT id, bot_id, input FROM legacy_tool_retry_inputs")?;
        let mut rows = select.query([])?;
        while let Some(row) = rows.next()? {
            let id = Uuid::from_bytes(row.get(0)?).to_string();
            let bot: [u8; 16] = row.get(1)?;
            let input: String = row.get(2)?;
            db.execute(
                "INSERT INTO tool_retry_inputs (position, input)
                 SELECT position, ?3 FROM conversation_timeline
                 WHERE bot_id = ?1 AND kind = 'tool' AND item_id = ?2
                   AND (settled = 0 OR json_type(data, '$.retry') = 'object')",
                params![bot, id, input],
            )?;
        }
        drop(rows);
        drop(select);
        db.execute_batch("DROP TABLE legacy_tool_retry_inputs; DROP TABLE running_tools;")?;
    }
    let interrupted = db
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
            let (reason, offer) = match serde_json::from_str::<RetryInput>(&input)? {
                RetryInput::Tool(input) => (
                    "The Agent Daemon restarted during this call.",
                    input.offer(true),
                ),
                RetryInput::Subagent(input) => (
                    "The Agent Daemon restarted during this Subagent retry.",
                    ToolOffer {
                        desktop: false,
                        outcome_unknown: input
                            .execution
                            .is_none_or(|scope| scope.mode == PermissionMode::Normal),
                    },
                ),
                RetryInput::Precheck(_) => (
                    "The Agent Daemon restarted during this Precheck retry.",
                    ToolOffer {
                        desktop: false,
                        outcome_unknown: false,
                    },
                ),
            };
            event.reason = Some(reason.to_owned());
            event.retry = Some(offer);
        }
        append_outcome(db, bot, &event)?;
    }
    Ok(())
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
    events::append(db, bot, "tool", serde_json::to_string(event)?)?;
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
) -> Result<Uuid> {
    let mut event = ToolProgress {
        id: Uuid::new_v4(),
        name: failure.input.spawn.title.clone(),
        status: ToolStatus::Failed,
        device: None,
        reason: None,
        retry: None,
        retry_of: None,
        subagent: true,
        credential_recovery: false,
    };
    failure.apply(&mut event);
    let position = append_progress(tx, bot, &event)?;
    save_input(tx, position, &RetryInput::Subagent(failure.input))?;
    Ok(event.id)
}

pub(super) fn offer_precheck(
    tx: &Transaction<'_>,
    bot: Uuid,
    run: Uuid,
    input: PrecheckInput,
    reason: &str,
) -> Result<()> {
    let mut event = running_attempt(tx, bot, run)?
        .map(|(_, event)| event)
        .unwrap_or_else(|| ToolProgress {
            id: run,
            name: format!("Precheck for {}", input.task.name),
            status: ToolStatus::Failed,
            device: None,
            reason: None,
            retry: None,
            retry_of: None,
            subagent: false,
            credential_recovery: false,
        });
    event.status = ToolStatus::Failed;
    event.reason = Some(reason.to_owned());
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
            name: format!("Precheck for {task_name}"),
            status: ToolStatus::Running,
            device: None,
            reason: None,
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
        mut answer: Reply,
        failure: Option<SubagentFailure>,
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
                    let origin = match &failure {
                        Some(failure) if failure.credential_recovery => {
                            ReplyOrigin::CredentialFailure(event.id)
                        }
                        Some(_) => ReplyOrigin::BackgroundFailure,
                        None => ReplyOrigin::SubagentRetry,
                    };
                    if let Some(failure) = failure {
                        failure.apply(&mut event);
                        save_input(&tx, position, &RetryInput::Subagent(failure.input))?;
                    } else if matches!(event.status, ToolStatus::Running) {
                        event.status = ToolStatus::Completed;
                    }
                    append_outcome(&tx, bot, &event)?;
                    if matches!(event.status, ToolStatus::Failed | ToolStatus::Cancelled) {
                        answer.parts = Default::default();
                    }
                    let answer = if let Some(scope) = execution.filter(|scope| scope.reports_new_findings())
                        && matches!(origin, ReplyOrigin::SubagentRetry)
                    {
                        if matches!(event.status, ToolStatus::Cancelled) || answer.is_image_only() {
                            None
                        } else {
                            let Some(findings) = ScheduledReport::parse_findings(&answer.text) else {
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
                            new_finding_text(&tx, finding_scope, findings)?
                                .map(|text| Reply { text, parts: answer.parts })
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
                            Some(format_args!("Retry of Subagent **{}**", event.name)),
                        )?.map(|(_, message)| Published { message, text: answer.text })
                    } else {
                        None
                    }
                } else {
                    // An ordinary delegated report enters the parent Agent's model context.
                    debug_assert!(answer.parts.is_empty(), "delegated reports cannot store reply parts");
                    if let Some(failure) = failure {
                        offer_subagent(&tx, bot, failure)?;
                        notifications::append(&tx, bot, notifications::Kind::ActionableFailure)?;
                    }
                    source.map(|report| {
                        let message = super::observations::insert_report(&tx, bot, report, &answer.text)?;
                        Ok::<_, rusqlite::Error>(Published { message, text: answer.text })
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
                let event = ToolProgress {
                    id: Uuid::new_v4(),
                    name: offer.name.clone(),
                    status: ToolStatus::Running,
                    device: offer.device.clone(),
                    reason: None,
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
                ScheduledReport::findings(&render("Version 1 is out."), Default::default())
                    .unwrap(),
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
                    render("A new v1 release.").into(),
                    None,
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
            .finish_subagent(bot, Some(next_attempt), "".into(), None, Some(scope), None)
            .await
            .unwrap()
            .expect("empty non-findings retry is published");
        assert_eq!(published.text, "");
        let message = store
            .conversation(bot)
            .await
            .unwrap()
            .unwrap()
            .messages
            .pop()
            .unwrap();
        assert_eq!(message.id, published.message);
        assert_eq!(message.text, "Retry of Subagent **Releases**\n\n");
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
