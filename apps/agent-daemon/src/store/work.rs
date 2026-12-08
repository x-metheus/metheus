//! Durable work state for each authored input. Rig execution and credentials are process-local.

use std::borrow::Cow;

use anyhow::{Context, Result, ensure};
use metheus_protocol::{Problem, ProblemBody};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::{Admission, ConversationEvent, Store, events, notifications, restore_conversation};
use crate::agent::conversation::UserMessageSource;
use crate::attachments;
use crate::desktop_tools::DesktopSource;

#[derive(Default)]
pub(crate) struct Settlement {
    pub(crate) started: Vec<i64>,
    pub(crate) undelivered: Option<i64>,
    pub(crate) reports: Vec<Report>,
}

pub(crate) struct Report {
    pub(crate) request: String,
    pub(crate) agent: String,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TurnFailure {
    ContextRetryable,
    ContextAfterTools,
    ProviderAuthentication,
    ProviderRateLimit,
    IncompleteReply,
    InterimReplyUnsaved,
}

impl TurnFailure {
    pub(crate) fn from_provider_status(status: Option<u16>) -> Option<Self> {
        match status {
            Some(401 | 403) => Some(Self::ProviderAuthentication),
            Some(429) => Some(Self::ProviderRateLimit),
            _ => None,
        }
    }

    fn diagnostic(self) -> (Problem, &'static str) {
        match self {
            Self::ContextRetryable => (
                Problem::TurnContextRetryable,
                crate::agent::memory::INCOMPLETE_CONTEXT,
            ),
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
            Self::IncompleteReply => (
                Problem::TurnReplyIncomplete,
                "Rig did not complete a reply; check the model and provider configuration",
            ),
            Self::InterimReplyUnsaved => (
                Problem::TurnResultUnsaved,
                "The Agent Daemon could not store the Interim Reply",
            ),
        }
    }

    fn problem(self) -> ProblemBody {
        let (code, message) = self.diagnostic();
        ProblemBody::new(code, Cow::Borrowed(message))
    }

    const fn work_status(self) -> &'static str {
        match self {
            Self::ContextRetryable => "interrupted",
            _ => "failed",
        }
    }
}

pub(crate) enum Retry {
    Queued,
    NotInterrupted,
    DesktopConfirmation,
    NotFound,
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
    db.execute(
        "INSERT INTO conversation_work (message_id, status) VALUES (?1, 'queued')",
        [source.message_id],
    )?;
    status_event(db, source, "queued", true)
}

pub(super) fn restart(db: &mut Connection, configured: bool) -> Result<()> {
    let tx = db.transaction()?;
    let select = |condition| -> Result<Vec<UserMessageSource>> {
        let mut query = tx.prepare_cached(
            "SELECT m.bot_id, w.message_id FROM conversation_work w
             JOIN messages m ON m.id = w.message_id WHERE w.status = ?1 ORDER BY w.message_id",
        )?;
        Ok(query
            .query_map([condition], read_source)?
            .collect::<rusqlite::Result<_>>()?)
    };
    for status in ["running", "waiting"] {
        for source in select(status)? {
            tx.execute(
                "UPDATE conversation_work SET status = 'interrupted' WHERE message_id = ?1",
                [source.message_id],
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

fn read_source(row: &rusqlite::Row<'_>) -> rusqlite::Result<UserMessageSource> {
    Ok(UserMessageSource {
        bot: Uuid::from_bytes(row.get(0)?),
        message_id: row.get(1)?,
    })
}

impl Store {
    pub(crate) fn report_source(
        &self,
        bot: Uuid,
        report: &Report,
    ) -> Result<Option<UserMessageSource>> {
        let db = self.db.lock().expect("SQLite connection lock poisoned");
        let message_id = db.connection.query_row(
            "SELECT message_id FROM conversation_delegations WHERE bot_id = ?1 AND request = ?2",
            params![bot.as_bytes(), report.request],
            |row| row.get(0),
        ).optional()?;
        Ok(message_id.map(|message_id| UserMessageSource { bot, message_id }))
    }

    pub(crate) async fn consume_report(&self, bot: Uuid, report: Report) -> Result<()> {
        let live = self.live.clone();
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            let finished = settle(
                &tx,
                bot,
                Settlement {
                    reports: vec![report],
                    ..Settlement::default()
                },
                Err(TurnFailure::IncompleteReply),
            )?;
            tx.commit()?;
            live.report_consumed(bot, &finished);
            Ok(())
        })
        .await?;
        self.events_changed();
        Ok(())
    }

    pub(crate) async fn recovery_queue(&self) -> Result<Vec<UserMessageSource>> {
        self.run(|db| {
            let mut query = db.connection.prepare_cached(
                "SELECT m.bot_id, w.message_id FROM conversation_work w
                 JOIN messages m ON m.id = w.message_id
                 WHERE w.status = 'queued' ORDER BY w.message_id",
            )?;
            Ok(query
                .query_map([], read_source)?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub(crate) fn load_queued(
        &self,
        source: UserMessageSource,
        history: super::History,
    ) -> Result<Option<Admission>> {
        let db = self.db.lock().expect("SQLite connection lock poisoned");
        let Some(model) = db.settings.connection() else {
            return Ok(None);
        };
        let history = match history {
            super::History::Restore => Some(Box::new(
                restore_conversation(&db.connection, source.bot)?.context("load queued Bot")?,
            )),
            super::History::Live => None,
        };
        let (text, desktop, card_response) = db.connection.query_row(
            "SELECT m.text, d.message_id IS NOT NULL, d.sender, r.response
             FROM messages m JOIN conversation_work w ON w.message_id = m.id
             LEFT JOIN desktop_work d ON d.message_id = m.id
             LEFT JOIN card_responses r ON r.message_id = m.id
             WHERE m.bot_id = ?1 AND w.message_id = ?2 AND w.status = 'queued'",
            params![source.bot.as_bytes(), source.message_id],
            |row| {
                let desktop = row
                    .get::<_, bool>(1)?
                    .then(|| row.get(2).map(|id| DesktopSource(Uuid::from_bytes(id))))
                    .transpose()?;
                Ok((
                    row.get(0)?,
                    desktop,
                    super::card_responses::read_json(row, 3)?,
                ))
            },
        )?;
        Ok(Some(Admission::Accepted {
            history,
            message_id: source.message_id,
            text,
            card_response,
            attachments: attachments::for_message(&db.connection, source.message_id)?,
            desktop,
            model,
        }))
    }

    pub(crate) async fn retry(&self, source: UserMessageSource) -> Result<Retry> {
        let retry = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let status: Option<String> = tx.query_row(
                "SELECT w.status FROM conversation_work w JOIN messages m ON m.id = w.message_id
                 WHERE m.bot_id = ?1 AND w.message_id = ?2",
                params![source.bot.as_bytes(), source.message_id],
                |row| row.get(0),
            ).optional()?;
                match status.as_deref() {
                    None => return Ok(Retry::NotFound),
                    Some("interrupted") => {}
                    Some(_) => return Ok(Retry::NotInterrupted),
                }
                if super::tools::has_interrupted_desktop_tool(&tx, source.bot, |input, _| {
                    input.source == Some(source.message_id)
                })?
                {
                    return Ok(Retry::DesktopConfirmation);
                }
                tx.execute(
                    "UPDATE conversation_work SET status = 'queued', problem = NULL WHERE message_id = ?1",
                    [source.message_id],
                )?;
                status_event(&tx, source, "queued", db.settings.connection().is_some())?;
                tx.commit()?;
                Ok(Retry::Queued)
            })
            .await?;
        if matches!(retry, Retry::Queued) {
            self.events_changed();
        }
        Ok(retry)
    }

    pub(crate) async fn start_work(&self, sources: Vec<UserMessageSource>) -> Result<()> {
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            for source in sources {
                let changed = tx.execute(
                    "UPDATE conversation_work SET status = 'running'
                     WHERE message_id = ?1 AND status = 'queued'",
                    [source.message_id],
                )?;
                ensure!(changed == 1, "work {} is not queued", source.message_id);
                status_event(&tx, source, "running", true)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
        self.events_changed();
        Ok(())
    }

    pub(crate) async fn add_delegation(
        &self,
        source: UserMessageSource,
        report: Report,
    ) -> Result<()> {
        self.run(move |db| {
            db.connection.execute(
                "INSERT INTO conversation_delegations (bot_id, agent, request, message_id)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    source.bot.as_bytes(),
                    report.agent,
                    report.request,
                    source.message_id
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
                let data = serde_json::to_string(&super::TurnEvent {
                    turn_id,
                    data: failure.problem(),
                })?;
                let event = events::append(&tx, bot, "error", data)?;
                let finished = settle(&tx, bot, work, Err(failure))?;
                notifications::append(&tx, bot, notifications::Kind::ActionableFailure)?;
                tx.commit()?;
                Ok((event, events::ActivitySettlement::WorkFinished(finished)))
            })
            .await?;
        self.events_changed();
        Ok(event)
    }
}

pub(super) fn settle(
    db: &Connection,
    bot: Uuid,
    mut work: Settlement,
    outcome: Result<(), TurnFailure>,
) -> Result<Vec<i64>> {
    let (terminal, problem) = match outcome {
        Ok(()) => ("completed", None),
        Err(failure) => (
            failure.work_status(),
            Some(serde_json::to_string(&failure.problem())?),
        ),
    };
    let mut affected_reports = Vec::new();
    for report in work.reports {
        // Rig's Report answers the named request and older requests to that Agent.
        let mut remove = db.prepare_cached(
            "DELETE FROM conversation_delegations WHERE bot_id = ?1 AND agent = ?2 AND id <= (
                 SELECT id FROM conversation_delegations WHERE bot_id = ?1 AND request = ?3
             ) RETURNING message_id",
        )?;
        for id in remove.query_map(
            params![bot.as_bytes(), report.agent, report.request],
            |row| row.get::<_, i64>(0),
        )? {
            affected_reports.push(id?);
        }
    }
    work.started.append(&mut affected_reports);
    work.started.sort_unstable();
    work.started.dedup();
    let mut finished = Vec::new();
    for id in work.started {
        let state: Option<String> = db
            .query_row(
                "UPDATE conversation_work SET (status, problem) = (
                    SELECT CASE WHEN waiting THEN 'waiting' ELSE ?2 END,
                           CASE WHEN waiting THEN NULL ELSE ?3 END
                    FROM (SELECT EXISTS (SELECT 1 FROM conversation_delegations WHERE message_id = ?1) AS waiting)
                 ) WHERE message_id = ?1 AND status IN ('running', 'waiting') RETURNING status",
                params![id, terminal, problem],
                |row| row.get(0),
            )
            .optional()?;
        if state.as_deref() != Some("waiting") {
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
        let changed = db.execute(
            "UPDATE conversation_work SET status = ?2, problem = ?3 WHERE message_id = ?1 AND status = 'queued'",
            params![id, status, problem],
        )?;
        if changed == 1 {
            status_event(
                db,
                UserMessageSource {
                    bot,
                    message_id: id,
                },
                status,
                true,
            )?;
        }
    }
    Ok(finished)
}
