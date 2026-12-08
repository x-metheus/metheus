//! Protocol 6 tool activity types and the transition from tool rows to activity logs.

use anyhow::Result;
use metheus_protocol::{Problem, ProblemBody};
use rig_basics::subagents::SpawnSubagent;
use rig_core::message::ToolFunction;
use rig_ecs::model::Connection as RigConnection;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::recovery::{self, EffectScope, GuardState};
use super::scheduled_tasks::{Published, Run};
use super::{History, Reply, RestoredConversation, Store};
use crate::agent::conversation::UserMessageSource;
use crate::agent::execution_permissions::ExecutionScope;
use crate::desktop_tools::{Desktops, Target};
use crate::logging::{ActivityKind as LogKind, DestinationKind, TerminalStatus};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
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
    #[cfg_attr(test, specta(type = super::JsonTrue))]
    pub(crate) subagent: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, specta(type = super::JsonTrue))]
    pub(crate) credential_recovery: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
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
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ToolStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolOffer {
    pub(crate) desktop: bool,
    pub(crate) outcome_unknown: bool,
}

/// Tool input from schema v3, also used by the protocol 6 dispatch adapter.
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

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct SubagentInput {
    pub(crate) spawn: SpawnSubagent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) execution: Option<ExecutionScope>,
}

pub(crate) struct SubagentFailure {
    reason: String,
    pub(crate) problem_code: Problem,
}

impl SubagentFailure {
    pub(crate) fn new(reason: String) -> Self {
        Self { reason, problem_code: Problem::ToolSubagentFailed }
    }

    pub(crate) fn with_problem(mut self, code: Problem) -> Self {
        self.problem_code = code;
        self
    }

    pub(crate) fn report_text(&self) -> String {
        format!("Failed: {}", self.reason)
    }
}

pub(crate) enum SubagentReport {
    Completed(Reply),
    Failed,
}

pub(crate) struct SubagentRetry {
    pub(crate) bot: Uuid,
    pub(crate) event: ToolProgress,
    pub(crate) input: SubagentInput,
    pub(crate) history: Option<RestoredConversation>,
    pub(crate) model: RigConnection,
}

// Keep the adapter's protocol 6 response shapes through the protocol cutover (#264).
#[allow(dead_code)]
pub(crate) enum ToolConfirmation {
    Accepted(Box<ToolRetry>),
    Subagent(Box<SubagentRetry>),
    Precheck(Run),
    Unconfigured,
    Unavailable,
    DesktopRequired,
}

/// Preserve the existing desktop confirmation gate for unresolved effects imported from v3.
pub(super) fn interrupted_desktop_source(
    db: &Connection,
    source: UserMessageSource,
    device: Option<Uuid>,
) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM external_effect_guards
         WHERE bot_id = ?1 AND source_message_id = ?2 AND state = 'outcome_unknown'
           AND json_extract(effect_key, '$.scope.kind') = 'desktop'
           AND (?3 IS NULL OR json_extract(effect_key, '$.scope.device') = ?3))",
        params![source.bot.as_bytes(), source.message_id, device.map(|device| device.to_string())],
        |row| row.get(0),
    )
}

impl Store {
    pub(crate) fn desktop_retry_required(
        &self,
        source: UserMessageSource,
        device: Uuid,
        function: &ToolFunction,
    ) -> Result<bool> {
        crate::logging::agent_wait("desktop_retry_required", || {
            let db = self.db.lock().expect("SQLite connection lock poisoned");
            if interrupted_desktop_source(&db.connection, source, Some(device))? {
                return Ok(true);
            }
            let effect = recovery::effect_key(
                &db.connection,
                EffectScope::Desktop { device },
                function.name.as_str(),
                Value::Object(function.arguments.clone()),
            )?;
            Ok(recovery::guards_for(&db.connection, &effect)?.iter().any(|guard| {
                guard.id.bot == source.bot && guard.state == GuardState::OutcomeUnknown
            }))
        })
    }

    pub(crate) async fn finish_subagent(
        &self,
        bot: Uuid,
        attempt: Option<ToolProgress>,
        report: SubagentReport,
        _execution: Option<ExecutionScope>,
        source: Option<super::work::Report>,
    ) -> Result<Option<Published>> {
        // Old explicit retry attempts no longer have an admitted tool row. Ordinary delegated
        // failures travel in Rig's live Report to the parent Agent.
        let (None, SubagentReport::Completed(answer), Some(source)) = (attempt, report, source) else {
            return Ok(None);
        };
        debug_assert!(answer.parts.is_empty(), "delegated reports cannot store reply parts");
        let published = self.run(move |db| {
            let tx = db.connection.transaction()?;
            let text = answer.text;
            let message = super::observations::insert_report(&tx, bot, source, &text)?;
            tx.commit()?;
            Ok(Published { message, text })
        }).await?;
        self.events_changed();
        Ok(Some(published))
    }

    pub(super) fn start_tool(&self, bot: Uuid, event: &ToolProgress, destination: DestinationKind) {
        self.activities.start(bot, event.id, LogKind::Tool, &event.name, destination);
    }

    pub(crate) async fn record_tool(
        &self,
        bot: Uuid,
        event: ToolProgress,
        input: Option<ToolInput>,
    ) -> Result<bool> {
        let status = match event.status {
            ToolStatus::Running => {
                if !self.bot_exists(bot).await? {
                    return Ok(false);
                }
                let destination = match input.as_ref().map(|input| &input.destination) {
                    Some(ToolDestination::Desktop(_)) => DestinationKind::Desktop,
                    Some(ToolDestination::Mcp(_)) => DestinationKind::Mcp,
                    _ if event.name == "http_request" => DestinationKind::Http,
                    _ if event.device.is_some() => DestinationKind::Desktop,
                    _ => DestinationKind::Daemon,
                };
                self.start_tool(bot, &event, destination);
                return Ok(true);
            }
            ToolStatus::Completed => TerminalStatus::Completed,
            ToolStatus::Failed => TerminalStatus::Failed,
            ToolStatus::Cancelled => TerminalStatus::Cancelled,
            ToolStatus::Interrupted => TerminalStatus::Interrupted,
        };
        Ok(self.activities.finish(bot, event.id, LogKind::Tool, status,
            event.problem.as_ref().map(|problem| &problem.problem)))
    }

    pub(crate) async fn confirm_tool_retry(
        &self,
        _bot: Uuid,
        _call: Uuid,
        _caller: Option<Uuid>,
        _desktops: Desktops,
        _history: History,
    ) -> Result<ToolConfirmation> {
        Ok(ToolConfirmation::Unavailable)
    }
}
