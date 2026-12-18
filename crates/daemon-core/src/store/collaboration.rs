//! Durable Collaboration Requests. Only the Conversation writer applies a
//! transition. A receipt describes committed state, never a runtime notification.

use anyhow::Result;
use metheus_protocol::collaboration::CollaborationExtraction;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Store, knowledge::ObservedDocument, library::Library};
use crate::settings::{ModelTransport, Settings};

mod answer;
pub use answer::{TurnContext, TurnContext as AnswerContext};
mod actions;
pub use actions::{Action, PairedAction};
mod attempts;
mod content;
mod lifecycle;
pub(super) use content::safe_label;
pub(crate) use lifecycle::Recheck;
mod projection;
pub(super) use projection::retire_participant;
mod schedule;
pub(super) use attempts::restart;
pub(crate) use schedule::Scheduled;
pub(super) use schedule::active;
mod review;
pub use review::{Assessed, Assessment, Intent, Question, Review, Root, Start};
#[cfg(test)]
mod tests;

/// Snapshot of the writer's original monotonic alarms, including group siblings.
pub(crate) type Deadlines = std::collections::HashMap<Uuid, tokio::time::Instant>;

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

impl Budget {
    fn for_model(settings: &Settings) -> Self {
        let mut limits = Self::default();
        if let Some(cap) = settings
            .admission_snapshot()
            .and_then(|s| s.model().limits.max_output_tokens)
        {
            limits.review_tokens = limits.review_tokens.min(cap);
            limits.answer_tokens = limits.answer_tokens.min(cap);
            limits.report_tokens = limits.report_tokens.min(cap);
        }
        limits
    }

    fn within(self, limits: Self) -> bool {
        (1..=limits.review_tokens).contains(&self.review_tokens)
            && (1..=limits.answer_tokens).contains(&self.answer_tokens)
            && (1..=limits.report_tokens).contains(&self.report_tokens)
            && self.duration_ms <= limits.duration_ms
    }
}

/// Same question length ceiling as native Bot questions.
pub const MAX_TASK_CHARS: usize = 1024;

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
    generation: i64,
    policy: review::Policy,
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

impl State {
    // Delivery preserves the answer, but its follow-up can still be stopped.
    fn is_settled(self) -> bool {
        matches!(self, Self::Reported { .. } | Self::Stopped(_))
    }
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
    /// In citation order. Keep extraction provenance through pending delivery.
    pub extraction_methods: Vec<CollaborationExtraction>,
}

/// The response validator owns construction. Receipt storage cannot validate
/// what evidence the provider actually saw.
pub struct ValidatedAnswer {
    pub(crate) attempt: Attempt,
    pub(crate) answer: Answer,
}

/// Only a tool-free reporting turn can produce a publishable reply.
pub struct ValidatedReport {
    attempt: Attempt,
    text: String,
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
    /// Frozen public display metadata, outside the immutable authorization key.
    pub source_title: Option<String>,
    pub references_unavailable: bool,
    #[serde(deserialize_with = "answer::read_receipt")]
    pub answer: Option<AnswerReceipt>,
    pub delivered_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: Uuid,
    pub version: i64,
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
    #[cfg(test)]
    Proposal,
    Review,
}

/// Created by Daemon policy from an active root turn, never deserialized.
#[derive(Clone)]
pub struct Submission {
    turn: Uuid,
    action: i64,
    recipient: Uuid,
    task: String,
    output: Output,
    source: Option<ObservedDocument>,
    budget: Budget,
    intake: Intake,
    devices: Vec<Uuid>,
}

/// Only Daemon policy can attest to the authority for this exact scope.
pub struct Decision {
    request: Uuid,
    scope: Scope,
    authority: Authority,
}

/// Authenticated cancellation, decline or Daemon invalidation.
pub struct Stop {
    pub(crate) request: Uuid,
    pub(crate) reason: Reason,
}

/// Only a completed, in-scope review may create a human proposal.
pub struct Proposal(Attempt);

pub enum Command {
    Act(PairedAction),
    Assess(Box<Assessed>),
    Stop(Stop),
    // Store fixtures exercise transitions before reservation or pairing.
    #[cfg(test)]
    Submit(Submission),
    #[cfg(test)]
    Decide(Box<Decision>),
    Claim(Work),
    /// Only a successful reservation permits the caller to send this call.
    Reserve(Attempt),
    Release(Attempt),
    Fail(Attempt, Reason),
    /// The worker exited without observing a committed settlement.
    Abandon(Attempt),
    /// The review found no affirmative instruction. No target work is created.
    Propose(Proposal),
    Accept(ValidatedAnswer),
    Deliver(Uuid),
    Publish(ValidatedReport),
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

    pub(crate) async fn apply_collaboration_at(
        &self,
        command: Command,
        deadlines: Deadlines,
    ) -> Result<(Outcome, Option<Vec<Scheduled>>)> {
        let (outcome, schedule) = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let before = tx.total_changes();
                let expected = command.expected();
                if expected.is_some() {
                    // Keep the original attempt available until all effects,
                    // including timeline and notification rows, are ready.
                    tx.execute_batch("SAVEPOINT collaboration_step")?;
                }
                let result = match command {
                    Command::Assess(input) => {
                        review::finish(&tx, &mut db.library, &db.settings, *input, &deadlines)?
                    }
                    Command::Act(input) => {
                        actions::apply(&tx, &mut db.library, &db.settings, input, &deadlines)?
                    }
                    Command::Stop(stop) => attempts::invalidate(&tx, stop, &deadlines)?,
                    #[cfg(test)]
                    Command::Submit(input) => submit(&tx, &mut db.library, &db.settings, input)?,
                    #[cfg(test)]
                    Command::Decide(decision) => {
                        decide(&tx, &mut db.library, &db.settings, *decision)?
                    }
                    command => attempts::transition(
                        &tx,
                        &mut db.library,
                        &db.settings,
                        command,
                        &deadlines,
                    )?,
                };
                if result.is_ok() || matches!(result, Err(Rejection::Stopped(_))) {
                    // Replays return a receipt without writing. Group closure can
                    // change siblings while leaving the returned receipt intact.
                    let changed = tx.total_changes() != before;
                    let schedule = changed.then(|| schedule::active(&tx)).transpose()?;
                    if let (Some((id, state)), Ok(request)) = (expected, &result)
                        && request.active_time(&deadlines).is_none()
                    {
                        // SQLite can block even after authorization. Roll back
                        // the whole step and stop its exact pre-write state in
                        // the same transaction. COMMIT closes the savepoint.
                        tx.execute_batch("ROLLBACK TO collaboration_step")?;
                        let mut original = load(&tx, id)?
                            .ok_or_else(|| anyhow::anyhow!("missing Collaboration Request"))?;
                        anyhow::ensure!(
                            original.progress.state == state,
                            "changed Collaboration attempt"
                        );
                        attempts::stop(&tx, &mut original, Reason::TimedOut)?;
                        let schedule = schedule::active(&tx)?;
                        tx.commit()?;
                        return Ok((Err(Rejection::Stopped(Reason::TimedOut)), Some(schedule)));
                    }
                    tx.commit()?;
                    Ok((result, schedule))
                } else {
                    Ok((result, None))
                }
            })
            .await?;
        if schedule.is_some() {
            self.events_changed();
        }
        Ok((outcome, schedule))
    }
}

/// A new authored chat supersedes the input generation checked by `decide`.
/// Retire its old controls in the same transaction, even on offline desktops.
pub(super) fn supersede_proposals(tx: &Transaction<'_>, sender: Uuid) -> Result<()> {
    let ids = tx
        .prepare_cached(
            "SELECT id FROM collaboration_requests
             WHERE sender=?1 AND json_extract(progress, '$.state.kind')='proposed'",
        )?
        .query_map([sender.as_bytes()], |row| row.get(0).map(Uuid::from_bytes))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        let mut request = load(tx, id)?.ok_or_else(|| anyhow::anyhow!("missing proposal"))?;
        attempts::stop(tx, &mut request, Reason::Cancelled)?;
    }
    Ok(())
}

fn load(db: &Connection, id: Uuid) -> Result<Option<Request>> {
    let row: Option<(String, String, i64)> = db
        .query_row(
            "SELECT scope, progress, version FROM collaboration_requests WHERE id = ?1",
            [id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    row.map(|(scope, progress, version)| {
        let progress: Progress = serde_json::from_str(&progress)?;
        anyhow::ensure!(
            progress.delivered_at.is_none() || progress.answer.is_some(),
            "invalid delivered answer"
        );
        Ok(Request {
            id,
            version,
            scope: serde_json::from_str(&scope)?,
            progress,
        })
    })
    .transpose()
}

fn invalidated(
    db: &Connection,
    library: &mut Library,
    settings: &Settings,
    request: &Request,
) -> Result<Option<Reason>> {
    if !request.authorized(db, library)? {
        return Ok(Some(Reason::SourceUnavailable));
    }
    if Model::current(settings).as_ref() != Some(&request.scope.model)
        || !request.scope.budget.within(Budget::for_model(settings))
    {
        return Ok(Some(Reason::ModelChanged));
    }
    Ok(None)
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
    let source_title = input
        .source
        .as_ref()
        .map(ObservedDocument::title)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    let source = match input.source {
        Some(doc) if doc.reader == sender && doc.owner == input.recipient => Some(Document {
            id: doc.document,
            revision: doc.revision(),
        }),
        Some(_) => return Ok(Err(Rejection::Unavailable)),
        None => None,
    };
    let Some(policy) = review::Policy::snapshot(tx, input.recipient, input.devices)? else {
        return Ok(Err(Rejection::Unavailable));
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
        generation: review::generation(tx, sender)?,
        policy,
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
    if !content::concise(&scope.task)
        || !scope.budget.within(Budget::for_model(settings))
        || !scope.permitted(tx)?
        || !scope.current_source(tx, library)?
    {
        return Ok(Err(Rejection::Unavailable));
    }
    if tx.execute(
        "INSERT INTO collaboration_groups(action, targets) VALUES(?1, 1)
         ON CONFLICT(action) DO UPDATE SET targets=targets+1 WHERE closed=0 AND targets<3",
        [scope.action],
    )? == 0
    {
        return Ok(Err(Rejection::Conflict));
    }
    let id = Uuid::new_v4();
    let state = match input.intake {
        #[cfg(test)]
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
        source_title,
        references_unavailable: false,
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
        version: 1,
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
    // A change notification can retire the exact scope before its pending
    // review/approval returns. Preserve the reason in either ordering.
    if request.progress.state == State::Stopped(Reason::SourceUnavailable) {
        return Ok(Err(Rejection::Stopped(Reason::SourceUnavailable)));
    }
    let current = match decision.authority {
        Authority::Paired { desktop } => {
            request.progress.state == State::Proposed && actions::paired(tx, desktop)?
        }
        Authority::Reviewed { attempt } => {
            attempt.phase == Phase::Review
                && request.progress.state == State::Claimed(attempt)
                && request.progress.reserved(Phase::Review)
        }
    };
    if !current {
        return Ok(Err(Rejection::Stale));
    }
    if review::superseded(tx, &request.scope)? {
        attempts::stop(tx, &mut request, Reason::Cancelled)?;
        return Ok(Err(Rejection::Stopped(Reason::Cancelled)));
    }
    if let Some(reason) = invalidated(tx, library, settings, &request)? {
        attempts::stop(tx, &mut request, reason)?;
        return Ok(Err(Rejection::Stopped(reason)));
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

fn save(tx: &Transaction<'_>, request: &mut Request) -> Result<()> {
    request.version = tx.query_row(
        "UPDATE collaboration_requests SET progress=?2, version=version+1
         WHERE id=?1 AND version=?3 RETURNING version",
        params![
            request.id.as_bytes(),
            serde_json::to_string(&request.progress)?,
            request.version,
        ],
        |row| row.get(0),
    )?;
    request.publish(tx)
}
