//! Ordered write coordinator bridging HTTP requests, SQLite storage, and the Rig runtime.

use std::collections::HashSet;
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::mpsc as sync;

use axum::response::sse::Event;
use futures::future::BoxFuture;
use rig_core::conversation::MessageId;
use rig_harness::prelude::{Resource, Wake};
use serde::Serialize;
use tokio::sync::{SemaphorePermit, mpsc, oneshot};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::agent::autonomous_tasks;
use crate::agent::conversation::UserMessageSource;
use crate::agent::{AgentCommand, ReplySink, TurnRequest};
use crate::desktop_tools::DesktopSource;
use crate::duties;
use crate::file_changes::{InitialSnapshot, Watches};
use crate::logging::agent_wait;
use crate::precheck::Observation;
use crate::recall::Recall;
use crate::settings::providers::{Error as ProviderError, Mutation, Status as ProviderStatus};
use crate::settings::{SettingsUpdate, SwitchConfirmation, Update};
use crate::store::scheduled_tasks::{
    Arguments, Change, EventAdmission, Published, Release, Report as ScheduledReport, Run, Stage,
    WebhookPendingFull, events::Event as TriggerEvent,
};
use crate::store::work::{Report, Retry, Settlement, TurnFailure};
use crate::store::{
    ActiveExecution, Admission, CardRejection, ConversationEvent, History, Message, MessageInput,
    Reply, ReplySegment, Store, TurnEvent,
};

/// Domain failure returned by [`ConversationWriter`] across its seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriterError {
    Unavailable,
    RuntimeUnavailable,
    ShuttingDown,
    Storage,
}

/// Outcome of admitting an incoming Scheduled Task webhook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WebhookOutcome {
    Accepted,
    Rejected,
    PendingFull,
}

/// Outcome of admitting a user message or Card Response into a Conversation.
pub(crate) enum MessageOutcome {
    Accepted(Option<Message>),
    BotNotFound,
    AttachmentNotFound,
    Unconfigured,
    CardRejected(CardRejection),
}

/// Outcome of a finished Agent Turn ready to be persisted and broadcast.
pub(crate) struct SettledTurn {
    pub(crate) bot: Uuid,
    pub(crate) turn_id: Uuid,
    pub(crate) answer: Result<Option<Reply>, TurnFailure>,
    pub(crate) reply: Option<MessageId>,
    pub(crate) duties: Option<duties::Update>,
    pub(crate) work: Settlement,
    pub(crate) streams: Vec<ReplySink>,
    pub(crate) executions: Vec<ActiveExecution>,
}

/// Shared handle for submitting ordered writes to the Conversation coordinator.
#[derive(Clone, Resource)]
pub(crate) struct ConversationWriter(mpsc::UnboundedSender<ConversationCommand>);

/// Creates a connected writer handle and command receiver.
pub(crate) fn channel() -> (
    ConversationWriter,
    mpsc::UnboundedReceiver<ConversationCommand>,
) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (ConversationWriter(sender), receiver)
}

impl ConversationWriter {
    pub(crate) fn drain(&self) {
        let _ = self.0.send(ConversationCommand::Drain);
    }

    pub(crate) async fn manage_scheduled(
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

    pub(crate) async fn delete_scheduled(&self, bot: Uuid, id: Uuid) -> Result<bool, WriterError> {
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

    pub(crate) async fn toggle_scheduled(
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

    pub(crate) fn start_scheduled(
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
                                ctx.turns
                                    .send(AgentCommand::ArmScheduled {
                                        task: id,
                                        bot,
                                        deadline: trigger.next,
                                    })
                                    .map_err(|_| WriterError::RuntimeUnavailable)?;
                                ctx.wake.wake();
                            }
                            Ok(trigger.run)
                        });
                    track_scheduled_root(&mut ctx.live, run.as_ref().ok().and_then(Option::as_ref));
                    let _ = reply.send(run);
                })
            })
        })
    }

    pub(crate) fn start_scheduled_event(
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

    pub(crate) async fn receive_webhook(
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

    pub(crate) fn complete_precheck(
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

    pub(crate) fn stop_scheduled_run(&self, bot: Uuid, run: Uuid) -> Result<bool, WriterError> {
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

    pub(crate) fn finish_scheduled(
        &self,
        id: Uuid,
        report: ScheduledReport,
    ) -> Result<Option<Published>, WriterError> {
        self.request_blocking("finish_scheduled", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let message = ctx
                        .store
                        .finish_scheduled(id, report)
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

    pub(crate) fn commit_subagent_report(
        &self,
        bot: Uuid,
        answer: Reply,
        source: Report,
    ) -> Result<Published, WriterError> {
        self.request_blocking("commit_subagent_report", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let message = ctx
                        .store
                        .commit_subagent_report(bot, answer, source)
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

    pub(crate) async fn delete_bot(&self, bot: Uuid) -> Result<bool, WriterError> {
        self.request(|reply| ConversationCommand::DeleteBot { bot, reply })
            .await
    }

    pub(crate) fn delete_bot_data(&self, bot: Uuid) -> Result<bool, WriterError> {
        self.request_blocking("delete_bot", |committed| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx.store.delete_bot(bot).await.map_err(log_storage_error);
                    if matches!(result, Ok(true)) {
                        ctx.live.remove(&bot);
                        ctx.watches.discard_bot(bot);
                    }
                    let _ = committed.send(result);
                })
            })
        })
    }

    pub(crate) async fn update_settings(
        &self,
        input: SettingsUpdate,
        confirmation: SwitchConfirmation,
    ) -> Result<anyhow::Result<Update>, WriterError> {
        self.request_raw(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let update = ctx.store.update_settings(input, confirmation).await;
                    if matches!(update, Ok(Update::Saved(_))) {
                        ctx.wake.wake();
                    }
                    let _ = reply.send(update);
                })
            })
        })
        .await
    }

    pub(crate) async fn mutate_provider(
        &self,
        mutation: Mutation,
        confirmation: SwitchConfirmation,
    ) -> Result<Result<ProviderStatus, ProviderError>, WriterError> {
        self.request_raw(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let update = ctx.store.mutate_provider(mutation, confirmation).await;
                    if update.is_ok() {
                        ctx.wake.wake();
                    }
                    let _ = reply.send(update);
                })
            })
        })
        .await
    }

    pub(crate) async fn retry_work(&self, source: UserMessageSource) -> Result<Retry, WriterError> {
        self.request(|reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = match ctx.store.retry(source).await {
                        Ok(Retry::Queued) => ctx
                            .turns
                            .send(AgentCommand::Recover(source))
                            .map_err(|_| WriterError::RuntimeUnavailable)
                            .map(|()| {
                                ctx.live.insert(source.bot);
                                ctx.wake.wake();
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

    pub(crate) fn started(
        &self,
        bot: Uuid,
        turn: Uuid,
        sources: Vec<UserMessageSource>,
        reports: Vec<Report>,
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

    pub(crate) fn delegated(&self, source: UserMessageSource, turn: Uuid, report: Report) -> bool {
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

    pub(crate) fn consumed_report(&self, bot: Uuid, report: Report) {
        let _ = self.0.send(ConversationCommand::run(move |ctx| {
            Box::pin(async move {
                let _ = ctx
                    .store
                    .consume_report(bot, report)
                    .await
                    .map_err(log_storage_error);
            })
        }));
    }

    pub(crate) async fn admit_message(
        &self,
        bot: Uuid,
        input: MessageInput,
        desktop: Option<DesktopSource>,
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

    pub(crate) fn record_event(
        &self,
        bot: Uuid,
        name: &'static str,
        data: serde_json::Value,
        streams: Vec<ReplySink>,
    ) {
        let _ = self.0.send(ConversationCommand::run(move |ctx| {
            Box::pin(async move {
                let record = match ctx.store.record_event(bot, name, data).await {
                    Ok(record) => record,
                    Err(error) => {
                        log_storage_error(error);
                        return;
                    }
                };
                let event = record.sse();
                for stream in streams {
                    stream.send(event.clone());
                }
            })
        }));
    }

    pub(crate) fn commit_interim_reply(
        &self,
        bot: Uuid,
        position: ReplySegment,
        entry: MessageId,
        text: String,
    ) -> Result<(ConversationEvent, i64), WriterError> {
        self.request_blocking("commit_interim_reply", |reply| {
            ConversationCommand::run(move |ctx| {
                Box::pin(async move {
                    let result = ctx
                        .store
                        .commit_interim_reply(bot, position, entry, text)
                        .await
                        .map_err(log_storage_error);
                    if result.is_ok() {
                        ctx.recall.history_changed();
                    }
                    let _ = reply.send(result);
                })
            })
        })
    }

    pub(crate) fn settle_provisional(&self, bot: Uuid, turn_id: Uuid) {
        let _ = self.0.send(ConversationCommand::run(move |ctx| {
            Box::pin(async move {
                let _ = ctx
                    .store
                    .settle_provisional(bot, turn_id)
                    .await
                    .map_err(log_storage_error);
            })
        }));
    }

    pub(crate) fn settled(&self, turn: SettledTurn) {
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

pub(crate) enum ConversationCommand {
    Run(WriterOperation),
    Drain,
    DeleteBot {
        bot: Uuid,
        reply: oneshot::Sender<Result<bool, WriterError>>,
    },
    Message {
        bot: Uuid,
        input: MessageInput,
        desktop: Option<DesktopSource>,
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
pub(crate) struct WriterCtx<'store> {
    store: &'store Store,
    turns: mpsc::UnboundedSender<AgentCommand>,
    wake: Wake,
    live: HashSet<Uuid>,
    watches: Watches,
    recall: Recall,
}

impl WriterCtx<'_> {
    fn send_schedule_change(
        &self,
        change: Change,
        initial: Option<InitialSnapshot>,
    ) -> Result<(), WriterError> {
        let command = match change {
            Change::Arm(plan) => {
                self.watches.set(plan.id, plan.registration(), initial);
                AgentCommand::arm_scheduled(*plan)
            }
            Change::Disarm { task, run } => {
                self.watches.set(task, None, None);
                AgentCommand::DisarmScheduled { task, run }
            }
        };
        self.turns
            .send(command)
            .map_err(|_| WriterError::RuntimeUnavailable)?;
        self.wake.wake();
        Ok(())
    }

    fn dispatch_scheduled(&mut self, run: Run) -> Result<(), WriterError> {
        track_scheduled_root(&mut self.live, Some(&run));
        self.turns
            .send(AgentCommand::RunScheduled(Box::new(run)))
            .map_err(|_| WriterError::RuntimeUnavailable)?;
        self.wake.wake();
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
pub(crate) struct ConversationStartup {
    pub(crate) workspace: Option<PathBuf>,
    pub(crate) runs: Vec<Run>,
}

pub(crate) async fn run(
    store: Store,
    turns: mpsc::UnboundedSender<AgentCommand>,
    wake: Wake,
    mut commands: mpsc::UnboundedReceiver<ConversationCommand>,
    recall: Recall,
    startup: ConversationStartup,
) {
    let watches = Watches::new(startup.workspace, turns.clone(), wake.clone());
    let mut ctx = WriterCtx {
        store: &store,
        turns,
        wake,
        live: HashSet::new(),
        watches,
        recall,
    };
    ctx.recall.history_changed();
    let queued = match ctx.store.recovery_queue().await {
        Ok(queued) => queued,
        Err(error) => {
            log_storage_error(error);
            return;
        }
    };
    for source in queued {
        ctx.live.insert(source.bot);
        if ctx.turns.send(AgentCommand::Recover(source)).is_err() {
            return;
        }
    }
    match ctx.store.scheduled_plans(None).await {
        Ok(plans) => {
            for plan in plans {
                ctx.watches.set(plan.id, plan.registration(), None);
                if ctx.turns.send(AgentCommand::arm_scheduled(plan)).is_err() {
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
    ctx.wake.wake();
    let mut proposals = JoinSet::<Option<(Uuid, i64, Arguments)>>::new();
    let shutdown = store.shutdown();
    let mut stopping = false;
    // Keep SQLite admission and reply commits in order with their runtime handoff.
    loop {
        let command = tokio::select! {
            command = commands.recv() => command,
            _ = shutdown.wait_for_work_cancellation(), if !stopping => {
                stopping = true;
                proposals.abort_all();
                continue;
            }
            proposal = proposals.join_next(), if !proposals.is_empty() => {
                if let Some(Ok(Some((bot, revision, args)))) = proposal
                    && !shutdown.requested()
                {
                    match ctx.store.create_autonomous_task(bot, revision, args).await {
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
                proposals.abort_all();
            }
            ConversationCommand::DeleteBot { bot, reply } => {
                // Rig owns the reply and calls back into this actor to delete the Bot data.
                match ctx.turns.send(AgentCommand::DeleteBot { bot, reply }) {
                    Ok(()) => ctx.wake.wake(),
                    Err(mpsc::error::SendError(AgentCommand::DeleteBot { reply, .. })) => {
                        let _ = reply.send(Err(WriterError::RuntimeUnavailable));
                    }
                    Err(_) => unreachable!("only a DeleteBot command was sent"),
                }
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
                        model,
                        execution,
                    }) => {
                        ctx.recall.history_changed();
                        let receipt = card_response.as_ref().map(|response| {
                            Message::from_card_response(message_id, response.clone())
                        });
                        ctx.turns
                            .send(AgentCommand::Message(TurnRequest {
                                bot,
                                history: history.map(|history| *history),
                                message_id,
                                text,
                                card_response: card_response.map(Box::new),
                                attachments,
                                desktop,
                                model_snapshot: model,
                                stream,
                                execution,
                                continuation: None,
                            }))
                            .map_err(|_| WriterError::RuntimeUnavailable)
                            .map(|()| {
                                ctx.live.insert(bot);
                                ctx.wake.wake();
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
                let terminal = match answer {
                    Ok(answer) => {
                        let prompt = duties
                            .as_ref()
                            .map(|update| duties::system_prompt(Some(&update.duties)));
                        let authored_turn = !work.started.is_empty();
                        let saved = match answer {
                            Some(answer) => ctx
                                .store
                                .commit_reply(bot, turn_id, answer, duties, work)
                                .await
                                .map(|(record, id)| (record, Some(id))),
                            None => ctx
                                .store
                                .settle_reply_without_message(bot, turn_id, duties, work)
                                .await
                                .map(|record| (record, None)),
                        };
                        match saved {
                            Ok((record, message_id)) => {
                                let source = reply.zip(message_id);
                                if source.is_some() || prompt.is_some() {
                                    let _ = ctx.turns.send(AgentCommand::ReplyCommitted {
                                        bot,
                                        source,
                                        prompt,
                                    });
                                }
                                if message_id.is_some() {
                                    ctx.recall.history_changed();
                                }
                                if authored_turn && !shutdown.requested() {
                                    match ctx.store.claim_autonomous_planning(bot).await {
                                        Ok(Some(planning)) => {
                                            let revision = planning.revision;
                                            let store = store.clone();
                                            proposals.spawn(async move {
                                                match autonomous_tasks::propose(&store, planning).await {
                                                    Ok(proposal) => proposal.map(|args| (bot, revision, args)),
                                                    Err(_) => {
                                                        tracing::warn!(%bot, "Could not propose a Scheduled Task from saved duties");
                                                        None
                                                    }
                                                }
                                            });
                                        }
                                        Ok(None) => {}
                                        Err(error) => {
                                            log_storage_error(error);
                                        }
                                    }
                                }
                                record.sse()
                            }
                            Err(error) => unsaved_turn(turn_id, &error),
                        }
                    }
                    Err(failure) => {
                        tracing::warn!(%bot, %turn_id, ?failure, "Agent Turn did not complete a reply");
                        match ctx.store.fail_work(bot, turn_id, work, failure).await {
                            Ok(record) => record.sse(),
                            Err(error) => unsaved_turn(turn_id, &error),
                        }
                    }
                };
                drop(executions);
                for stream in streams {
                    stream.finish(terminal.clone());
                }
                ctx.wake.wake();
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

fn unsaved_turn(turn_id: Uuid, error: &anyhow::Error) -> Event {
    crate::logging::failure(
        "turn_result_unsaved",
        "Could not save the Turn result",
        error,
    );
    event("error", TurnEvent::unsaved(turn_id))
}

pub(crate) fn event(name: &'static str, value: impl Serialize) -> Event {
    Event::default()
        .event(name)
        .json_data(value)
        .expect("serialize reply event")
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
