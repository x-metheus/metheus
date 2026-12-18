//! Paired decisions run in the same transaction as the transition they authorize.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Approve,
    Decline,
    Cancel,
    CancelGroup,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Decline => "decline",
            Self::Cancel => "cancel",
            Self::CancelGroup => "cancel_group",
        }
    }
}

pub struct PairedAction {
    pub(crate) desktop: Uuid,
    pub(crate) bot: Uuid,
    pub(crate) request: Uuid,
    pub(crate) version: i64,
    pub(crate) action: Action,
}

pub(super) fn paired(db: &Connection, desktop: Uuid) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM paired_devices WHERE id=?1 AND revoked_at IS NULL)",
        [desktop.as_bytes()],
        |row| row.get(0),
    )
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    library: &mut Library,
    settings: &Settings,
    input: PairedAction,
    deadlines: &Deadlines,
) -> Result<Outcome> {
    let PairedAction {
        desktop,
        bot,
        request: id,
        version,
        action,
    } = input;
    if !paired(tx, desktop)? || !Library::is_live(tx, bot)? {
        return Ok(Err(Rejection::Unavailable));
    }
    let Some(mut request) = load(tx, id)? else {
        return Ok(Err(Rejection::Stale));
    };
    let sender = request.scope.sender == bot;
    let sent = request.progress.dispatched_at.is_some();
    if !(sender || (sent && request.scope.recipient == bot && action == Action::Cancel)) {
        return Ok(Err(Rejection::Unavailable));
    }
    let key = params![id.as_bytes(), version, bot.as_bytes(), action.name()];
    // Cancelling a group from a finished card changes only its siblings.
    // Its displayed version can still be current when a lost reply is retried.
    let replay = tx.query_row(
        "SELECT bot=?3 AND decision=?4 FROM collaboration_actions WHERE request=?1 AND version=?2",
        key, |row| row.get::<_, bool>(0),
    ).optional()?;
    if replay == Some(true) {
        return Ok(Ok(request));
    }
    if replay.is_some() || request.version != version {
        return Ok(Err(Rejection::Stale));
    }
    let result = match action {
        Action::Approve => decide(
            tx,
            library,
            settings,
            Decision {
                request: id,
                scope: request.scope,
                authority: Authority::Paired { desktop },
            },
        )?,
        Action::Decline | Action::Cancel => {
            let state = request.progress.state;
            if state.is_settled() || (action == Action::Decline && state != State::Proposed) {
                return Ok(Err(Rejection::Stale));
            }
            let reason = if action == Action::Decline {
                Reason::Declined
            } else {
                Reason::Cancelled
            };
            let reason = request.stop_reason(deadlines, reason);
            attempts::stop(tx, &mut request, reason)?;
            Ok(request)
        }
        Action::CancelGroup => cancel_group(tx, request, deadlines)?,
    };
    if result.is_ok() {
        tx.execute(
            "INSERT INTO collaboration_actions(request,version,bot,decision) VALUES(?1,?2,?3,?4)",
            key,
        )?;
    }
    Ok(result)
}

fn cancel_group(tx: &Transaction<'_>, request: Request, deadlines: &Deadlines) -> Result<Outcome> {
    let action = request.scope.action;
    if tx.execute(
        "UPDATE collaboration_groups SET closed=1 WHERE action=?1 AND closed=0",
        [action],
    )? == 0
    {
        return Ok(Err(Rejection::Stale));
    }
    let ids = tx
        .prepare("SELECT id FROM collaboration_requests WHERE action=?1")?
        .query_map([action], |row| row.get(0).map(Uuid::from_bytes))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        let mut member =
            load(tx, id)?.ok_or_else(|| anyhow::anyhow!("missing Collaboration Request"))?;
        if !member.progress.state.is_settled() {
            let reason = member.stop_reason(deadlines, Reason::Cancelled);
            attempts::stop(tx, &mut member, reason)?;
        }
    }
    Ok(load(tx, request.id)?.ok_or(Rejection::Stale))
}
