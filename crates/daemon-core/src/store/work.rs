//! Durable work state for each authored input. Rig execution and credentials are process-local.

use std::borrow::Cow;
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use metheus_protocol::{Problem, ProblemBody, ProblemKind};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use uuid::Uuid;

use super::collaboration::{Phase, Work};
use super::recovery::{self, ReceiptOwner};
use super::{Admission, ConversationEvent, Store, events, notifications, restore_conversation};
use crate::activity_problems::INCOMPLETE_CONTEXT;
use crate::attachments;

#[cfg(test)]
mod tests;

/// The authored input that started the work.
#[derive(Clone, Copy, Debug)]
pub struct UserMessageSource {
    pub bot: Uuid,
    pub message_id: i64,
}

/// Authored chat still awaiting its first model dispatch, in message order.
#[derive(Debug, PartialEq, Eq)]
pub struct PendingDispatch {
    pub oldest_message_id: i64,
    pub latest_message_id: i64,
    pub message_count: usize,
    /// Unix milliseconds from the oldest pending message, even across restarts.
    pub pending_since_ms: i64,
}

/// Context for an already admitted input, reconstructed when it can run.
pub struct RecoveredTurn {
    pub admission: Admission,
    pub continuation: Option<Continuation>,
    pub after_interruption: bool,
}

#[derive(Default)]
pub struct Settlement {
    pub started: Vec<i64>,
    pub undelivered: Option<i64>,
    pub reports: Vec<ReportCoverage>,
}

/// A logical Subagent, including any replacement attempt for the same Run.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
pub struct SubagentId(pub Uuid);

impl SubagentId {
    /// All attempts of a Scheduled Task Run share its logical Subagent.
    pub fn scheduled(run: Uuid) -> Self {
        Self(run)
    }
}

/// A single request to a Subagent.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
pub struct DelegationId(pub Uuid);

/// The particular Delegation named by a Subagent Report.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Report {
    pub request: DelegationId,
    pub agent: SubagentId,
}

/// The named Delegation provides the report's provenance and is always covered.
/// Other Delegations answered by the same report need not be contiguous.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportCoverage {
    pub named: Report,
    pub additional: Vec<DelegationId>,
}

struct CoveredWork {
    row_id: i64,
    message: i64,
    turn: Uuid,
    waiting: bool,
}

fn read_covered(row: &rusqlite::Row<'_>) -> rusqlite::Result<CoveredWork> {
    Ok(CoveredWork {
        row_id: row.get(0)?,
        message: row.get(1)?,
        turn: Uuid::from_bytes(row.get(2)?),
        waiting: row.get(3)?,
    })
}

/// Recheck ownership in each transaction. A retired or mismatched named request
/// makes the whole report stale, even if another request is still live.
fn covered_work(
    db: &Connection,
    bot: Uuid,
    reports: &[ReportCoverage],
) -> Result<Vec<CoveredWork>> {
    let mut select = db.prepare_cached(
        "SELECT d.id, w.message_id, w.turn_id, w.status = 'waiting'
         FROM conversation_delegations d JOIN conversation_work w ON w.message_id = d.message_id
         JOIN messages m ON m.id = w.message_id AND m.bot_id = d.bot_id
         WHERE d.bot_id = ?1 AND d.agent = ?2 AND d.request = ?3
           AND w.status IN ('waiting', 'running')",
    )?;
    let mut covered = Vec::new();
    for report in reports {
        let mut lookup = |request| {
            select
                .query_row(
                    params![bot.as_bytes(), report.named.agent, request],
                    read_covered,
                )
                .optional()
        };
        let Some(named) = lookup(report.named.request)? else {
            continue;
        };
        covered.push(named);
        for &request in &report.additional {
            covered.extend(lookup(request)?);
        }
    }
    Ok(covered)
}

impl rusqlite::ToSql for SubagentId {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok(self.0.to_string().into())
    }
}

impl rusqlite::ToSql for DelegationId {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok(self.0.to_string().into())
    }
}

#[derive(Debug, Clone, Copy)]
pub enum TurnFailure {
    ContextRetryable,
    ContextAfterTools,
    ProviderAuthentication,
    ProviderRateLimit,
    ProviderUnavailable,
    DaemonInterrupted,
    EmptyModelReply,
    BotFailed,
    InterimReplyUnsaved,
    DispatchUnsaved,
}

impl TurnFailure {
    pub(crate) fn is_retryable_infrastructure(self) -> bool {
        self.diagnostic().0.is_retryable_infrastructure()
    }

    fn diagnostic(self) -> (Problem, &'static str) {
        match self {
            Self::ContextRetryable => (Problem::TurnContextRetryable, INCOMPLETE_CONTEXT),
            Self::ContextAfterTools => (
                Problem::TurnContextAfterTools,
                "The Turn exceeded the model context after tool execution",
            ),
            Self::ProviderAuthentication => (
                Problem::TurnProviderAuthenticationFailed,
                "The model provider rejected authentication",
            ),
            Self::ProviderRateLimit => (
                Problem::TurnProviderRateLimited,
                "The model provider rate-limited the request",
            ),
            Self::ProviderUnavailable => (
                Problem::TurnProviderUnavailable,
                "The model provider's connection or service failed",
            ),
            Self::DaemonInterrupted => (
                Problem::TurnDaemonInterrupted,
                "The Agent Daemon restarted before the Turn finished",
            ),
            Self::EmptyModelReply => (
                Problem::TurnEmptyModelReply,
                "The model returned no usable reply",
            ),
            Self::BotFailed => (
                Problem::TurnBotFailed,
                "The Bot's Turn failed without an infrastructure fault",
            ),
            Self::DispatchUnsaved => (
                Problem::TurnResultUnsaved,
                "The Agent Daemon could not store first model dispatch",
            ),
            Self::InterimReplyUnsaved => (
                Problem::TurnResultUnsaved,
                "The Agent Daemon could not store the Interim Reply",
            ),
        }
    }

    pub fn problem(self) -> ProblemBody {
        let (code, message) = self.diagnostic();
        ProblemBody::new(code, Cow::Borrowed(message))
    }

    const fn work_status(self) -> &'static str {
        match self {
            Self::ContextRetryable | Self::DaemonInterrupted => "interrupted",
            _ => "failed",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Retry {
    Queued,
    Unavailable,
    NotFound,
}

pub struct Continuation {
    pub messages: Vec<i64>,
    pub completed_effects: Vec<String>,
}

fn read_turn(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<Uuid>> {
    row.get::<_, Option<[u8; 16]>>(column)
        .map(|id| id.map(Uuid::from_bytes))
}

fn retryable_work(status: &str, problem: Option<&str>) -> bool {
    match (status, problem) {
        // Older daemons persisted restart interruption without a problem body.
        ("interrupted", None) => true,
        ("interrupted" | "failed", Some(problem)) => {
            serde_json::from_str::<ProblemBody>(problem).is_ok_and(|body| {
                matches!(body.problem, ProblemKind::Daemon(code) if code.is_retryable_infrastructure())
            })
        }
        _ => false,
    }
}

fn status_event(
    db: &Connection,
    source: UserMessageSource,
    status: &str,
    configured: bool,
) -> Result<()> {
    let position = super::timeline::update_work(db, source.message_id, status)?;
    super::timeline::publish_item(db, source.bot, position, configured)
}

pub(super) fn admit(db: &Connection, source: UserMessageSource) -> Result<()> {
    // Both kinds of Card Response are recorded before admission, including
    // composed actions that share the user role with ordinary chat.
    db.execute(
        "INSERT INTO conversation_work (message_id, status, awaiting_first_dispatch)
         VALUES (?1, 'queued', NOT EXISTS (SELECT 1 FROM card_responses WHERE message_id = ?1))",
        [source.message_id],
    )?;
    status_event(db, source, "queued", true)
}

pub(super) fn pending_dispatch(db: &Connection, bot: Uuid) -> Result<Option<PendingDispatch>> {
    Ok(db
        .query_row(
            "SELECT pending.oldest, pending.latest, pending.total, m.created_at
             FROM (SELECT min(w.message_id) AS oldest, max(w.message_id) AS latest, count(*) AS total
                   FROM conversation_work w WHERE w.awaiting_first_dispatch = 1
                   AND EXISTS (SELECT 1 FROM messages WHERE id = w.message_id AND bot_id = ?1)
             ) pending JOIN messages m ON m.id = pending.oldest",
            [bot.as_bytes()],
            |row| {
                Ok(PendingDispatch {
                    oldest_message_id: row.get(0)?,
                    latest_message_id: row.get(1)?,
                    message_count: row.get(2)?,
                    pending_since_ms: row.get(3)?,
                })
            },
        )
        .optional()?)
}

/// Only Message can enter generic recovery, steering and chat batching.
#[derive(Debug, Clone, Copy)]
pub(crate) enum QueuedWork {
    Message(UserMessageSource),
    Collaboration(Work),
}

pub(super) fn read_queued(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueuedWork> {
    let phase = match row.get_ref(2)?.as_str()? {
        "message" => return Ok(QueuedWork::Message(read_source(row)?)),
        "answer" => Phase::Answer,
        "report" => Phase::Report,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(QueuedWork::Collaboration(Work {
        bot: Uuid::from_bytes(row.get(0)?),
        phase,
        order: row.get(3)?,
        request: Uuid::from_bytes(row.get(4)?),
    }))
}

/// A wake can be duplicated or arrive out of order. The writer checks the
/// persisted order including ordinary chat again when acquiring the slot.
pub(super) fn claimable(db: &Connection, work: Work) -> Result<bool> {
    let next = db
        .query_row(
            "SELECT w.work_id, w.request_id, w.kind FROM conversation_work w
         LEFT JOIN messages m ON m.id=w.message_id
         LEFT JOIN collaboration_requests r ON r.id=w.request_id
         WHERE w.status IN ('queued','running') AND CASE w.kind
             WHEN 'answer' THEN r.recipient WHEN 'report' THEN r.sender ELSE m.bot_id END = ?1
         ORDER BY w.status='running' DESC, w.work_id LIMIT 1",
            [work.bot.as_bytes()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<[u8; 16]>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(next.is_some_and(|(order, request, kind)| {
        order == work.order
            && request == Some(*work.request.as_bytes())
            && kind == work.phase.kind()
    }))
}

pub(super) fn restart(db: &mut Connection, configured: bool) -> Result<()> {
    let tx = db.transaction()?;
    super::collaboration::restart(&tx)?;
    let select = |condition| -> Result<Vec<UserMessageSource>> {
        let mut query = tx.prepare_cached(
            "SELECT m.bot_id, w.message_id FROM conversation_work w
             JOIN messages m ON m.id = w.message_id WHERE w.status = ?1 ORDER BY w.message_id",
        )?;
        Ok(query
            .query_map([condition], read_source)?
            .collect::<rusqlite::Result<_>>()?)
    };
    let interruption = serde_json::to_string(&TurnFailure::DaemonInterrupted.problem())?;
    for status in ["running", "waiting"] {
        for source in select(status)? {
            tx.execute(
                "UPDATE conversation_work SET status = 'interrupted', problem = ?2,
                 awaiting_first_dispatch = 0 WHERE message_id = ?1",
                params![source.message_id, interruption],
            )?;
            status_event(&tx, source, "interrupted", configured)?;
        }
    }
    tx.execute("DELETE FROM conversation_delegations", [])?;
    if !configured {
        for source in select("queued")? {
            status_event(&tx, source, "queued", false)?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Inspect the immediately preceding work for this Bot, including any
/// intervening card or retry. Neither should inherit an earlier interruption.
fn follows_interruption(db: &Connection, source: UserMessageSource) -> Result<bool> {
    let prior = db
        .query_row(
            "SELECT w.status = 'interrupted' AND w.retry_leader IS NULL AND r.message_id IS NULL,
                w.problem
         FROM messages m JOIN conversation_work w ON w.message_id = m.id
         LEFT JOIN card_responses r ON r.message_id = m.id
         WHERE m.bot_id = ?1 AND m.id < ?2 ORDER BY m.id DESC LIMIT 1",
            params![source.bot.as_bytes(), source.message_id],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()?;
    let Some((true, problem)) = prior else {
        return Ok(false);
    };
    // Legacy restart interruptions have no problem body. Context refusals
    // also use `interrupted`, but do not indicate a daemon restart.
    Ok(problem.is_none_or(|json| {
        serde_json::from_str::<ProblemBody>(&json).is_ok_and(|body| {
            matches!(
                body.problem,
                ProblemKind::Daemon(Problem::TurnDaemonInterrupted)
            )
        })
    }))
}

fn read_source(row: &rusqlite::Row<'_>) -> rusqlite::Result<UserMessageSource> {
    Ok(UserMessageSource {
        bot: Uuid::from_bytes(row.get(0)?),
        message_id: row.get(1)?,
    })
}

pub(super) fn source_message(
    db: &Connection,
    bot: Uuid,
    report: &Report,
) -> rusqlite::Result<Option<i64>> {
    db.query_row(
        "SELECT message_id FROM conversation_delegations WHERE bot_id = ?1 AND agent = ?2 AND request = ?3",
        params![bot.as_bytes(), report.agent, report.request],
        |row| row.get(0),
    ).optional()
}

impl Store {
    pub fn report_source(&self, bot: Uuid, report: &Report) -> Result<Option<UserMessageSource>> {
        let db = self.db.checkout()?;
        let message_id = source_message(&db.connection, bot, report)?;
        Ok(message_id.map(|message_id| UserMessageSource { bot, message_id }))
    }

    pub(crate) async fn consume_report(
        &self,
        bot: Uuid,
        report: ReportCoverage,
        outcome: Result<(), TurnFailure>,
    ) -> Result<()> {
        let live = self.live.clone();
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            let finished = settle_report(&tx, bot, report, outcome)?;
            tx.commit()?;
            live.report_consumed(bot, &finished);
            Ok(())
        })
        .await?;
        self.events_changed();
        Ok(())
    }

    /// Restore both kinds of foreground work in one order without giving
    /// internal work a Message identity or synthesizing an authored input.
    pub(crate) async fn ordered_queue(&self) -> Result<Vec<QueuedWork>> {
        self.run(|db| {
            let mut query = db.connection.prepare_cached(
                "SELECT CASE w.kind WHEN 'answer' THEN r.recipient WHEN 'report' THEN r.sender ELSE m.bot_id END,
                        w.message_id, w.kind, w.work_id, w.request_id
                 FROM conversation_work w LEFT JOIN messages m ON m.id = w.message_id
                 LEFT JOIN collaboration_requests r ON r.id = w.request_id
                 WHERE w.status = 'queued' AND (w.retry_leader IS NULL OR w.retry_leader = w.message_id)
                 ORDER BY w.work_id",
            )?;
            Ok(query.query_map([], read_queued)?.collect::<rusqlite::Result<_>>()?)
        }).await
    }

    #[cfg(test)]
    pub(crate) async fn recovery_queue(&self) -> Result<Vec<UserMessageSource>> {
        Ok(self
            .ordered_queue()
            .await?
            .into_iter()
            .filter_map(|work| match work {
                QueuedWork::Message(source) => Some(source),
                QueuedWork::Collaboration(_) => None,
            })
            .collect())
    }

    pub fn load_queued(
        &self,
        source: UserMessageSource,
        history: super::History,
    ) -> Result<Option<RecoveredTurn>> {
        let mut lease = self.db.checkout()?;
        let db = &mut *lease;
        let Some(model) = db.settings.admission_snapshot() else {
            return Ok(None);
        };
        let history = match history {
            super::History::Restore => Some(Box::new(
                restore_conversation(&db.connection, source.bot)?.context("load queued Bot")?,
            )),
            super::History::Live => None,
        };
        let (text, desktop, card_response, previous, retry_leader) = db.connection.query_row(
            "SELECT m.text, d.message_id IS NOT NULL, d.sender, r.response, w.turn_id, w.retry_leader
             FROM messages m JOIN conversation_work w ON w.message_id = m.id
             LEFT JOIN desktop_work d ON d.message_id = m.id
             LEFT JOIN card_responses r ON r.message_id = m.id
             WHERE m.bot_id = ?1 AND w.message_id = ?2 AND w.status = 'queued'",
            params![source.bot.as_bytes(), source.message_id],
            |row| {
                let desktop = row
                    .get::<_, bool>(1)?
                    .then(|| row.get(2).map(Uuid::from_bytes))
                    .transpose()?;
                Ok((
                    row.get(0)?,
                    desktop,
                    super::card_responses::read_json(row, 3)?,
                    read_turn(row, 4)?,
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )?;
        // Only the first fresh chat after the interrupted work gets a note. A
        // retry keeps its old turn ID, even when it has no continuation leader.
        let after_interruption = previous.is_none()
            && card_response.is_none()
            && follows_interruption(&db.connection, source)?;
        let continuation = if let (Some(leader), Some(previous)) = (retry_leader, previous) {
            ensure!(
                leader == source.message_id,
                "queued continuation has a different leader"
            );
            let mut query = db.connection.prepare_cached(
                "SELECT message_id FROM conversation_work WHERE retry_leader = ?1 AND status = 'queued' ORDER BY message_id",
            )?;
            let messages = query
                .query_map([leader], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let completed_effects = recovery::completed_effect_labels(recovery::effect_receipts(
                &db.connection,
                source.bot,
                ReceiptOwner::Turn(previous),
            )?);
            Some(Continuation {
                messages,
                completed_effects,
            })
        } else {
            None
        };
        let input_ids = continuation.as_ref().map_or_else(
            || std::slice::from_ref(&source.message_id),
            |continuation| continuation.messages.as_slice(),
        );
        let mut stored_attachments = Vec::new();
        for &id in input_ids {
            stored_attachments.extend(attachments::for_message(&db.connection, id)?);
        }
        let attachments =
            db.library
                .prompt_attachments(&db.connection, source.bot, stored_attachments);
        Ok(Some(RecoveredTurn {
            admission: Admission::Accepted {
                history,
                message_id: source.message_id,
                text,
                card_response,
                attachments,
                desktop,
                model,
                execution: super::ActiveExecution::admit(&db.active_executions),
            },
            continuation,
            after_interruption,
        }))
    }

    pub(crate) async fn retry(&self, source: UserMessageSource) -> Result<Retry> {
        let retry = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let current = tx.query_row(
                    "SELECT w.status, w.problem, w.turn_id, w.retry_leader IS NOT NULL
                     FROM conversation_work w JOIN messages m ON m.id = w.message_id
                     WHERE m.bot_id = ?1 AND w.message_id = ?2",
                    params![source.bot.as_bytes(), source.message_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, read_turn(row, 2)?, row.get::<_, bool>(3)?)),
                ).optional()?;
                let Some((status, problem, previous, continuing)) = current else {
                    return Ok(Retry::NotFound);
                };
                if !retryable_work(&status, problem.as_deref()) {
                    return Ok(Retry::Unavailable);
                }
                let mut members = vec![source.message_id];
                let mut continuation = continuing;
                if let Some(turn) = previous {
                    let mut work = tx.prepare_cached(
                        "SELECT w.message_id, w.status, w.problem
                         FROM conversation_work w JOIN messages m ON m.id = w.message_id
                         WHERE w.turn_id = ?1 AND m.bot_id = ?2 AND w.message_id != ?3",
                    )?;
                    for row in work.query_map(params![turn.as_bytes(), source.bot.as_bytes(), source.message_id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?))
                    })? {
                        let (id, status, problem) = row?;
                        if retryable_work(&status, problem.as_deref()) {
                            members.push(id);
                        }
                    }
                    continuation |= members.len() > 1 || has_partial_progress(&tx, source.bot, turn)?;
                }
                let leader = continuation.then_some(source.message_id);
                let configured = db.settings.is_configured();
                for message_id in members {
                    // Outstanding reports can still arrive as background results. They must
                    // no longer settle the new attempt against this authored input.
                    tx.execute(
                        "DELETE FROM conversation_delegations WHERE message_id = ?1",
                        [message_id],
                    )?;
                    // The writer appends Recover at admission. Move every member to
                    // the same end of the durable queue, including non-leaders
                    // checked by claimable. Keep message IDs and desktop ownership.
                    tx.execute(
                        "UPDATE conversation_work SET work_id = (SELECT max(work_id) + 1 FROM conversation_work),
                         status = 'queued', problem = NULL, retry_leader = ?2,
                         awaiting_first_dispatch = 0 WHERE message_id = ?1",
                        params![message_id, leader],
                    )?;
                    status_event(&tx, UserMessageSource { message_id, ..source }, "queued", configured)?;
                }
                tx.commit()?;
                Ok(Retry::Queued)
            })
            .await?;
        if matches!(retry, Retry::Queued) {
            self.events_changed();
        }
        Ok(retry)
    }

    pub async fn start_work(
        &self,
        bot: Uuid,
        turn: Uuid,
        sources: Vec<UserMessageSource>,
        reports: Vec<ReportCoverage>,
    ) -> Result<Vec<i64>> {
        let started = self.run(move |db| {
            let tx = db.connection.transaction()?;
            let mut started = Vec::new();
            for source in sources {
                let (previous, leader) = tx.query_row(
                    "SELECT turn_id, retry_leader FROM conversation_work
                     WHERE message_id = ?1 AND status = 'queued'",
                    [source.message_id],
                    |row| Ok((read_turn(row, 0)?, row.get::<_, Option<i64>>(1)?)),
                )?;
                let mut update = tx.prepare_cached(
                    "UPDATE conversation_work SET status = 'running', turn_id = ?2
                     WHERE status = 'queued' AND (message_id = ?1 OR retry_leader = ?1) RETURNING message_id",
                )?;
                let ids = update.query_map(params![source.message_id, turn.as_bytes()], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                if let (Some(previous), Some(leader)) = (previous, leader) {
                    ensure!(leader == source.message_id, "only the continuation leader can start work");
                    recovery::transfer_effect_receipts(&tx, source.bot, ReceiptOwner::Turn(previous), ReceiptOwner::Turn(turn))?;
                }
                started.extend(ids);
            }
            for &message_id in &started {
                status_event(&tx, UserMessageSource { bot, message_id }, "running", true)?;
            }
            let mut previous_turns = BTreeSet::new();
            let mut waiting = BTreeSet::new();
            for work in covered_work(&tx, bot, &reports)? {
                if !work.waiting || !waiting.insert(work.message) || work.turn == turn {
                    continue;
                }
                tx.execute(
                    "UPDATE conversation_work SET turn_id = ?2 WHERE message_id = ?1",
                    params![work.message, turn.as_bytes()],
                )?;
                previous_turns.insert(work.turn);
            }
            started.extend(waiting);
            for previous in previous_turns {
                let from = ReceiptOwner::Turn(previous);
                let to = ReceiptOwner::Turn(turn);
                if needs_receipts(&tx, previous)? {
                    // Coalesced inputs can be waiting for reports from different Subagents.
                    recovery::copy_effect_receipts(&tx, bot, from, to)?;
                } else {
                    recovery::transfer_effect_receipts(&tx, bot, from, to)?;
                }
            }
            tx.commit()?;
            Ok(started)
        }).await?;
        self.events_changed();
        Ok(started)
    }

    pub(crate) async fn acknowledge_dispatch(
        &self,
        bot: Uuid,
        turn: Uuid,
        message_ids: Vec<i64>,
    ) -> Result<()> {
        let changed = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let mut update = tx.prepare_cached(
                    "UPDATE conversation_work SET awaiting_first_dispatch = 0
                     WHERE message_id = ?1 AND turn_id = ?2 AND status = 'running'
                       AND awaiting_first_dispatch = 1
                       AND EXISTS (SELECT 1 FROM messages WHERE id = ?1 AND bot_id = ?3)",
                )?;
                let mut changed = false;
                for id in message_ids {
                    changed |= update.execute(params![id, turn.as_bytes(), bot.as_bytes()])? != 0;
                }
                drop(update);
                tx.commit()?;
                Ok(changed)
            })
            .await?;
        if changed {
            self.events_changed();
        }
        Ok(())
    }

    pub(crate) async fn add_delegation(
        &self,
        source: UserMessageSource,
        turn: Uuid,
        report: Report,
    ) -> Result<()> {
        self.run(move |db| {
            db.connection.execute(
                "INSERT INTO conversation_delegations (bot_id, agent, request, message_id)
                 SELECT ?1, ?2, ?3, ?4 FROM conversation_work
                 WHERE message_id = ?4 AND turn_id = ?5 AND status IN ('running', 'waiting')",
                params![
                    source.bot.as_bytes(),
                    report.agent,
                    report.request,
                    source.message_id,
                    turn.as_bytes(),
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn fail_work(
        &self,
        bot: Uuid,
        turn_id: Uuid,
        work: Settlement,
        failure: TurnFailure,
    ) -> Result<ConversationEvent> {
        let event = self
            .run_turn_settlement(bot, turn_id, move |db| {
                let tx = db.connection.transaction()?;
                let finished = settle(&tx, bot, work, Some(turn_id), Err(failure))?;
                let data = serde_json::to_string(&super::TurnEvent {
                    turn_id,
                    data: FailedTurn {
                        problem: failure.problem(),
                        message_id: finished.last().copied(),
                    },
                })?;
                let event = events::append(&tx, bot, "error", data)?;
                if failure.is_retryable_infrastructure() {
                    notifications::append_actionable_failure(
                        &tx,
                        bot,
                        metheus_protocol::NotificationDestination::Conversation,
                    )?;
                }
                tx.commit()?;
                Ok((event, finished))
            })
            .await?;
        self.events_changed();
        Ok(event)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FailedTurn {
    #[serde(flatten)]
    problem: ProblemBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<i64>,
}

/// A Turn can own several messages at different stages of recovery.
pub(super) fn needs_receipts(db: &Connection, turn: Uuid) -> rusqlite::Result<bool> {
    let mut query = db.prepare_cached(
        "SELECT status, problem FROM conversation_work WHERE turn_id = ?1 AND status != 'completed'",
    )?;
    let mut rows = query.query([turn.as_bytes()])?;
    while let Some(row) = rows.next()? {
        let status = row.get_ref(0)?.as_str()?;
        if matches!(status, "queued" | "running" | "waiting" | "interrupted")
            || retryable_work(status, row.get_ref(1)?.as_str_or_null()?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_partial_progress(db: &Connection, bot: Uuid, turn: Uuid) -> Result<bool> {
    let committed: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM conversation_events WHERE bot_id = ?1 AND name = 'committed'
           AND json_extract(data, '$.turnId') = ?2 AND json_extract(data, '$.interim') = 1)
             OR EXISTS (SELECT 1 FROM external_effect_guards WHERE bot_id = ?1 AND receipt_turn_id = ?3)",
        params![bot.as_bytes(), turn.to_string(), turn.as_bytes()],
        |row| row.get(0),
    )?;
    Ok(committed || !recovery::effect_receipts(db, bot, ReceiptOwner::Turn(turn))?.is_empty())
}

/// Apply a report that bypasses a parent Turn, using the actual outcome.
pub(super) fn settle_report(
    tx: &rusqlite::Transaction<'_>,
    bot: Uuid,
    report: ReportCoverage,
    outcome: Result<(), TurnFailure>,
) -> Result<Vec<i64>> {
    settle(
        tx,
        bot,
        Settlement {
            reports: vec![report],
            ..Settlement::default()
        },
        None,
        outcome,
    )
}

/// Unlike a Subagent failure the Bot can handle, a terminal Run failure is
/// final for its corrections. Record it even if the Bot is still acknowledging
/// the change or the same message is waiting on other Delegations.
pub(super) fn settle_run(
    db: &rusqlite::Transaction<'_>,
    bot: Uuid,
    correction: ReportCoverage,
    outcome: Result<(), TurnFailure>,
) -> Result<Vec<i64>> {
    let covered = covered_work(db, bot, &[correction])?;
    if let Err(failure) = outcome {
        let problem = serde_json::to_string(&failure.problem())?;
        for work in &covered {
            db.execute(
                "UPDATE conversation_work SET problem = ?2 WHERE message_id = ?1",
                params![work.message, problem],
            )?;
        }
    }
    settle_covered(db, bot, Settlement::default(), None, outcome, covered)
}

/// A user stop retires every request to this Run. There is no report to deliver
/// and no failure to retry. Other Subagents can still owe the same message work.
pub(super) fn stop_run(db: &rusqlite::Transaction<'_>, bot: Uuid, run: Uuid) -> Result<Vec<i64>> {
    let mut query = db.prepare_cached(
        "SELECT d.id, w.message_id, w.turn_id, w.status = 'waiting'
         FROM conversation_delegations d JOIN conversation_work w ON w.message_id = d.message_id
         WHERE d.bot_id = ?1 AND d.agent = ?2 AND w.status IN ('waiting', 'running')",
    )?;
    let covered = query
        .query_map(
            params![bot.as_bytes(), SubagentId::scheduled(run)],
            read_covered,
        )?
        .collect::<rusqlite::Result<_>>()?;
    settle_covered(db, bot, Settlement::default(), None, Ok(()), covered)
}

pub(super) fn settle(
    db: &rusqlite::Transaction<'_>,
    bot: Uuid,
    work: Settlement,
    turn_id: Option<Uuid>,
    outcome: Result<(), TurnFailure>,
) -> Result<Vec<i64>> {
    let covered = covered_work(db, bot, &work.reports)?;
    settle_covered(db, bot, work, turn_id, outcome, covered)
}

fn settle_covered(
    db: &rusqlite::Transaction<'_>,
    bot: Uuid,
    mut work: Settlement,
    turn_id: Option<Uuid>,
    outcome: Result<(), TurnFailure>,
    covered: Vec<CoveredWork>,
) -> Result<Vec<i64>> {
    if let Some(turn) = turn_id {
        let mut query = db.prepare_cached(
            "SELECT message_id FROM conversation_work WHERE turn_id = ?1 AND status = 'running'",
        )?;
        work.started.extend(
            query
                .query_map([turn.as_bytes()], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?,
        );
    }
    let (terminal, problem) = match outcome {
        Ok(()) => ("completed", None),
        Err(failure) => (
            failure.work_status(),
            Some(serde_json::to_string(&failure.problem())?),
        ),
    };
    let mut owners = BTreeSet::from_iter(turn_id);
    for covered in covered {
        if turn_id.is_some_and(|turn| turn != covered.turn) {
            continue;
        }
        db.execute(
            "DELETE FROM conversation_delegations WHERE bot_id = ?1 AND id = ?2",
            params![bot.as_bytes(), covered.row_id],
        )?;
        if turn_id.is_none() {
            // A result can arrive while the Bot is still answering the user.
            // Only the parent Turn can finish work it is still handling.
            if !covered.waiting {
                continue;
            }
            owners.insert(covered.turn);
        }
        work.started.push(covered.message);
    }
    work.started.sort_unstable();
    work.started.dedup();
    let mut finished = Vec::new();
    for id in work.started {
        let state: Option<String> = db
            .query_row(
                "UPDATE conversation_work SET (status, problem, awaiting_first_dispatch) = (
                    SELECT CASE WHEN waiting THEN 'waiting'
                                WHEN ?2 = 'completed' AND problem IS NOT NULL THEN 'failed'
                                ELSE ?2 END,
                           CASE WHEN waiting THEN problem ELSE COALESCE(?3, problem) END,
                           CASE WHEN waiting THEN awaiting_first_dispatch ELSE 0 END
                    FROM (SELECT (?2 = 'completed' OR ?4) AND EXISTS (
                        SELECT 1 FROM conversation_delegations WHERE message_id = ?1
                    ) AS waiting)
                 ) WHERE message_id = ?1 AND status IN ('running', 'waiting')
                     AND (?5 IS NULL OR turn_id = ?5) RETURNING status",
                params![
                    id,
                    terminal,
                    problem,
                    turn_id.is_none(),
                    turn_id.map(Uuid::into_bytes)
                ],
                |row| row.get(0),
            )
            .optional()?;
        if matches!(
            state.as_deref(),
            Some("completed" | "failed" | "interrupted")
        ) {
            finished.push(id);
        }
        if let Some(state) = state {
            status_event(
                db,
                UserMessageSource {
                    bot,
                    message_id: id,
                },
                &state,
                true,
            )?;
        }
    }
    if let Some(id) = work.undelivered {
        let status = if terminal == "interrupted" {
            "interrupted"
        } else {
            "failed"
        };
        let mut update = db.prepare_cached(
            "UPDATE conversation_work SET status = ?2, problem = ?3, awaiting_first_dispatch = 0
             WHERE status = 'queued' AND (message_id = ?1 OR retry_leader = ?1) RETURNING message_id, turn_id",
        )?;
        let ids = update
            .query_map(params![id, status, problem], |row| {
                Ok((row.get(0)?, read_turn(row, 1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (message_id, previous) in ids {
            owners.extend(previous);
            status_event(db, UserMessageSource { bot, message_id }, status, true)?;
            finished.push(message_id);
        }
    }
    for owner in owners {
        if !needs_receipts(db, owner)? {
            recovery::clear_effect_receipts(db, bot, ReceiptOwner::Turn(owner))?;
        }
    }
    Ok(finished)
}
