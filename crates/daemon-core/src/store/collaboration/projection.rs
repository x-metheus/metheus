//! Allowlisted views of Collaboration Requests for paired desktops.

use anyhow::Result;
use metheus_protocol::collaboration::{
    Collaboration, CollaborationBudget, CollaborationDirection, CollaborationExtraction,
    CollaborationLimit, CollaborationOutput, CollaborationProgress, CollaborationReason,
    CollaborationReport, CollaborationSource,
};
use metheus_protocol::library::SourceLink;
use rusqlite::Transaction;
use uuid::Uuid;

use super::{Answer, Output, Phase, Reason, Request, State, Store, load};
use crate::store::timeline;

impl From<Reason> for CollaborationReason {
    fn from(reason: Reason) -> Self {
        match reason {
            Reason::Declined => Self::Declined,
            Reason::Cancelled => Self::Cancelled,
            Reason::TimedOut => Self::TimedOut,
            Reason::SourceUnavailable => Self::SourceUnavailable,
            Reason::ModelChanged => Self::ModelChanged,
            Reason::Uncertain => Self::Uncertain,
            Reason::Failed => Self::Failed,
        }
    }
}

impl Answer {
    pub(super) fn provenance(&self) -> Vec<CollaborationExtraction> {
        // Revocation erases locators but keeps extraction uncertainty.
        (0..self.citations.len().max(self.extraction_methods.len()))
            .map(
                |index| match self.extraction_methods.get(index).map(String::as_str) {
                    Some("parser") => CollaborationExtraction::Parser,
                    Some("os_ocr") => CollaborationExtraction::OsOcr,
                    Some("vlm") => CollaborationExtraction::Vlm,
                    _ => CollaborationExtraction::Unknown,
                },
            )
            .collect()
    }
}

impl Request {
    fn visible_progress(&self) -> Result<CollaborationProgress> {
        let progress = &self.progress;
        // A pending receipt is private on both sides. A failed follow-up must
        // neither retract the delivered answer nor mark delivery as failed.
        if progress.delivered_at.is_some() {
            let report = match progress.state {
                State::Queued(Phase::Report) => CollaborationReport::Queued,
                State::Claimed(attempt) if attempt.phase == Phase::Report => {
                    CollaborationReport::Running
                }
                State::Reported { .. } => CollaborationReport::Reported,
                State::Stopped(reason) => CollaborationReport::Stopped {
                    reason: reason.into(),
                },
                _ => anyhow::bail!("invalid delivered Collaboration Request"),
            };
            let receipt = progress
                .answer
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("missing delivered answer"))?;
            return Ok(CollaborationProgress::Completed {
                text: receipt.answer.text.clone(),
                citations: receipt.answer.citations.clone(),
                extraction_methods: receipt.answer.provenance(),
                report,
            });
        }
        Ok(match progress.state {
            State::Proposed => CollaborationProgress::AwaitingApproval,
            State::Queued(Phase::Answer) => CollaborationProgress::Queued,
            State::Claimed(attempt) if attempt.phase == Phase::Review => {
                CollaborationProgress::Reviewing
            }
            State::Claimed(attempt) if attempt.phase == Phase::Answer => {
                CollaborationProgress::Running
            }
            State::PendingDelivery => CollaborationProgress::PendingDelivery,
            State::Stopped(reason) => CollaborationProgress::Stopped {
                reason: reason.into(),
            },
            _ => anyhow::bail!("invalid undelivered Collaboration Request"),
        })
    }

    /// Update in place and append the exact same view to the durable stream.
    pub(super) fn publish(&self, tx: &Transaction<'_>) -> Result<()> {
        let scope = &self.scope;
        let budget = scope.budget;
        let limit = |output_tokens| CollaborationLimit {
            calls: 1,
            output_tokens,
        };
        let mut item = Collaboration {
            id: self.id,
            version: self.version,
            direction: CollaborationDirection::Outgoing,
            sender: scope.sender,
            recipient: scope.recipient,
            originating_message: scope.action,
            task: scope.task.clone(),
            references_unavailable: self.progress.references_unavailable,
            output: match scope.output {
                Output::Answer => CollaborationOutput::Answer,
                Output::Summary => CollaborationOutput::Summary,
            },
            source: scope
                .source
                .filter(|_| !self.progress.references_unavailable)
                .map(|source| CollaborationSource {
                    title: self.progress.source_title.clone(),
                    document_id: source.id,
                    document_revision: source.revision,
                }),
            budget: CollaborationBudget {
                duration_ms: budget.duration_ms,
                review: limit(budget.review_tokens),
                answer: limit(budget.answer_tokens),
                report: limit(budget.report_tokens),
            },
            deadline: self.progress.deadline,
            progress: self.visible_progress()?,
        };
        let settled = matches!(
            self.progress.state,
            State::Reported { .. } | State::Stopped(_)
        );
        if item.references_unavailable {
            tx.execute(
                "DELETE FROM conversation_events WHERE bot_id IN (?1, ?2) AND name='item'
                 AND json_extract(data,'$.collaboration.id')=?3",
                rusqlite::params![
                    scope.sender.as_bytes(),
                    scope.recipient.as_bytes(),
                    self.id.to_string()
                ],
            )?;
        }
        timeline::publish_collaboration(tx, scope.sender, &item, settled)?;
        if self.progress.dispatched_at.is_some() {
            item.direction = CollaborationDirection::Incoming;
            timeline::publish_collaboration(tx, scope.recipient, &item, settled)?;
        }
        Ok(())
    }
}

/// A proposal never shown to the recipient must not create a new item there.
/// Update only existing survivor items and discard all superseded projections.
pub(in crate::store) fn retire_participant(tx: &Transaction<'_>, deleted: Uuid) -> Result<()> {
    let cards = tx.prepare(
        "SELECT bot_id, data FROM conversation_timeline WHERE kind='collaboration'
         AND bot_id<>?1 AND ?2 IN (json_extract(data,'$.sender'), json_extract(data,'$.recipient'))",
    )?.query_map(rusqlite::params![deleted.as_bytes(), deleted.to_string()], |row| {
        Ok((Uuid::from_bytes(row.get(0)?), row.get::<_, String>(1)?))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    if cards.is_empty() {
        return Ok(());
    }
    // One pass for all targets, including every intermediate progress version.
    tx.execute(
        "DELETE FROM conversation_events WHERE name='item'
         AND ?1 IN (json_extract(data,'$.collaboration.sender'), json_extract(data,'$.collaboration.recipient'))",
        [deleted.to_string()],
    )?;
    for (bot, data) in cards {
        let mut item: Collaboration = serde_json::from_str(&data)?;
        item.version += 1;
        item.references_unavailable = true;
        item.source = None;
        let reason = CollaborationReason::SourceUnavailable;
        match &mut item.progress {
            CollaborationProgress::Completed {
                citations,
                extraction_methods,
                report,
                ..
            } => {
                if extraction_methods.is_empty() {
                    extraction_methods.resize(citations.len(), CollaborationExtraction::Unknown);
                }
                citations.clear();
                if matches!(
                    report,
                    CollaborationReport::Running | CollaborationReport::Queued
                ) {
                    *report = CollaborationReport::Stopped { reason };
                }
            }
            progress => {
                item.task.clear();
                if !matches!(progress, CollaborationProgress::Stopped { .. }) {
                    *progress = CollaborationProgress::Stopped { reason };
                }
            }
        }
        timeline::publish_collaboration(tx, bot, &item, true)?;
    }
    Ok(())
}

impl Store {
    /// Resolve the opposite Conversation only for a dispatched request. The
    /// caller can navigate to its native item but gains no Library capability.
    pub async fn collaboration_destination(
        &self,
        bot: Uuid,
        id: Uuid,
    ) -> Result<Option<SourceLink>> {
        self.run(move |db| {
            let main = &db.connection;
            let Some(request) = load(main, id)? else {
                return Ok(None);
            };
            let scope = &request.scope;
            if request.progress.dispatched_at.is_none()
                || ![scope.sender, scope.recipient].contains(&bot)
                || !request.authorized(main, &mut db.library)?
            {
                return Ok(None);
            }
            let bot_id = if bot == scope.sender {
                scope.recipient
            } else {
                scope.sender
            };
            let bot_name = main.query_row(
                "SELECT name FROM bots WHERE id=?1",
                [bot_id.as_bytes()],
                |row| row.get(0),
            )?;
            Ok(Some(SourceLink {
                id,
                bot_id,
                bot_name,
                message_id: None,
            }))
        })
        .await
    }
}
