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

use super::{Answer, Library, Output, Phase, Reason, Request, State, Store, load};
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
        (0..self.citations.len())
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
            output: match scope.output {
                Output::Answer => CollaborationOutput::Answer,
                Output::Summary => CollaborationOutput::Summary,
            },
            source: scope.source.map(|source| CollaborationSource {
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
        timeline::publish_collaboration(tx, scope.sender, &item, settled)?;
        if self.progress.dispatched_at.is_some() {
            item.direction = CollaborationDirection::Incoming;
            timeline::publish_collaboration(tx, scope.recipient, &item, settled)?;
        }
        Ok(())
    }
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
            let scope = request.scope;
            if request.progress.dispatched_at.is_none()
                || ![scope.sender, scope.recipient].contains(&bot)
                || !Library::is_live(main, scope.sender)?
                || !Library::is_live(main, scope.recipient)?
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
