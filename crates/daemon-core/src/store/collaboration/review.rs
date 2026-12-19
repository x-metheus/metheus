//! The root adapter supplies delivery identities, never text, permissions or a
//! budget. Only a committed, reserved review carries authority to make one call.

use super::*;
use crate::approvals::{LaterInstruction, ReviewMessage, RuleMatch};
use crate::store::{approvals, work::UserMessageSource};

/// Bind changes to the recipient's identity and instructions without copying
/// private duties into the request. Document rights are checked live by Library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Policy {
    revision: i64,
    recipient: [u8; 32],
    pub(super) devices: Vec<Uuid>,
}

impl Policy {
    fn recipient(db: &Connection, id: Uuid) -> rusqlite::Result<Option<[u8; 32]>> {
        db.query_row(
            "SELECT json_array(name, duties) FROM bots WHERE id=?1",
            [id.as_bytes()],
            |row| {
                let data: String = row.get(0)?;
                let digest = ring::digest::digest(&ring::digest::SHA256, data.as_bytes());
                Ok(digest.as_ref().try_into().expect("SHA-256 is 32 bytes"))
            },
        )
        .optional()
    }

    pub(super) fn snapshot(db: &Connection, id: Uuid, devices: Vec<Uuid>) -> Result<Option<Self>> {
        let revision = approvals::revision(db)?;
        Ok(Self::recipient(db, id)?.map(|recipient| Self {
            revision,
            recipient,
            devices,
        }))
    }

    pub(super) fn current(&self, db: &Connection, id: Uuid) -> Result<bool> {
        for &desktop in &self.devices {
            if !actions::paired(db, desktop)? {
                return Ok(false);
            }
        }
        Ok(self.revision == approvals::revision(db)?
            && Some(self.recipient) == Self::recipient(db, id)?)
    }
}

/// From the root tool's frozen model input, in delivery order. `action` is
/// the admitted message whose instruction is being assessed.
pub struct Root {
    pub turn: Uuid,
    pub action: UserMessageSource,
    pub authored: Vec<UserMessageSource>,
}

pub struct Question {
    pub recipient: Uuid,
    pub task: String,
    pub output: Output,
    pub source: Option<ObservedDocument>,
}

pub enum Start {
    Review(Box<Review>),
    Existing(Box<Request>),
}

/// Daemon-owned, one-use context. Keep it across the tool-free review and
/// take its claim before consuming it and settle the decision through that claim.
pub struct Review {
    pub(crate) claim: Option<crate::conversation_writer::CollaborationClaim>,
    request: Request,
    messages: Vec<ReviewMessage>,
    subsequent: Vec<ReviewMessage>,
    turn: Uuid,
    recipient_name: String,
    always_ask: Vec<String>,
    model: crate::settings::ModelAdmissionSnapshot,
}

/// The reviewer must affirm the exact named recipient, question, source and
/// read-only output. Quoted evidence alone cannot select this outcome.
pub enum Intent {
    Direct {
        message_id: i64,
        quote: String,
    },
    /// An unambiguous, in-scope suggestion without direct contact authority.
    Proposal,
    Ambiguous,
    OutOfScope,
    Uncertain,
}

pub struct Assessment {
    pub intent: Intent,
    pub later_instruction: LaterInstruction,
    pub always_ask: RuleMatch,
}

pub struct Assessed {
    pub(super) review: Review,
    assessment: Assessment,
}

impl Review {
    /// Keep ownership through inference and the final writer handoff, even
    /// when a malformed response leaves no assessment to submit.
    pub fn take_claim(&mut self) -> Option<crate::conversation_writer::CollaborationClaim> {
        self.claim.take()
    }

    pub fn request(&self) -> &Request {
        &self.request
    }

    pub fn messages(&self) -> &[ReviewMessage] {
        &self.messages
    }

    /// Later admitted chat can veto an instruction. It cannot originate one.
    pub fn subsequent(&self) -> &[ReviewMessage] {
        &self.subsequent
    }

    pub fn recipient_name(&self) -> &str {
        &self.recipient_name
    }

    pub fn always_ask(&self) -> &[String] {
        &self.always_ask
    }

    /// Use this admitted model for the single reserved review call.
    pub fn model(&self) -> &crate::settings::ModelAdmissionSnapshot {
        &self.model
    }

    pub fn finish(self, assessment: Assessment) -> Command {
        Command::Assess(Box::new(Assessed {
            review: self,
            assessment,
        }))
    }
}

pub(super) fn generation(db: &Connection, sender: Uuid) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT max(m.id) FROM messages m JOIN conversation_work w ON m.id=w.message_id
         WHERE m.bot_id=?1 AND m.role=0 AND NOT EXISTS (SELECT 1 FROM card_responses WHERE message_id=m.id)",
        [sender.as_bytes()], |row| row.get(0),
    )
}

pub(super) fn superseded(db: &Connection, scope: &Scope) -> rusqlite::Result<bool> {
    Ok(generation(db, scope.sender)? != scope.generation)
}

fn authored(db: &Connection, root: &Root) -> Result<Option<Vec<ReviewMessage>>> {
    let mut query = db.prepare(
        "SELECT m.id, m.text, d.sender FROM conversation_work w
         JOIN messages m ON m.id=w.message_id LEFT JOIN desktop_work d ON d.message_id=m.id
         WHERE w.turn_id=?1 AND w.status='running' AND w.retry_leader IS NULL
           AND m.bot_id=?2 AND m.role=0
           AND NOT EXISTS (SELECT 1 FROM card_responses WHERE message_id=m.id)
         ORDER BY m.id",
    )?;
    let messages = query
        .query_map(
            params![root.turn.as_bytes(), root.action.bot.as_bytes()],
            |row| {
                Ok(ReviewMessage {
                    message_id: row.get(0)?,
                    text: row.get(1)?,
                    device: row.get::<_, Option<[u8; 16]>>(2)?.map(Uuid::from_bytes),
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if messages.len() != root.authored.len()
        || !messages
            .iter()
            .any(|m| m.message_id == root.action.message_id && !m.text.trim().is_empty())
    {
        return Ok(None);
    }
    for (message, source) in messages.iter().zip(&root.authored) {
        if source.bot != root.action.bot || source.message_id != message.message_id {
            return Ok(None);
        }
        if let Some(desktop) = message.device
            && !actions::paired(db, desktop)?
        {
            return Ok(None);
        }
    }
    Ok(Some(messages))
}

impl Store {
    pub(crate) async fn begin_collaboration(
        &self,
        root: Root,
        question: Question,
    ) -> Result<Result<Start, Rejection>> {
        let outcome = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let Some(messages) = authored(&tx, &root)? else {
                    return Ok(Err(Rejection::InvalidOrigin));
                };
                let (Some(first), Some(last)) = (messages.first(), messages.last()) else {
                    return Ok(Err(Rejection::InvalidOrigin));
                };
                let subsequent = approvals::subsequent_chat(&tx, root.action.bot, last.message_id)?;
                // A retried turn may predate a later, already settled withdrawal.
                // Do not import historical chat to fill a gap in the review input.
                let count: usize = tx.query_row(
                    "SELECT count(*) FROM messages m JOIN conversation_work w ON m.id=w.message_id
                 WHERE m.bot_id=?1 AND m.role=0 AND m.id>=?2
                   AND NOT EXISTS (SELECT 1 FROM card_responses WHERE message_id=m.id)",
                    params![root.action.bot.as_bytes(), first.message_id],
                    |row| row.get(0),
                )?;
                if count != messages.len() + subsequent.len() {
                    return Ok(Err(Rejection::InvalidOrigin));
                }
                for message in &subsequent {
                    if let Some(device) = message.device
                        && !actions::paired(&tx, device)?
                    {
                        return Ok(Err(Rejection::InvalidOrigin));
                    }
                }
                let input = Submission {
                    turn: root.turn,
                    action: root.action.message_id,
                    recipient: question.recipient,
                    task: question.task,
                    output: question.output,
                    source: question.source,
                    budget: Budget::for_model(&db.settings),
                    intake: Intake::Review,
                    devices: messages
                        .iter()
                        .chain(&subsequent)
                        .filter_map(|m| m.device)
                        .collect(),
                };
                let request = match submit(&tx, &mut db.library, &db.settings, input)? {
                    Ok(request) => request,
                    Err(reason) => return Ok(Err(reason)),
                };
                let State::Claimed(attempt) = request.progress.state else {
                    return Ok(Ok(Start::Existing(Box::new(request))));
                };
                if attempt.phase != Phase::Review || request.progress.reserved(Phase::Review) {
                    return Ok(Ok(Start::Existing(Box::new(request))));
                }
                let recipient_name = tx.query_row(
                    "SELECT name FROM bots WHERE id=?1",
                    [request.scope.recipient.as_bytes()],
                    |row| row.get(0),
                )?;
                let always_ask = approvals::settings(&tx)?.1.always_ask;
                let Some(model) = db.settings.admission_snapshot() else {
                    return Ok(Err(Rejection::Unavailable));
                };
                let result = attempts::transition(
                    &tx,
                    &mut db.library,
                    &db.settings,
                    Command::Reserve(attempt),
                    // This initial review precedes dispatch and its execution deadline.
                    &Deadlines::new(),
                )?;
                tx.commit()?;
                Ok(result.map(|request| {
                    Start::Review(Box::new(Review {
                        claim: None,
                        request,
                        messages,
                        subsequent,
                        turn: root.turn,
                        recipient_name,
                        always_ask,
                        model,
                    }))
                }))
            })
            .await?;
        if matches!(outcome, Ok(Start::Review(_)) | Err(Rejection::Stopped(_))) {
            self.events_changed();
        }
        Ok(outcome)
    }
}

pub(super) fn finish(
    tx: &Transaction<'_>,
    library: &mut Library,
    settings: &Settings,
    input: Assessed,
    deadlines: &Deadlines,
) -> Result<Outcome> {
    let Assessed { review, assessment } = input;
    let request = review.request;
    let State::Claimed(attempt) = request.progress.state else {
        return Ok(Err(Rejection::Stale));
    };
    let running: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_work WHERE message_id=?1 AND turn_id=?2 AND status='running')",
        params![request.scope.action, review.turn.as_bytes()], |row| row.get(0),
    )?;
    if !running || superseded(tx, &request.scope)? {
        let result = attempts::transition(
            tx,
            library,
            settings,
            Command::Fail(attempt, Reason::Cancelled),
            deadlines,
        )?;
        return Ok(result.and(Err(Rejection::Stopped(Reason::Cancelled))));
    }
    let command = match assessment.intent {
        _ if !matches!(assessment.later_instruction, LaterInstruction::NoConflict) => {
            Command::Fail(attempt, Reason::Cancelled)
        }
        Intent::Direct { message_id, quote }
            if message_id == request.scope.action
                && !quote.trim().is_empty()
                && review
                    .messages
                    .iter()
                    .any(|m| m.message_id == message_id && m.text.contains(&quote)) =>
        {
            if matches!(assessment.always_ask, RuleMatch::NoMatch) {
                return decide(
                    tx,
                    library,
                    settings,
                    Decision {
                        request: request.id,
                        scope: request.scope,
                        authority: Authority::Reviewed { attempt },
                    },
                );
            }
            Command::Propose(Proposal(attempt))
        }
        Intent::Proposal => Command::Propose(Proposal(attempt)),
        Intent::Direct { .. } | Intent::Ambiguous | Intent::OutOfScope | Intent::Uncertain => {
            Command::Fail(attempt, Reason::Declined)
        }
    };
    attempts::transition(tx, library, settings, command, deadlines)
}
