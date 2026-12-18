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

    fn expired(&self, now: i64) -> bool {
        self.deadline.is_some_and(|deadline| deadline <= now)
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

fn stop(tx: &Transaction<'_>, request: &mut Request, reason: Reason) -> Result<()> {
    work_status(tx, request, "failed")?;
    if request.progress.delivered_at.is_none() {
        request.progress.answer = None;
    }
    request.progress.state = State::Stopped(reason);
    save(tx, request)
}

pub(super) fn invalidate(tx: &Transaction<'_>, invalidation: Stop) -> Result<Outcome> {
    let Some(mut request) = load(tx, invalidation.request)? else {
        return Ok(Err(Rejection::Stale));
    };
    let progress = &request.progress;
    if matches!(progress.state, State::Stopped(_) | State::Reported { .. })
        || (invalidation.reason == Reason::Declined && progress.state != State::Proposed)
        || (invalidation.reason == Reason::TimedOut
            && !progress.expired(chrono::Utc::now().timestamp_millis()))
    {
        return Ok(Err(Rejection::Stale));
    }
    stop(tx, &mut request, invalidation.reason)?;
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

pub(super) fn transition(
    tx: &Transaction<'_>,
    library: &mut Library,
    settings: &Settings,
    command: Command,
) -> Result<Outcome> {
    let (id, expected) = match command {
        Command::Claim(work) => (work.request, State::Queued(work.phase)),
        Command::Accept(ref response) => {
            (response.attempt.request, State::Claimed(response.attempt))
        }
        Command::Deliver(id) => (id, State::PendingDelivery),
        Command::Reserve(attempt)
        | Command::Release(attempt)
        | Command::Propose(attempt)
        | Command::Fail(attempt, _) => (attempt.request, State::Claimed(attempt)),
        _ => return Ok(Err(Rejection::Stale)),
    };
    let Some(mut request) = load(tx, id)? else {
        return Ok(Err(Rejection::Stale));
    };
    if request.progress.state != expected {
        return Ok(Err(Rejection::Stale));
    }
    let now = chrono::Utc::now().timestamp_millis();
    let reason = if request.progress.expired(now) {
        Some(Reason::TimedOut)
    } else if !available(tx, library, &request.scope)? {
        Some(Reason::SourceUnavailable)
    } else if Model::current(settings).as_ref() != Some(&request.scope.model) {
        Some(Reason::ModelChanged)
    } else {
        None
    };
    if let Some(reason) = reason {
        stop(tx, &mut request, reason)?;
        return Ok(Err(Rejection::Stopped(reason)));
    }
    match command {
        Command::Claim(work) => {
            if !super::super::work::claimable(tx, work)? {
                return Ok(Err(Rejection::Busy));
            }
            work_status(tx, &request, "running")?;
            request.progress.state = State::Claimed(Attempt {
                id: Uuid::new_v4(),
                request: id,
                phase: work.phase,
            });
            save(tx, &request)?;
        }
        Command::Accept(response)
            if response.attempt.phase == Phase::Answer
                && request.progress.reserved(Phase::Answer) =>
        {
            work_status(tx, &request, "completed")?;
            request.progress.answer = Some(AnswerReceipt {
                attempt: response.attempt,
                accepted_at: now,
                answer: response.answer,
            });
            request.progress.state = State::PendingDelivery;
            save(tx, &request)?;
        }
        Command::Deliver(_) => {
            request.progress.delivered_at = Some(now);
            enqueue(tx, &mut request, Phase::Report)?;
        }
        Command::Fail(_, reason) => stop(tx, &mut request, reason)?,
        Command::Propose(attempt) if attempt.phase == Phase::Review => {
            release(tx, &mut request, Phase::Review)?
        }
        Command::Reserve(attempt) if !request.progress.reserved(attempt.phase) => {
            request.progress.calls.push(Call {
                attempt,
                reserved_at: now,
            });
            save(tx, &request)?;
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
    let now = chrono::Utc::now().timestamp_millis();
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
            State::Claimed(attempt) if request.progress.reserved(attempt.phase) => {
                stop(tx, &mut request, Reason::Uncertain)?
            }
            _ if request.progress.expired(now) => stop(tx, &mut request, Reason::TimedOut)?,
            State::Claimed(attempt) => release(tx, &mut request, attempt.phase)?,
            State::Queued(_) | State::PendingDelivery => (),
            _ => anyhow::bail!("unexpected active Collaboration work"),
        }
    }
    Ok(())
}
