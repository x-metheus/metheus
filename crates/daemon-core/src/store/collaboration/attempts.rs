//! The Store owns claim identity and the one-way possible-payment fence.
//! No caller can make a stale worker current by resubmitting a notification.

use super::*;

impl Phase {
    pub(in crate::store) fn kind(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Answer => "answer",
            Self::Report => "report",
        }
    }
}

impl Progress {
    pub(super) fn reserved(&self, phase: Phase) -> bool {
        self.calls.iter().any(|call| call.attempt.phase == phase)
    }

    pub(super) fn wall_time_before_expiry(&self) -> Option<i64> {
        let now = chrono::Utc::now().timestamp_millis();
        self.deadline
            .is_none_or(|deadline| now < deadline)
            .then_some(now)
    }
}

impl Request {
    /// Both clocks must still permit the operation. The wall deadline survives
    /// restart and the writer's alarm survives a backwards wall clock change.
    pub(super) fn active_time(&self, deadlines: &Deadlines) -> Option<i64> {
        let now = self.progress.wall_time_before_expiry()?;
        deadlines
            .get(&self.id)
            .is_none_or(|at| tokio::time::Instant::now() < *at)
            .then_some(now)
    }

    pub(super) fn stop_reason(&self, deadlines: &Deadlines, reason: Reason) -> Reason {
        if self.active_time(deadlines).is_none() {
            Reason::TimedOut
        } else {
            reason
        }
    }
}

fn work_status(tx: &Transaction<'_>, request: &Request, status: &str) -> Result<()> {
    let (phase, from) = match request.progress.state {
        State::Claimed(attempt) if attempt.phase == Phase::Review => return Ok(()),
        State::Claimed(attempt) => (attempt.phase, "running"),
        State::Queued(phase) => (phase, "queued"),
        _ => return Ok(()),
    };
    let changed = tx.execute(
        "UPDATE conversation_work SET status=?3 WHERE request_id=?1 AND kind=?2 AND status=?4",
        params![request.id.as_bytes(), phase.kind(), status, from],
    )?;
    anyhow::ensure!(changed == 1, "missing active Collaboration work");
    Ok(())
}

pub(super) fn stop(tx: &Transaction<'_>, request: &mut Request, reason: Reason) -> Result<()> {
    work_status(tx, request, "failed")?;
    if request.progress.delivered_at.is_none() {
        request.progress.answer = None;
    }
    if reason == Reason::SourceUnavailable {
        request.progress.retire_references();
    }
    request.progress.state = State::Stopped(reason);
    save(tx, request)
}

fn release(tx: &Transaction<'_>, request: &mut Request, phase: Phase) -> Result<()> {
    work_status(tx, request, "queued")?;
    request.progress.state = if phase == Phase::Review {
        State::Proposed
    } else {
        State::Queued(phase)
    };
    save(tx, request)
}

impl Command {
    /// Only the worker's final result may consume its guard. Assessment carries
    /// the original review snapshot rather than a Store transition precondition.
    pub(crate) fn settles(&self, owner: Attempt) -> bool {
        match self {
            Self::Assess(input) => {
                let request = input.review.request();
                request.id == owner.request && request.progress.state == State::Claimed(owner)
            }
            Self::Accept(_) | Self::Publish(_) | Self::Fail(..) => {
                self.expected() == Some((owner.request, State::Claimed(owner)))
            }
            _ => false,
        }
    }

    pub(crate) fn expected(&self) -> Option<(Uuid, State)> {
        Some(match *self {
            Command::Claim(work) => (work.request, State::Queued(work.phase)),
            Command::Accept(ref response) => {
                (response.attempt.request, State::Claimed(response.attempt))
            }
            Command::Deliver(id) => (id, State::PendingDelivery),
            Command::Publish(ref report) => {
                (report.attempt.request, State::Claimed(report.attempt))
            }
            Command::Reserve(attempt)
            | Command::Abandon(attempt)
            | Command::Propose(Proposal(attempt))
            | Command::Fail(attempt, _) => (attempt.request, State::Claimed(attempt)),
            _ => return None,
        })
    }
}

// Everything that can require policy, evidence or other reads belongs on the
// preparation side of the deadline check. Only these effects can be recorded.
enum Effect {
    Claim(Phase),
    Reserve(Attempt),
    Propose,
    Accept(ValidatedAnswer),
    Deliver,
    Publish { attempt: Uuid, text: String },
    Stop(Reason),
}

fn prepare(
    tx: &Transaction<'_>,
    library: &mut Library,
    settings: &Settings,
    request: &mut Request,
    command: Command,
) -> Result<Result<Effect, Rejection>> {
    if let Some(reason) = invalidated(tx, library, settings, request)? {
        return Ok(Err(Rejection::Stopped(reason)));
    }
    let progress = &mut request.progress;
    let reserved = |attempt| progress.calls.iter().any(|call| call.attempt == attempt);
    let mut verify = |answer: &mut Answer| {
        answer.verify(
            tx,
            library,
            &request.scope,
            progress.source_title.as_deref(),
        )
    };
    let effect = match command {
        Command::Claim(work) => {
            if !super::super::work::claimable(tx, work)? {
                return Ok(Err(Rejection::Busy));
            }
            Effect::Claim(work.phase)
        }
        Command::Accept(mut response)
            if response.attempt.phase == Phase::Answer && reserved(response.attempt) =>
        {
            if !verify(&mut response.answer)? {
                return Ok(Err(Rejection::Stopped(Reason::Failed)));
            }
            Effect::Accept(response)
        }
        Command::Deliver(id) => {
            let Some(receipt) = &mut progress.answer else {
                return Ok(Err(Rejection::Stopped(Reason::Failed)));
            };
            if receipt.attempt.request != id
                || receipt.attempt.phase != Phase::Answer
                || !reserved(receipt.attempt)
                || !verify(&mut receipt.answer)?
            {
                return Ok(Err(Rejection::Stopped(Reason::Failed)));
            }
            Effect::Deliver
        }
        Command::Publish(report)
            if report.attempt.phase == Phase::Report
                && progress.delivered_at.is_some()
                && reserved(report.attempt) =>
        {
            let Some(receipt) = &progress.answer else {
                return Ok(Err(Rejection::Stopped(Reason::Failed)));
            };
            if !receipt
                .answer
                .permits_text(tx, library, &request.scope, &report.text)?
            {
                return Ok(Err(Rejection::Stopped(Reason::Failed)));
            }
            // Only the Daemon supplies attribution. Model narration is plain text.
            let name: String = tx.query_row(
                "SELECT name FROM bots WHERE id=?1",
                [request.scope.recipient.as_bytes()],
                |row| row.get(0),
            )?;
            let name = if content::safe_label(&name) {
                name
            } else {
                request.scope.recipient.to_string()
            };
            Effect::Publish {
                attempt: report.attempt.id,
                text: format!("{name} — {}", report.text),
            }
        }
        Command::Fail(_, reason) => Effect::Stop(reason),
        Command::Abandon(attempt) => Effect::Stop(if progress.reserved(attempt.phase) {
            Reason::Uncertain
        } else {
            Reason::Failed
        }),
        Command::Propose(Proposal(attempt))
            if attempt.phase == Phase::Review && progress.reserved(Phase::Review) =>
        {
            Effect::Propose
        }
        Command::Reserve(attempt) if !progress.reserved(attempt.phase) => Effect::Reserve(attempt),
        _ => return Ok(Err(Rejection::Stale)),
    };
    Ok(Ok(effect))
}

fn reject(tx: &Transaction<'_>, request: &mut Request, reason: Reason) -> Result<Outcome> {
    stop(tx, request, reason)?;
    Ok(Err(Rejection::Stopped(reason)))
}

pub(super) fn transition(
    tx: &Transaction<'_>,
    library: &mut Library,
    settings: &Settings,
    command: Command,
    deadlines: &Deadlines,
) -> Result<Outcome> {
    let Some((id, expected)) = command.expected() else {
        return Ok(Err(Rejection::Stale));
    };
    let Some(mut request) = load(tx, id)? else {
        return Ok(Err(Rejection::Stale));
    };
    if request.progress.state == State::Stopped(Reason::SourceUnavailable)
        && matches!(command, Command::Reserve(_) | Command::Deliver(_))
    {
        return Ok(Err(Rejection::Stopped(Reason::SourceUnavailable)));
    }
    if request.progress.state != expected {
        return Ok(Err(Rejection::Stale));
    }
    if request.active_time(deadlines).is_none() {
        return reject(tx, &mut request, Reason::TimedOut);
    }
    // Rehashing a Workspace Link can span expiry while the ordered writer
    // waits for this transaction. All receipts use the post-validation time.
    let prepared = prepare(tx, library, settings, &mut request, command)?;
    let Some(now) = request.active_time(deadlines) else {
        if matches!(prepared, Err(Rejection::Stopped(Reason::SourceUnavailable))) {
            request.progress.retire_references();
        }
        return reject(tx, &mut request, Reason::TimedOut);
    };
    let effect = match prepared {
        Ok(effect) => effect,
        Err(Rejection::Stopped(reason)) => return reject(tx, &mut request, reason),
        Err(error) => return Ok(Err(error)),
    };
    match effect {
        Effect::Claim(phase) => {
            work_status(tx, &request, "running")?;
            request.progress.state = State::Claimed(Attempt {
                id: Uuid::new_v4(),
                request: id,
                phase,
            });
            save(tx, &mut request)?;
        }
        Effect::Accept(response) => {
            work_status(tx, &request, "completed")?;
            request.progress.answer = Some(AnswerReceipt {
                attempt: response.attempt,
                accepted_at: now,
                answer: response.answer,
            });
            request.progress.state = State::PendingDelivery;
            save(tx, &mut request)?;
        }
        Effect::Deliver => {
            request.progress.delivered_at = Some(now);
            enqueue(tx, &mut request, Phase::Report)?;
        }
        Effect::Publish { attempt, text } => {
            use crate::store::{Reply, ReplyOrigin, settle_reply};
            let (_, message) = settle_reply(
                tx,
                library,
                request.scope.sender,
                &Reply::from(text),
                ReplyOrigin::CollaborationReport(attempt),
            )?
            .ok_or_else(|| anyhow::anyhow!("empty Collaboration report"))?;
            work_status(tx, &request, "completed")?;
            request.progress.state = State::Reported { message };
            save(tx, &mut request)?;
        }
        Effect::Stop(reason) => stop(tx, &mut request, reason)?,
        Effect::Propose => release(tx, &mut request, Phase::Review)?,
        Effect::Reserve(attempt) => {
            request.progress.calls.push(Call {
                attempt,
                reserved_at: now,
            });
            save(tx, &mut request)?;
        }
    }
    Ok(Ok(request))
}

/// Run inside ordinary restart, before any scheduler can observe the queue.
pub(in crate::store) fn restart(tx: &Transaction<'_>) -> Result<()> {
    let active = tx
        .prepare(
            "SELECT id FROM collaboration_requests
         WHERE json_extract(progress, '$.state.kind') IN ('proposed', 'claimed', 'queued', 'pending_delivery')",
        )?
        .query_map([], |row| row.get(0).map(Uuid::from_bytes))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in active {
        let mut request =
            load(tx, id)?.ok_or_else(|| anyhow::anyhow!("missing Collaboration Request"))?;
        match request.progress.state {
            _ if request.progress.wall_time_before_expiry().is_none() => {
                stop(tx, &mut request, Reason::TimedOut)?
            }
            State::Claimed(attempt) if request.progress.reserved(attempt.phase) => {
                stop(tx, &mut request, Reason::Uncertain)?
            }
            // Release can publish a proposal before the writer rechecks the queue.
            _ if !content::concise(&request.scope.task) => stop(tx, &mut request, Reason::Failed)?,
            State::Claimed(attempt) => release(tx, &mut request, attempt.phase)?,
            State::Proposed | State::Queued(_) | State::PendingDelivery => (),
            _ => anyhow::bail!("unexpected active Collaboration work"),
        }
    }
    Ok(())
}
