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

    pub(super) fn expired(&self, now: i64) -> bool {
        self.deadline.is_some_and(|deadline| deadline <= now)
    }
}

impl Request {
    /// Both clocks must still permit the operation. The wall deadline survives
    /// restart and the writer's alarm survives a backwards wall clock change.
    pub(super) fn active_time(&self, deadlines: &Deadlines) -> Option<i64> {
        let now = chrono::Utc::now().timestamp_millis();
        let elapsed = deadlines
            .get(&self.id)
            .is_some_and(|at| tokio::time::Instant::now() >= *at);
        (!elapsed && !self.progress.expired(now)).then_some(now)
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

pub(super) fn invalidate(
    tx: &Transaction<'_>,
    invalidation: Stop,
    deadlines: &Deadlines,
) -> Result<Outcome> {
    let Some(mut request) = load(tx, invalidation.request)? else {
        return Ok(Err(Rejection::Stale));
    };
    let progress = &request.progress;
    if progress.state.is_settled()
        || (invalidation.reason == Reason::Declined && progress.state != State::Proposed)
        || (invalidation.reason == Reason::TimedOut && request.active_time(deadlines).is_some())
    {
        return Ok(Err(Rejection::Stale));
    }
    let reason = request.stop_reason(deadlines, invalidation.reason);
    stop(tx, &mut request, reason)?;
    Ok(Ok(request))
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
            | Command::Release(attempt)
            | Command::Abandon(attempt)
            | Command::Propose(Proposal(attempt))
            | Command::Fail(attempt, _) => (attempt.request, State::Claimed(attempt)),
            _ => return None,
        })
    }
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
    // Authorization can reopen and hash a Workspace Link while the ordered
    // writer is waiting on this transaction and cannot fire its alarm.
    let reason = invalidated(tx, library, settings, &request)?;
    let Some(now) = request.active_time(deadlines) else {
        if reason == Some(Reason::SourceUnavailable) {
            request.progress.retire_references();
        }
        return reject(tx, &mut request, Reason::TimedOut);
    };
    if let Some(reason) = reason {
        return reject(tx, &mut request, reason);
    }
    match command {
        Command::Claim(work) => {
            let claimable = super::super::work::claimable(tx, work)?;
            if request.active_time(deadlines).is_none() {
                return reject(tx, &mut request, Reason::TimedOut);
            }
            if !claimable {
                return Ok(Err(Rejection::Busy));
            }
            work_status(tx, &request, "running")?;
            request.progress.state = State::Claimed(Attempt {
                id: Uuid::new_v4(),
                request: id,
                phase: work.phase,
            });
            save(tx, &mut request)?;
        }
        Command::Accept(mut response)
            if response.attempt.phase == Phase::Answer
                && request
                    .progress
                    .calls
                    .iter()
                    .any(|call| call.attempt == response.attempt) =>
        {
            let valid = response.answer.verify(
                tx,
                library,
                &request.scope,
                request.progress.source_title.as_deref(),
            )?;
            let Some(now) = request.active_time(deadlines) else {
                return reject(tx, &mut request, Reason::TimedOut);
            };
            if !valid {
                return reject(tx, &mut request, Reason::Failed);
            }
            work_status(tx, &request, "completed")?;
            request.progress.answer = Some(AnswerReceipt {
                attempt: response.attempt,
                accepted_at: now,
                answer: response.answer,
            });
            request.progress.state = State::PendingDelivery;
            save(tx, &mut request)?;
        }
        Command::Deliver(_) => {
            let progress = &mut request.progress;
            let valid = if let Some(receipt) = &mut progress.answer {
                receipt.attempt.request == id
                    && receipt.attempt.phase == Phase::Answer
                    && progress
                        .calls
                        .iter()
                        .any(|call| call.attempt == receipt.attempt)
                    && receipt.answer.verify(
                        tx,
                        library,
                        &request.scope,
                        progress.source_title.as_deref(),
                    )?
            } else {
                false
            };
            let Some(now) = request.active_time(deadlines) else {
                return reject(tx, &mut request, Reason::TimedOut);
            };
            if !valid {
                return reject(tx, &mut request, Reason::Failed);
            }
            request.progress.delivered_at = Some(now);
            enqueue(tx, &mut request, Phase::Report)?;
        }
        Command::Publish(report)
            if report.attempt.phase == Phase::Report
                && request.progress.delivered_at.is_some()
                && request
                    .progress
                    .calls
                    .iter()
                    .any(|call| call.attempt == report.attempt) =>
        {
            use crate::store::{Reply, ReplyOrigin, settle_reply};
            // The attribution is authoritative. Never interpret the model's
            // narration as citations, cards, tools or delegated work.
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
            let reply = Reply::from(format!("{name} — {}", report.text));
            if request.active_time(deadlines).is_none() {
                return reject(tx, &mut request, Reason::TimedOut);
            }
            let (_, message) = settle_reply(
                tx,
                library,
                request.scope.sender,
                &reply,
                ReplyOrigin::CollaborationReport(report.attempt.id),
            )?
            .ok_or_else(|| anyhow::anyhow!("empty Collaboration report"))?;
            work_status(tx, &request, "completed")?;
            request.progress.state = State::Reported { message };
            save(tx, &mut request)?;
        }
        Command::Fail(_, reason) => stop(tx, &mut request, reason)?,
        Command::Abandon(attempt) => {
            let reason = if request.progress.reserved(attempt.phase) {
                Reason::Uncertain
            } else {
                Reason::Failed
            };
            stop(tx, &mut request, reason)?;
        }
        Command::Propose(Proposal(attempt))
            if attempt.phase == Phase::Review && request.progress.reserved(Phase::Review) =>
        {
            release(tx, &mut request, Phase::Review)?
        }
        Command::Reserve(attempt) if !request.progress.reserved(attempt.phase) => {
            request.progress.calls.push(Call {
                attempt,
                reserved_at: now,
            });
            save(tx, &mut request)?;
        }
        Command::Release(attempt) if !request.progress.reserved(attempt.phase) => {
            release(tx, &mut request, attempt.phase)?
        }
        _ => return Ok(Err(Rejection::Stale)),
    }
    Ok(Ok(request))
}

/// Run inside ordinary restart, before any scheduler can observe the queue.
pub(in crate::store) fn restart(tx: &Transaction<'_>) -> Result<()> {
    let active = tx
        .prepare(
            "SELECT id FROM collaboration_requests
         WHERE json_extract(progress, '$.state.kind') IN ('claimed', 'queued', 'pending_delivery')",
        )?
        .query_map([], |row| row.get(0).map(Uuid::from_bytes))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in active {
        let mut request =
            load(tx, id)?.ok_or_else(|| anyhow::anyhow!("missing Collaboration Request"))?;
        match request.progress.state {
            _ if request
                .progress
                .expired(chrono::Utc::now().timestamp_millis()) =>
            {
                stop(tx, &mut request, Reason::TimedOut)?
            }
            State::Claimed(attempt) if request.progress.reserved(attempt.phase) => {
                stop(tx, &mut request, Reason::Uncertain)?
            }
            State::Claimed(attempt) => release(tx, &mut request, attempt.phase)?,
            State::Queued(_) | State::PendingDelivery => (),
            _ => anyhow::bail!("unexpected active Collaboration work"),
        }
    }
    Ok(())
}
