//! Durable Collaboration Requests. Only the Conversation writer applies a
//! transition. A receipt describes committed state, never a runtime notification.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Store, knowledge::ObservedDocument, library::Library};
use crate::settings::{ModelTransport, Settings};

mod attempts;
mod projection;
pub(super) use attempts::restart;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Output {
    Answer,
    Summary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub review_tokens: u32,
    pub answer_tokens: u32,
    pub report_tokens: u32,
    pub duration_ms: u32,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            review_tokens: 256,
            answer_tokens: 1536,
            report_tokens: 768,
            duration_ms: 600_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    pub name: String,
    pub transport: Transport,
    pub context_window: Option<u32>,
    pub max_input_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transport {
    Builtin {
        provider: String,
        endpoint_hash: Option<[u8; 32]>,
    },
    Responses {
        configuration: Uuid,
        revision: i64,
    },
}

impl Model {
    fn current(settings: &Settings) -> Option<Self> {
        let snapshot = settings.admission_snapshot()?;
        let model = snapshot.model();
        let transport = match &model.transport {
            ModelTransport::Builtin {
                provider, endpoint, ..
            } => Transport::Builtin {
                provider: provider.name().into(),
                endpoint_hash: endpoint.as_ref().map(|url| {
                    let digest = ring::digest::digest(&ring::digest::SHA256, url.as_bytes());
                    digest.as_ref().try_into().expect("SHA-256 is 32 bytes")
                }),
            },
            ModelTransport::Responses {
                configuration,
                revision,
                ..
            } => Transport::Responses {
                configuration: *configuration,
                revision: *revision,
            },
        };
        Some(Self {
            name: model.id().into(),
            transport,
            context_window: model.limits.context_window,
            max_input_tokens: model.limits.max_input_tokens,
            max_output_tokens: model.limits.max_output_tokens,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub id: Uuid,
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub sender: Uuid,
    pub action: i64,
    pub recipient: Uuid,
    pub task: String,
    pub output: Output,
    pub source: Option<Document>,
    pub budget: Budget,
    pub model: Model,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Review,
    Answer,
    Report,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum State {
    Proposed,
    Queued(Phase),
    Claimed(Attempt),
    PendingDelivery,
    Reported { message: i64 },
    Stopped(Reason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub request: Uuid,
    pub phase: Phase,
    pub id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    Declined,
    Cancelled,
    TimedOut,
    SourceUnavailable,
    ModelChanged,
    Uncertain,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub attempt: Attempt,
    pub reserved_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Authority {
    Paired { desktop: Uuid },
    Reviewed { attempt: Attempt },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub text: String,
    pub citations: Vec<metheus_protocol::library::LibraryCitation>,
}

/// The response validator owns construction. Receipt storage cannot validate
/// what evidence the provider actually saw.
pub struct ValidatedAnswer {
    pub(crate) attempt: Attempt,
    pub(crate) answer: Answer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerReceipt {
    pub attempt: Attempt,
    pub accepted_at: i64,
    pub answer: Answer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub state: State,
    pub authority: Option<Authority>,
    pub dispatched_at: Option<i64>,
    pub deadline: Option<i64>,
    pub calls: Vec<Call>,
    pub answer: Option<AnswerReceipt>,
    pub delivered_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: Uuid,
    pub scope: Scope,
    pub progress: Progress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Work {
    pub order: i64,
    pub request: Uuid,
    pub bot: Uuid,
    pub phase: Phase,
}

#[derive(Clone, Copy)]
pub enum Intake {
    Proposal,
    Review,
}

/// Created by Daemon policy from an active root turn, never deserialized.
#[derive(Clone)]
pub struct Submission {
    pub(crate) turn: Uuid,
    pub(crate) action: i64,
    pub(crate) recipient: Uuid,
    pub(crate) task: String,
    pub(crate) output: Output,
    pub(crate) source: Option<ObservedDocument>,
    pub(crate) budget: Budget,
    pub(crate) intake: Intake,
}

/// Only Daemon policy can attest to the authority for this exact scope.
pub struct Decision {
    pub(crate) request: Uuid,
    pub(crate) scope: Scope,
    pub(crate) authority: Authority,
}

/// Authenticated cancellation, decline or Daemon invalidation.
pub struct Stop {
    pub(crate) request: Uuid,
    pub(crate) reason: Reason,
}

pub enum Command {
    Stop(Stop),
    Submit(Submission),
    Decide(Box<Decision>),
    Claim(Work),
    /// Only a successful reservation permits the caller to send this call.
    Reserve(Attempt),
    Release(Attempt),
    Fail(Attempt, Reason),
    /// The review found no affirmative instruction. No target work is created.
    Propose(Attempt),
    Accept(ValidatedAnswer),
    Deliver(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    InvalidOrigin,
    Conflict,
    Stale,
    Unavailable,
    Busy,
    Stopped(Reason),
}

pub type Outcome = Result<Request, Rejection>;

impl Store {
    pub async fn collaboration(&self, id: Uuid) -> Result<Option<Request>> {
        self.run(move |db| load(&db.connection, id)).await
    }

    pub async fn pending_collaboration_deliveries(&self) -> Result<Vec<Uuid>> {
        self.run(|db| {
            let mut query = db.connection.prepare_cached(
                "SELECT id FROM collaboration_requests
                WHERE json_extract(progress, '$.state.kind') = 'pending_delivery' ORDER BY rowid",
            )?;
            Ok(query
                .query_map([], |row| row.get(0).map(Uuid::from_bytes))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    pub async fn collaboration_queue(&self) -> Result<Vec<Work>> {
        use super::work::QueuedWork;
        Ok(self
            .ordered_queue()
            .await?
            .into_iter()
            .filter_map(|work| match work {
                QueuedWork::Message(_) => None,
                QueuedWork::Collaboration(work) => Some(work),
            })
            .collect())
    }

    pub(crate) async fn apply_collaboration(&self, command: Command) -> Result<Outcome> {
        let outcome = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let result = match command {
                    Command::Stop(stop) => attempts::invalidate(&tx, stop)?,
                    Command::Submit(input) => submit(&tx, &mut db.library, &db.settings, input)?,
                    Command::Decide(decision) => {
                        decide(&tx, &mut db.library, &db.settings, *decision)?
                    }
                    command => attempts::transition(&tx, &mut db.library, &db.settings, command)?,
                };
                if result.is_ok() || matches!(result, Err(Rejection::Stopped(_))) {
                    tx.commit()?;
                }
                Ok(result)
            })
            .await?;
        if outcome.is_ok() || matches!(outcome, Err(Rejection::Stopped(_))) {
            self.events_changed();
        }
        Ok(outcome)
    }
}

fn load(db: &Connection, id: Uuid) -> Result<Option<Request>> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT scope, progress FROM collaboration_requests WHERE id = ?1",
            [id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(scope, progress)| {
        Ok(Request {
            id,
            scope: serde_json::from_str(&scope)?,
            progress: serde_json::from_str(&progress)?,
        })
    })
    .transpose()
}

fn available(db: &Connection, library: &mut Library, scope: &Scope) -> Result<bool> {
    if scope.sender == scope.recipient
        || !Library::is_live(db, scope.sender)?
        || !Library::is_live(db, scope.recipient)?
    {
        return Ok(false);
    }
    let Some(doc) = scope.source else {
        return Ok(true);
    };
    super::knowledge::current_source(db, library, scope.recipient, doc.id, doc.revision)
}

fn submit(
    tx: &Transaction<'_>,
    library: &mut Library,
    settings: &Settings,
    input: Submission,
) -> Result<Outcome> {
    let sender = tx
        .query_row(
            "SELECT m.bot_id FROM conversation_work w JOIN messages m ON m.id=w.message_id
         WHERE w.message_id=?1 AND w.turn_id=?2 AND w.status='running' AND m.role=0
         AND NOT EXISTS (SELECT 1 FROM card_responses WHERE message_id=m.id)",
            params![input.action, input.turn.as_bytes()],
            |row| row.get(0).map(Uuid::from_bytes),
        )
        .optional()?;
    let Some(sender) = sender else {
        return Ok(Err(Rejection::InvalidOrigin));
    };
    let Some(model) = Model::current(settings) else {
        return Ok(Err(Rejection::Unavailable));
    };
    let source = match input.source {
        Some(doc) if doc.reader == sender && doc.owner == input.recipient => Some(Document {
            id: doc.document,
            revision: doc.revision(),
        }),
        Some(_) => return Ok(Err(Rejection::Unavailable)),
        None => None,
    };
    let scope = Scope {
        sender,
        action: input.action,
        recipient: input.recipient,
        task: input.task,
        output: input.output,
        source,
        model,
        budget: input.budget,
    };
    let existing = tx
        .query_row(
            "SELECT id FROM collaboration_requests WHERE action=?1 AND recipient=?2",
            params![scope.action, scope.recipient.as_bytes()],
            |row| row.get(0).map(Uuid::from_bytes),
        )
        .optional()?;
    if let Some(id) = existing {
        let request =
            load(tx, id)?.ok_or_else(|| anyhow::anyhow!("missing Collaboration Request"))?;
        return Ok(if request.scope == scope {
            Ok(request)
        } else {
            Err(Rejection::Conflict)
        });
    }
    if !available(tx, library, &scope)? {
        return Ok(Err(Rejection::Unavailable));
    }
    let id = Uuid::new_v4();
    let state = match input.intake {
        Intake::Proposal => State::Proposed,
        Intake::Review => State::Claimed(Attempt {
            request: id,
            id: Uuid::new_v4(),
            phase: Phase::Review,
        }),
    };
    let progress = Progress {
        state,
        authority: None,
        dispatched_at: None,
        deadline: None,
        calls: vec![],
        answer: None,
        delivered_at: None,
    };
    tx.execute(
        "INSERT INTO collaboration_requests(id, sender, action, recipient, scope, progress)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            id.as_bytes(),
            sender.as_bytes(),
            scope.action,
            scope.recipient.as_bytes(),
            serde_json::to_string(&scope)?,
            serde_json::to_string(&progress)?
        ],
    )?;
    let request = Request {
        id,
        scope,
        progress,
    };
    request.publish(tx)?;
    Ok(Ok(request))
}

fn decide(
    tx: &Transaction<'_>,
    library: &mut Library,
    settings: &Settings,
    decision: Decision,
) -> Result<Outcome> {
    let Some(mut request) = load(tx, decision.request)? else {
        return Ok(Err(Rejection::Stale));
    };
    if request.scope != decision.scope {
        return Ok(Err(Rejection::Conflict));
    }
    let current = match decision.authority {
        Authority::Paired { .. } => request.progress.state == State::Proposed,
        Authority::Reviewed { attempt } => {
            attempt.phase == Phase::Review
                && request.progress.state == State::Claimed(attempt)
                && request.progress.reserved(Phase::Review)
        }
    };
    if !current {
        return Ok(Err(Rejection::Stale));
    }
    if !available(tx, library, &request.scope)?
        || Model::current(settings).as_ref() != Some(&request.scope.model)
    {
        return Ok(Err(Rejection::Unavailable));
    }
    let now = chrono::Utc::now().timestamp_millis();
    request.progress.authority = Some(decision.authority);
    request.progress.dispatched_at = Some(now);
    request.progress.deadline = Some(now + i64::from(request.scope.budget.duration_ms));
    enqueue(tx, &mut request, Phase::Answer)?;
    Ok(Ok(request))
}

fn enqueue(tx: &Transaction<'_>, request: &mut Request, phase: Phase) -> Result<()> {
    request.progress.state = State::Queued(phase);
    tx.execute(
        "INSERT INTO conversation_work(request_id,kind,status) VALUES(?1,?2,'queued')",
        params![request.id.as_bytes(), phase.kind()],
    )?;
    save(tx, request)
}

fn save(tx: &Transaction<'_>, request: &Request) -> Result<()> {
    tx.execute(
        "UPDATE collaboration_requests SET progress=?2 WHERE id=?1",
        params![
            request.id.as_bytes(),
            serde_json::to_string(&request.progress)?
        ],
    )?;
    request.publish(tx)
}
