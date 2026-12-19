//! Only local, conditional writes may be retried. Neither an inference nor
//! authorization from a review can be reconstructed after its owner exits.
use std::time::Duration;

use tokio::time::Instant;
use uuid::Uuid;

use super::{ConversationCommand, ConversationWriter, WriterCtx, WriterError};
use crate::store::collaboration::{Attempt, Command, Outcome, Phase, Rejection, State};

/// Owns a single foreground or review attempt across cancellation points.
#[must_use]
pub struct CollaborationClaim {
    writer: ConversationWriter,
    attempt: Attempt,
    settled: bool,
}

impl ConversationWriter {
    pub(super) fn own_claim(
        self,
        request: &crate::store::collaboration::Request,
    ) -> CollaborationClaim {
        let State::Claimed(attempt) = request.progress.state else {
            unreachable!("only a successful claim or a new review can start a worker")
        };
        CollaborationClaim {
            writer: self,
            attempt,
            settled: false,
        }
    }
}

impl CollaborationClaim {
    pub fn attempt(&self) -> Attempt {
        self.attempt
    }

    /// Only a committed reservation permits inference.
    pub async fn reserve(&self) -> bool {
        matches!(
            self.writer
                .collaborate(Command::Reserve(self.attempt))
                .await,
            Ok(Ok(_))
        )
    }

    /// Release ownership only when the writer confirms this attempt ended.
    pub async fn settle(mut self, command: Command) -> Result<Outcome, WriterError> {
        if !command.settles(self.attempt) {
            return Ok(Err(Rejection::Stale));
        }
        let outcome = self.writer.collaborate(command).await?;
        self.settled = outcome.as_ref().is_ok_and(|request| {
            request.id == self.attempt.request
                && request.progress.state != State::Claimed(self.attempt)
        });
        Ok(outcome)
    }
}

impl Drop for CollaborationClaim {
    fn drop(&mut self) {
        if !self.settled {
            let attempt = self.attempt;
            // Never block Drop. A committed transition wins even if this worker
            // was cancelled between committing and receiving its receipt.
            let _ = self.writer.0.send(ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    ctx.pending.push(Pending::new(LocalWrite::Abandon(attempt)));
                })
            }));
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum LocalWrite {
    Deliver(Uuid),
    Abandon(Attempt),
}

pub(super) struct Pending {
    write: LocalWrite,
    at: Instant,
    delay: Duration,
}

impl Pending {
    pub fn new(write: LocalWrite) -> Self {
        Self {
            write,
            at: Instant::now(),
            delay: Duration::from_millis(100),
        }
    }

    pub async fn next(writes: &[Self]) -> usize {
        let Some((index, write)) = writes.iter().enumerate().min_by_key(|(_, w)| w.at) else {
            return std::future::pending().await;
        };
        tokio::time::sleep_until(write.at).await;
        index
    }

    pub async fn apply(mut self, ctx: &mut WriterCtx<'_>) {
        let command = match self.write {
            LocalWrite::Deliver(id) => Command::Deliver(id),
            LocalWrite::Abandon(attempt) => Command::Abandon(attempt),
        };
        // Stale, cancelled and revoked work has already been resolved. Back
        // off only this write, leaving other work and the writer available.
        if ctx.transition(command).await.is_err() {
            self.at = Instant::now() + self.delay;
            self.delay = (self.delay * 2).min(Duration::from_secs(5));
            ctx.pending.push(self);
        }
    }

    pub fn active(&self, wakes: &super::Wakes) -> bool {
        match self.write {
            LocalWrite::Deliver(id) => wakes.contains(id),
            LocalWrite::Abandon(attempt) => {
                attempt.phase == Phase::Review || wakes.contains(attempt.request)
            }
        }
    }
}
