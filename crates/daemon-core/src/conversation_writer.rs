//! Ordered write coordinator bridging HTTP requests, SQLite storage, and the Agent runtime.

use std::collections::HashSet;
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc as sync};
use std::time::Duration;

use futures::future::BoxFuture;
use metheus_protocol::conversation::AttachmentWarning;
use tokio::sync::{SemaphorePermit, mpsc, oneshot};
use tokio::task::JoinSet;
use uuid::Uuid;

mod collaboration_recovery;
mod collaboration_wakes;
use crate::duties;
use crate::file_changes::{InitialSnapshot, Watches};
use crate::logging::agent_wait;
use crate::precheck::Observation;
use crate::recall::Recall;
use crate::reply_entry_id::ReplyEntryId;
use crate::runtime_port::{
    PlanningProposal, RuntimeCommand, RuntimePlanning, RuntimeSubmit, TurnRequest,
};
use crate::settings::providers::{Error as ProviderError, Mutation, Status as ProviderStatus};
use crate::settings::{SettingsUpdate, SwitchConfirmation, Update};
use crate::store::collaboration;
use crate::store::scheduled_tasks::{
    Arguments, Change, EventAdmission, Published, Release, Report as ScheduledReport, Run, Stage,
    WebhookPendingFull, events::Event as TriggerEvent,
};
use crate::store::work::{
    QueuedWork, Report, ReportCoverage, Retry, Settlement, TurnFailure, UserMessageSource,
};
use crate::store::{
    ActiveExecution, Admission, CardRejection, History, MessageInput, Receipt, Reply, ReplySegment,
    Store, TurnEvent,
};
use crate::stream_event::StreamEvent;
pub use collaboration_recovery::CollaborationClaim;
use collaboration_recovery::{LocalWrite, Pending};
use collaboration_wakes::Wakes;

/// Domain failure returned by [`ConversationWriter`] across its seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriterError {
    Unavailable,
    RuntimeUnavailable,
    ShuttingDown,
    Storage,
}

/// Outcome of admitting an incoming Scheduled Task webhook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookOutcome {
    Accepted,
    Rejected,
    PendingFull,
}

/// Outcome of admitting a user message or Card Response into a Conversation.
pub enum MessageOutcome {
    Accepted(Option<Receipt>),
    BotNotFound,
    AttachmentNotFound,
    Unconfigured,
    CardRejected(CardRejection),
}

/// Outcome of a finished Agent Turn ready to be persisted and broadcast.
pub struct SettledTurn {
    pub bot: Uuid,
    pub turn_id: Uuid,
    pub answer: Result<Option<Reply>, TurnFailure>,
    pub reply: Option<ReplyEntryId>,
    pub duties: Option<duties::Update>,
    pub work: Settlement,
    pub streams: Vec<ReplySink>,
    pub executions: Vec<ActiveExecution>,
}

/// A subscriber may fall behind or disconnect without holding up execution or persistence.
#[derive(Clone)]
pub struct ReplySink(Arc<Mutex<Option<mpsc::Sender<StreamEvent>>>>);

impl ReplySink {
    pub fn new(stream: mpsc::Sender<StreamEvent>) -> Self {
        Self(Arc::new(Mutex::new(Some(stream))))
    }

    pub(crate) fn send_all(streams: &[Self], event: StreamEvent) {
        for stream in streams {
            stream.send(event.clone());
        }
    }

    fn send(&self, event: StreamEvent) {
        let mut stream = self.0.lock().expect("reply sink lock poisoned");
        if stream
            .as_ref()
            .is_some_and(|sender| sender.try_send(event).is_err())
        {
            *stream = None;
        }
    }

    fn finish(&self, event: StreamEvent) {
        if let Some(sender) = self.0.lock().expect("reply sink lock poisoned").take() {
            let _ = sender.try_send(event);
        }
    }
}

/// Shared handle for submitting ordered writes to the Conversation coordinator.
#[derive(Clone)]
pub struct ConversationWriter(mpsc::UnboundedSender<ConversationCommand>);

/// Creates a connected writer handle and command receiver.
pub fn channel() -> (
    ConversationWriter,
    mpsc::UnboundedReceiver<ConversationCommand>,
) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (ConversationWriter(sender), receiver)
}

impl ConversationWriter {
    /// Wait for restored projections, pending deliveries and the ordered queue
    /// to be loaded. If recovery stops the writer, the reply channel closes.
    pub async fn wait_until_ready(&self) -> anyhow::Result<()> {
        self.request_raw(|ready| {
            ConversationCommand::run(move |_| {
                Box::pin(async move {
                    let _ = ready.send(());
                })
            })
        })
        .await
        .map_err(|error| anyhow::anyhow!("writer startup failed: {error:?}"))
    }

    pub fn drain(&self) {
        let _ = self.0.send(ConversationCommand::Drain);
    }

    pub async fn manage_scheduled(
        &self,
        bot: Uuid,
        args: Arguments,
        source: Option<UserMessageSource>,
        initial: Option<InitialSnapshot>,
    ) -> Result<serde_json::Value, WriterError> {
        self.request(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .manage_scheduled(bot, args, source)
                        .await
                        .map_err(log_storage_error)
                        .and_then(|(value, change)| {
                            if let Some(change) = change {
                                ctx.send_schedule_change(change, initial)?;
                            }
                            Ok(value)
                        });
                    let _ = reply.send(result);
                })
            })
        })
        .await
    }

    pub async fn delete_scheduled(&self, bot: Uuid, id: Uuid) -> Result<bool, WriterError> {
        self.request(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .delete_scheduled(bot, id)
                        .await
                        .map_err(log_storage_error)
                        .and_then(|change| {
                            let Some(change) = change else {
                                return Ok(false);
                            };
                            ctx.send_schedule_change(change, None)?;
                            Ok(true)
                        });
                    let _ = reply.send(result);
                })
            })
        })
        .await
    }

    pub async fn toggle_scheduled(
        &self,
        bot: Uuid,
        id: Uuid,
        enabled: bool,
    ) -> Result<bool, WriterError> {
        self.request(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .toggle_scheduled(bot, id, enabled)
                        .await
                        .map_err(log_storage_error)
                        .and_then(|result| {
                            let Some((_, change)) = result else {
                                return Ok(false);
                            };
                            if let Some(change) = change {
                                ctx.send_schedule_change(change, None)?;
                            }
                            Ok(true)
                        });
                    let _ = reply.send(result);
                })
            })
        })
        .await
    }

    pub fn start_scheduled(
        &self,
        bot: Uuid,
        id: Uuid,
        deadline: chrono::DateTime<chrono::Utc>,
        history: History,
    ) -> Result<Option<Run>, WriterError> {
        self.request_blocking("start_scheduled", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let run = ctx
                        .store
                        .start_scheduled(bot, id, deadline, history)
                        .await
                        .map_err(log_storage_error)
                        .and_then(|trigger| {
                            if trigger.next.is_some() {
                                // Hand off in writer order so a pending edit cannot replace this alarm
                                // with the occurrence we just consumed.
                                ctx.runtime
                                    .submit(RuntimeCommand::ArmScheduled {
                                        task: id,
                                        bot,
                                        deadline: trigger.next,
                                    })
                                    .map_err(|_| WriterError::RuntimeUnavailable)?;
                            }
                            Ok(trigger.run)
                        });
                    track_scheduled_root(&mut ctx.live, run.as_ref().ok().and_then(Option::as_ref));
                    let _ = reply.send(run);
                })
            })
        })
    }

    pub fn start_scheduled_event(
        &self,
        event: TriggerEvent,
        history: History,
    ) -> Result<Option<Run>, WriterError> {
        self.request_blocking("start_scheduled_event", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let run = ctx
                        .store
                        .start_scheduled_event(event, history)
                        .await
                        .map_err(log_storage_error);
                    track_scheduled_root(&mut ctx.live, run.as_ref().ok().and_then(Option::as_ref));
                    let _ = reply.send(run);
                })
            })
        })
    }

    pub async fn receive_webhook(
        &self,
        event: TriggerEvent,
        permit: SemaphorePermit<'static>,
    ) -> Result<WebhookOutcome, WriterError> {
        let (reply, admission) = oneshot::channel();
        self.0
            .send(ConversationCommand::ReceiveWebhook { event, reply })
            .map_err(log_writer_unavailable)?;
        // A disconnected sender must not release the slot while its event is still in flight.
        tokio::spawn(async move {
            let _permit = permit;
            admission.await
        })
        .await
        .map_err(log_writer_unavailable)?
        .map_err(log_writer_unavailable)?
    }

    pub fn complete_precheck(
        &self,
        id: Uuid,
        observation: Observation,
        history: History,
    ) -> Result<Option<Run>, WriterError> {
        self.request_blocking("complete_precheck", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let run = ctx
                        .store
                        .complete_precheck(id, observation, history)
                        .await
                        .map_err(log_storage_error)
                        .and_then(|completed| {
                            let Some(completed) = completed else {
                                return Ok(None);
                            };
                            ctx.dispatch_release(completed.release)?;
                            Ok(completed.action)
                        });
                    track_scheduled_root(&mut ctx.live, run.as_ref().ok().and_then(Option::as_ref));
                    let _ = reply.send(run);
                })
            })
        })
    }

    pub fn stop_scheduled_run(&self, bot: Uuid, run: Uuid) -> Result<bool, WriterError> {
        self.request_blocking("stop_scheduled_run", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .stop_scheduled_run(bot, run)
                        .await
                        .map_err(log_storage_error)
                        .and_then(|stopped| {
                            let Some(release) = stopped else {
                                return Ok(false);
                            };
                            ctx.dispatch_release(release)?;
                            Ok(true)
                        });
                    let _ = reply.send(result);
                })
            })
        })
    }

    pub fn finish_scheduled(
        &self,
        id: Uuid,
        report: ScheduledReport,
        correction: Option<ReportCoverage>,
    ) -> Result<Option<Published>, WriterError> {
        self.request_blocking("finish_scheduled", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let message = ctx
                        .store
                        .finish_scheduled(id, report, correction)
                        .await
                        .map_err(log_storage_error)
                        .and_then(|finished| {
                            let Some(finished) = finished else {
                                return Ok(None);
                            };
                            if finished.published.is_some() {
                                ctx.recall.history_changed();
                            }
                            ctx.dispatch_release(finished.release)?;
                            Ok(finished.published)
                        });
                    let _ = reply.send(message);
                })
            })
        })
    }

    pub fn commit_subagent_report(
        &self,
        bot: Uuid,
        answer: Reply,
        source: Report,
        title: String,
    ) -> Result<Published, WriterError> {
        self.request_blocking("commit_subagent_report", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let message = ctx
                        .store
                        .commit_subagent_report(bot, answer, source, title)
                        .await
                        .map_err(log_storage_error);
                    if message.is_ok() {
                        ctx.recall.history_changed();
                    }
                    let _ = reply.send(message);
                })
            })
        })
    }

    pub async fn delete_bot(&self, bot: Uuid) -> Result<bool, WriterError> {
        self.request(|reply| ConversationCommand::DeleteBot { bot, reply })
            .await
    }

    pub async fn retry_deletion(&self, bot: Uuid) -> Result<(), WriterError> {
        self.request(|reply| ConversationCommand::RetryDeletion { bot, reply })
            .await
    }

    pub fn delete_bot_data(&self, bot: Uuid) -> Result<bool, WriterError> {
        self.request_blocking("delete_bot", |committed| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .delete_bot_data(bot)
                        .await
                        .map_err(log_storage_error);
                    let _ = committed.send(result.map(|schedule| {
                        let Some(schedule) = schedule else {
                            return false;
                        };
                        ctx.live.remove(&bot);
                        ctx.watches.discard_bot(bot);
                        ctx.reconcile_collaboration(schedule);
                        true
                    }));
                })
            })
        })
    }

    pub async fn update_settings(
        &self,
        input: SettingsUpdate,
        confirmation: SwitchConfirmation,
    ) -> Result<anyhow::Result<Update>, WriterError> {
        self.request_raw(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let update = ctx.store.update_settings(input, confirmation).await;
                    if matches!(update, Ok(Update::Saved(_))) {
                        let _ = ctx.runtime.submit(RuntimeCommand::RecheckWork);
                    }
                    let _ = reply.send(update);
                })
            })
        })
        .await
    }

    pub async fn mutate_provider(
        &self,
        mutation: Mutation,
        confirmation: SwitchConfirmation,
    ) -> Result<Result<ProviderStatus, ProviderError>, WriterError> {
        self.request_raw(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let update = ctx.store.mutate_provider(mutation, confirmation).await;
                    if update.is_ok() {
                        let _ = ctx.runtime.submit(RuntimeCommand::RecheckWork);
                    }
                    let _ = reply.send(update);
                })
            })
        })
        .await
    }

    /// Freeze a root question and reserve at most one intent review. A replay
    /// returns the current receipt without permission to call the reviewer.
    pub async fn begin_collaboration(
        &self,
        root: collaboration::Root,
        question: collaboration::Question,
    ) -> Result<Result<collaboration::Start, collaboration::Rejection>, WriterError> {
        let owner = self.clone();
        self.request(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let mut result = ctx
                        .store
                        .begin_collaboration(root, question)
                        .await
                        .map_err(log_storage_error);
                    if let Ok(Ok(collaboration::Start::Review(review))) = &mut result {
                        review.claim = Some(owner.own_claim(review.request()));
                    }
                    let _ = reply.send(result);
                })
            })
        })
        .await
    }

    /// Apply a decision from the authenticated desktop on its displayed card.
    pub async fn collaboration_action(
        &self,
        desktop: Uuid,
        bot: Uuid,
        request: Uuid,
        version: i64,
        action: collaboration::Action,
    ) -> Result<collaboration::Outcome, WriterError> {
        self.collaborate(collaboration::Command::Act(collaboration::PairedAction {
            desktop,
            bot,
            request,
            version,
            action,
        }))
        .await
    }

    /// Return only after the transition and any new work commit together.
    pub(crate) async fn collaborate(
        &self,
        command: collaboration::Command,
    ) -> Result<collaboration::Outcome, WriterError> {
        self.request(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let _ = reply.send(ctx.transition(command).await);
                })
            })
        })
        .await
    }

    /// Called from the exclusive Agent pass, like `started`. Only acquiring the
    /// foreground slot is synchronous. Evidence and inference run independently.
    pub fn claim_collaboration(
        &self,
        work: collaboration::Work,
    ) -> Result<Result<CollaborationClaim, collaboration::Rejection>, WriterError> {
        let owner = self.clone();
        self.request_blocking("claim_collaboration", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let outcome = if ctx.wakes.claim_deferred(work.request) {
                        Ok(Err(collaboration::Rejection::Busy))
                    } else {
                        match ctx.transition(collaboration::Command::Claim(work)).await {
                            Err(WriterError::Storage) => {
                                ctx.wakes.defer_claim(work.request);
                                Ok(Err(collaboration::Rejection::Busy))
                            }
                            result => result,
                        }
                    };
                    let _ = reply.send(
                        outcome.map(|result| result.map(|request| owner.own_claim(&request))),
                    );
                })
            })
        })
    }

    pub async fn retry_work(&self, source: UserMessageSource) -> Result<Retry, WriterError> {
        self.request(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = match ctx.store.retry(source).await {
                        Ok(Retry::Queued) => ctx
                            .runtime
                            .submit(RuntimeCommand::Recover(source))
                            .map_err(|_| WriterError::RuntimeUnavailable)
                            .map(|()| {
                                ctx.live.insert(source.bot);
                                Retry::Queued
                            }),
                        Ok(other) => Ok(other),
                        Err(error) => Err(log_storage_error(error)),
                    };
                    let _ = reply.send(result);
                })
            })
        })
        .await
    }

    pub fn started(
        &self,
        bot: Uuid,
        turn: Uuid,
        sources: Vec<UserMessageSource>,
        reports: Vec<ReportCoverage>,
    ) -> Result<Vec<i64>, WriterError> {
        self.request_blocking("start_turn", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .start_work(bot, turn, sources, reports)
                        .await
                        .map_err(log_storage_error);
                    let _ = reply.send(result);
                })
            })
        })
    }

    pub fn acknowledge_dispatch(
        &self,
        bot: Uuid,
        turn: Uuid,
        message_ids: Vec<i64>,
    ) -> Result<(), WriterError> {
        self.request_blocking("acknowledge_dispatch", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .acknowledge_dispatch(bot, turn, message_ids)
                        .await
                        .map_err(log_storage_error);
                    let _ = reply.send(result);
                })
            })
        })
    }

    pub fn delegated(&self, source: UserMessageSource, turn: Uuid, report: Report) -> bool {
        self.commit_blocking("commit_delegation", |committed| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .add_delegation(source, turn, report)
                        .await
                        .map_err(log_storage_error);
                    let _ = committed.send(result.is_ok());
                })
            })
        })
    }

    pub fn consumed_report(
        &self,
        bot: Uuid,
        report: ReportCoverage,
        outcome: Result<(), TurnFailure>,
    ) {
        let _ = self.0.send(ConversationCommand::run(move |ctx| {
            Box::pin(async move {
                let _ = ctx
                    .store
                    .consume_report(bot, report, outcome)
                    .await
                    .map_err(log_storage_error);
            })
        }));
    }

    pub async fn admit_message(
        &self,
        bot: Uuid,
        input: MessageInput,
        desktop: Option<Uuid>,
        stream: Option<ReplySink>,
    ) -> Result<MessageOutcome, WriterError> {
        self.request(|accepted| ConversationCommand::Message {
            bot,
            input,
            desktop,
            stream,
            accepted,
        })
        .await
    }

    /// Deliver the same persisted warning to the submitting client and reconnecting clients.
    pub fn record_attachment_warning(
        &self,
        bot: Uuid,
        warning: AttachmentWarning,
        stream: Option<ReplySink>,
    ) {
        let _ = self.0.send(ConversationCommand::run(move |ctx| {
            Box::pin(async move {
                let record = match ctx.store.record_attachment_warning(bot, warning).await {
                    Ok(record) => record,
                    Err(error) => {
                        log_storage_error(error);
                        return;
                    }
                };
                if let Some(stream) = stream {
                    stream.send(record.into());
                }
            })
        }));
    }

    pub fn commit_interim_reply(
        &self,
        bot: Uuid,
        position: ReplySegment,
        entry: ReplyEntryId,
        message: Reply,
        streams: &[ReplySink],
    ) -> Result<i64, WriterError> {
        let (record, id) = self.request_blocking("commit_interim_reply", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .commit_interim_reply(bot, position, entry, message)
                        .await
                        .map_err(log_storage_error);
                    if result.is_ok() {
                        ctx.recall.history_changed();
                    }
                    let _ = reply.send(result);
                })
            })
        })?;
        ReplySink::send_all(streams, record.into());
        Ok(id)
    }

    pub fn settled(&self, turn: SettledTurn) {
        let _ = self.0.send(ConversationCommand::Settled(turn));
    }

    async fn request_raw<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<T>) -> ConversationCommand,
    ) -> Result<T, WriterError> {
        let (reply, result) = oneshot::channel();
        self.0.send(build(reply)).map_err(log_writer_unavailable)?;
        result.await.map_err(log_writer_unavailable)
    }

    async fn request<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T, WriterError>>) -> ConversationCommand,
    ) -> Result<T, WriterError> {
        self.request_raw(build).await?
    }

    fn request_blocking<T>(
        &self,
        operation: &'static str,
        build: impl FnOnce(sync::SyncSender<Result<T, WriterError>>) -> ConversationCommand,
    ) -> Result<T, WriterError> {
        let (reply, result) = sync::sync_channel(1);
        self.0.send(build(reply)).map_err(log_writer_unavailable)?;
        agent_wait(operation, || result.recv()).map_err(log_writer_unavailable)?
    }

    fn commit_blocking(
        &self,
        operation: &'static str,
        build: impl FnOnce(sync::SyncSender<bool>) -> ConversationCommand,
    ) -> bool {
        let (committed, result) = sync::sync_channel(1);
        self.0.send(build(committed)).is_ok()
            && agent_wait(operation, || result.recv()).unwrap_or(false)
    }
}

pub enum ConversationCommand {
    Run(WriterOperation),
    Drain,
    RetryDeletion {
        bot: Uuid,
        reply: oneshot::Sender<Result<(), WriterError>>,
    },
    DeleteBot {
        bot: Uuid,
        reply: oneshot::Sender<Result<bool, WriterError>>,
    },
    Message {
        bot: Uuid,
        input: MessageInput,
        desktop: Option<Uuid>,
        stream: Option<ReplySink>,
        accepted: oneshot::Sender<Result<MessageOutcome, WriterError>>,
    },
    ReceiveWebhook {
        event: TriggerEvent,
        reply: oneshot::Sender<Result<WebhookOutcome, WriterError>>,
    },
    Settled(SettledTurn),
}

type WriterOperation = Box<dyn for<'a> FnOnce(&'a mut WriterCtx<'_>) -> BoxFuture<'a, ()> + Send>;

impl ConversationCommand {
    fn run(
        operation: impl for<'a> FnOnce(&'a mut WriterCtx<'_>) -> BoxFuture<'a, ()> + Send + 'static,
    ) -> Self {
        Self::Run(Box::new(operation))
    }
}

/// Holds the state shared by ordered writes and their runtime handoffs.
pub struct WriterCtx<'store> {
    store: &'store Store,
    runtime: Arc<dyn RuntimeSubmit>,
    live: HashSet<Uuid>,
    watches: Watches,
    wakes: Wakes,
    pending: Vec<Pending>,
    recall: Recall,
}

impl WriterCtx<'_> {
    async fn transition(
        &mut self,
        command: collaboration::Command,
    ) -> Result<collaboration::Outcome, WriterError> {
        // A failed expiry write must never reopen a monotonic deadline,
        // even if the wall clock has moved backwards.
        let deadlines = self.wakes.deadlines();
        if command
            .expected()
            .and_then(|(id, _)| deadlines.get(&id))
            .is_some_and(|at| tokio::time::Instant::now() >= *at)
        {
            return Ok(Err(collaboration::Rejection::Stopped(
                collaboration::Reason::TimedOut,
            )));
        }
        let (outcome, schedule) = self
            .store
            .apply_collaboration_at(command, deadlines)
            .await
            .map_err(log_storage_error)?;
        if let Some(schedule) = schedule {
            // Acceptance is durable even if its caller or this writer disappears
            // before the separate delivery transaction runs.
            if let Ok(request) = &outcome {
                match request.progress.state {
                    collaboration::State::PendingDelivery => self
                        .pending
                        .push(Pending::new(LocalWrite::Deliver(request.id))),
                    collaboration::State::Reported { .. } => self.recall.history_changed(),
                    _ => {}
                }
            }
            self.reconcile_collaboration(schedule);
        }
        Ok(outcome)
    }

    fn reconcile_collaboration(&mut self, schedule: Vec<collaboration::Scheduled>) {
        let (new, stopped) = self.wakes.reconcile(schedule);
        for wake in new {
            let _ = self.runtime.submit(RuntimeCommand::Collaboration(wake));
        }
        if stopped {
            self.pending.retain(|write| write.active(&self.wakes));
            let _ = self.runtime.submit(RuntimeCommand::RecheckWork);
        }
    }

    fn send_schedule_change(
        &self,
        change: Change,
        initial: Option<InitialSnapshot>,
    ) -> Result<(), WriterError> {
        let command = match change {
            Change::Arm(plan) => {
                self.watches.set(plan.id, plan.registration(), initial);
                RuntimeCommand::arm_scheduled(*plan)
            }
            Change::Disarm { task, run } => {
                self.watches.set(task, None, None);
                RuntimeCommand::DisarmScheduled { task, run }
            }
        };
        self.runtime
            .submit(command)
            .map_err(|_| WriterError::RuntimeUnavailable)?;
        Ok(())
    }

    fn dispatch_scheduled(&mut self, run: Run) -> Result<(), WriterError> {
        track_scheduled_root(&mut self.live, Some(&run));
        self.runtime
            .submit(RuntimeCommand::RunScheduled(Box::new(run)))
            .map_err(|_| WriterError::RuntimeUnavailable)?;
        Ok(())
    }

    fn dispatch_release(&mut self, release: Release) -> Result<(), WriterError> {
        if let Some(change) = release.change {
            self.send_schedule_change(change, None)?;
        }
        if let Some(run) = release.run {
            self.dispatch_scheduled(run)?;
        }
        Ok(())
    }
}

/// Scheduled Work to dispatch and the workspace to watch as the writer starts.
#[derive(Default)]
pub struct ConversationStartup {
    pub profiles: Option<crate::bot_computer::Profiles>,
    pub workspace: Option<PathBuf>,
    pub runs: Vec<Run>,
}

pub async fn run(
    store: Store,
    runtime: Arc<dyn RuntimeSubmit>,
    planner: impl RuntimePlanning,
    mut commands: mpsc::UnboundedReceiver<ConversationCommand>,
    recall: Recall,
    startup: ConversationStartup,
) {
    // Subscribe before checking restored work. The Daemon has bound its
    // Workspace by now, so recovered links can be checked before any wake.
    let mut policy = store.collaboration_policy_changes.subscribe();
    let mut library = store.subscribe_library_changes();
    if let Err(error) = store
        .revalidate_collaborations(collaboration::Recheck::All, collaboration::Deadlines::new())
        .await
    {
        log_storage_error(error);
        return;
    }
    let watches = Watches::new(startup.workspace, runtime.clone());
    let mut ctx = WriterCtx {
        store: &store,
        runtime,
        live: HashSet::new(),
        watches,
        wakes: Wakes::default(),
        pending: match store.pending_collaboration_deliveries().await {
            Ok(ids) => ids
                .into_iter()
                .map(|id| Pending::new(LocalWrite::Deliver(id)))
                .collect(),
            Err(error) => {
                log_storage_error(error);
                return;
            }
        },
        recall,
    };
    ctx.recall.history_changed();
    let mut wakes = match ctx.store.collaboration_schedule().await {
        Ok(schedule) => ctx.wakes.reconcile(schedule).0,
        Err(error) => {
            log_storage_error(error);
            return;
        }
    };
    let queued = match ctx.store.ordered_queue().await {
        Ok(queued) => queued,
        Err(error) => {
            log_storage_error(error);
            return;
        }
    };
    for item in queued {
        let command = match item {
            QueuedWork::Message(source) => {
                ctx.live.insert(source.bot);
                RuntimeCommand::Recover(source)
            }
            QueuedWork::Collaboration(work) => {
                let Some(wake) = wakes.pop_front().filter(|wake| wake.work == work) else {
                    tracing::error!(error_code = "collaboration_recovery_order");
                    return;
                };
                RuntimeCommand::Collaboration(wake)
            }
        };
        if ctx.runtime.submit(command).is_err() {
            return;
        }
    }
    match ctx.store.scheduled_plans(None).await {
        Ok(plans) => {
            for plan in plans {
                ctx.watches.set(plan.id, plan.registration(), None);
                if ctx
                    .runtime
                    .submit(RuntimeCommand::arm_scheduled(plan))
                    .is_err()
                {
                    return;
                }
            }
        }
        Err(error) => {
            log_storage_error(error);
            return;
        }
    }
    for run in startup.runs {
        if ctx.dispatch_scheduled(run).is_err() {
            return;
        }
    }
    let mut proposals = JoinSet::new();
    let shutdown = store.shutdown();
    let mut stopping = false;
    const INITIAL_RETRY: Duration = Duration::from_millis(100);
    let mut retry_at = None;
    let mut backoff = INITIAL_RETRY;
    let mut recheck_at = None;
    // Keep SQLite admission and reply commits in order with their runtime handoff.
    loop {
        let command = tokio::select! {
            change = async {
                use collaboration::Recheck;
                if let Some(at) = recheck_at {
                    tokio::time::sleep_until(at).await;
                    return Recheck::All;
                }
                tokio::select! {
                    _ = policy.changed() => Recheck::Policy,
                    event = library.recv() => event.map_or(Recheck::All, |change| Recheck::Library(change.bot_id)),
                }
            }, if !stopping => {
                recheck_at = None;
                match store.revalidate_collaborations(change, ctx.wakes.deadlines()).await {
                    Ok(Some(schedule)) => ctx.reconcile_collaboration(schedule),
                    Ok(None) => (),
                    Err(error) => {
                        log_storage_error(error);
                        recheck_at = Some(tokio::time::Instant::now() + Duration::from_secs(1));
                    }
                }
                continue;
            }
            index = Pending::next(&ctx.pending), if !stopping => {
                ctx.pending.remove(index).apply(&mut ctx).await;
                continue;
            }
            expiry = ctx.wakes.next(), if !stopping => {
                if let Some((request, deadline)) = expiry {
                    if let Err(error) = store.expire_collaboration(request, deadline).await {
                        log_storage_error(error);
                        ctx.wakes.defer_expiry(request);
                        continue;
                    }
                    ctx.wakes.remove(request);
                }
                let _ = ctx.runtime.submit(RuntimeCommand::RecheckWork);
                continue;
            }
            command = commands.recv() => command,
            _ = async {
                let released = store.scheduled_pauses.released.notified();
                if let Some(deadline) = retry_at {
                    let _ = tokio::time::timeout_at(deadline, released).await;
                } else {
                    released.await;
                }
            }, if !stopping => {
                // Re-read the live revisions on retry. A new Takeover may have
                // withdrawn the release while the writer handled other work.
                retry_at = None;
                for (bot, revision) in store.scheduled_pauses.ready() {
                    let runs = match store.resume_scheduled(bot, revision).await {
                        Ok(runs) => runs,
                        Err(error) => {
                            log_storage_error(error);
                            retry_at = Some(tokio::time::Instant::now() + backoff);
                            continue;
                        }
                    };
                    for run in runs {
                        if ctx.dispatch_scheduled(run).is_err() { return; }
                    }
                }
                backoff = if retry_at.is_some() {
                    (backoff * 2).min(Duration::from_secs(5))
                } else {
                    INITIAL_RETRY
                };
                continue;
            },
            _ = shutdown.wait_for_work_cancellation(), if !stopping => {
                stopping = true;
                proposals.abort_all();
                continue;
            }
            proposal = proposals.join_next(), if !proposals.is_empty() => {
                if let Some(Ok(Some(PlanningProposal { bot, revision, arguments }))) = proposal
                    && !stopping
                    && !shutdown.requested()
                {
                    match ctx.store.create_autonomous_task(bot, revision, arguments).await {
                        Ok(Some(change)) => { let _ = ctx.send_schedule_change(change, None); }
                        Ok(None) => {}
                        Err(error) => { log_storage_error(error); }
                    }
                }
                continue;
            }
        };
        let Some(command) = command else { break };
        match command {
            ConversationCommand::Run(operation) => operation(&mut ctx).await,
            ConversationCommand::Drain => {
                commands.close();
                stopping = true;
                proposals.shutdown().await;
            }
            ConversationCommand::RetryDeletion { bot, reply } => {
                let result = match &startup.profiles {
                    Some(profiles) => profiles.retry(bot).await.map_err(log_storage_error),
                    None => Err(WriterError::Unavailable),
                };
                let _ = reply.send(result);
            }
            ConversationCommand::DeleteBot { bot, reply } => {
                // The runtime calls back into this writer to commit the deletion.
                // Keep cleanup independent of both the HTTP caller and the writer loop.
                let reply = if let Some(profiles) = startup.profiles.clone() {
                    let (send, committed) = oneshot::channel();
                    tokio::spawn(async move {
                        if let Ok(result) = committed.await {
                            if matches!(result, Ok(true)) {
                                profiles.delete(bot).await;
                            }
                            let _ = reply.send(result);
                        }
                    });
                    send
                } else {
                    reply
                };
                let _ = ctx.runtime.submit(RuntimeCommand::DeleteBot { bot, reply });
            }
            ConversationCommand::Message {
                bot,
                input,
                desktop,
                stream,
                accepted,
            } => {
                let history = if ctx.live.contains(&bot) {
                    History::Live
                } else {
                    History::Restore
                };
                let admission = match ctx.store.accept_message(bot, input, desktop, history).await {
                    Ok(Admission::Accepted {
                        history,
                        message_id,
                        text,
                        card_response,
                        attachments,
                        desktop,
                        execution,
                        ..
                    }) => {
                        ctx.recall.history_changed();
                        let receipt = card_response.as_ref().map(|response| {
                            Receipt::from_card_response(message_id, response.clone())
                        });
                        ctx.runtime
                            .submit(RuntimeCommand::Message(TurnRequest {
                                bot,
                                history: history.map(|history| *history),
                                message_id,
                                text,
                                card_response: card_response.map(Box::new),
                                attachments,
                                desktop,
                                stream,
                                execution,
                                continuation: None,
                            }))
                            .map_err(|_| WriterError::RuntimeUnavailable)
                            .map(|()| {
                                ctx.live.insert(bot);
                                MessageOutcome::Accepted(receipt)
                            })
                    }
                    Ok(Admission::BotNotFound) => Ok(MessageOutcome::BotNotFound),
                    Ok(Admission::AttachmentNotFound) => Ok(MessageOutcome::AttachmentNotFound),
                    Ok(Admission::Unconfigured) => Ok(MessageOutcome::Unconfigured),
                    Ok(Admission::Replay(receipt)) => Ok(MessageOutcome::Accepted(Some(receipt))),
                    Ok(Admission::CardRejected(reason)) => Ok(MessageOutcome::CardRejected(reason)),
                    Err(error) => Err(log_storage_error(error)),
                };
                let _ = accepted.send(admission);
            }
            ConversationCommand::ReceiveWebhook { event, reply } => {
                let history = if ctx.live.contains(&event.registration.bot) {
                    History::Live
                } else {
                    History::Restore
                };
                let result = match ctx.store.admit_scheduled_event(event, history).await {
                    Ok(EventAdmission::Started(run)) => ctx
                        .dispatch_scheduled(run)
                        .map(|()| WebhookOutcome::Accepted),
                    Ok(EventAdmission::Pending) => Ok(WebhookOutcome::Accepted),
                    Ok(EventAdmission::Rejected) => Ok(WebhookOutcome::Rejected),
                    Ok(EventAdmission::ShuttingDown) => Err(WriterError::ShuttingDown),
                    Err(error) if error.is::<WebhookPendingFull>() => {
                        Ok(WebhookOutcome::PendingFull)
                    }
                    Err(error) => Err(log_storage_error(error)),
                };
                let _ = reply.send(result);
            }
            ConversationCommand::Settled(SettledTurn {
                bot,
                turn_id,
                answer,
                reply,
                duties,
                work,
                streams,
                executions,
            }) => {
                let mut command = RuntimeCommand::RecheckWork;
                let terminal = match answer {
                    Ok(answer) => {
                        let authored_turn = !work.started.is_empty();
                        let history_changed = answer.is_some();
                        let saved = ctx
                            .store
                            .commit_turn(bot, turn_id, answer, duties, work)
                            .await;
                        match saved {
                            Ok((record, message_id, committed_duties)) => {
                                let source = reply.zip(message_id);
                                if source.is_some() || committed_duties.is_some() {
                                    command = RuntimeCommand::ReplyCommitted {
                                        bot,
                                        source,
                                        duties: committed_duties,
                                    };
                                }
                                if history_changed {
                                    ctx.recall.history_changed();
                                }
                                if authored_turn && !stopping && !shutdown.requested() {
                                    match ctx.store.claim_autonomous_planning(bot).await {
                                        Ok(Some(planning)) if !shutdown.requested() => {
                                            proposals.spawn(planner.dispatch(planning));
                                        }
                                        Ok(_) => {}
                                        Err(error) => {
                                            log_storage_error(error);
                                        }
                                    }
                                }
                                record.into()
                            }
                            Err(error) => unsaved_turn(turn_id, &error),
                        }
                    }
                    Err(failure) => {
                        tracing::warn!(%bot, %turn_id, ?failure, "Agent Turn did not complete a reply");
                        match ctx.store.fail_work(bot, turn_id, work, failure).await {
                            Ok(record) => record.into(),
                            Err(error) => unsaved_turn(turn_id, &error),
                        }
                    }
                };
                drop(executions);
                for stream in streams {
                    stream.finish(terminal.clone());
                }
                let _ = ctx.runtime.submit(command);
            }
        }
    }
}

fn track_scheduled_root(live: &mut HashSet<Uuid>, run: Option<&Run>) {
    if let Some(Run {
        bot,
        stage: Stage::Action(action),
        ..
    }) = run
        && action.model.is_some()
    {
        live.insert(*bot);
    }
}

fn unsaved_turn(turn_id: Uuid, error: &anyhow::Error) -> StreamEvent {
    crate::logging::failure(
        "turn_result_unsaved",
        "Could not save the Turn result",
        error,
    );
    StreamEvent::json("error", TurnEvent::unsaved(turn_id))
}

fn log_storage_error(error: anyhow::Error) -> WriterError {
    crate::logging::failure("storage_failed", "Storage operation failed", &error);
    WriterError::Storage
}

fn log_writer_unavailable(error: impl Display) -> WriterError {
    tracing::error!(
        error_code = "storage_writer_unavailable",
        %error,
        "Conversation writer unavailable"
    );
    WriterError::Unavailable
}
