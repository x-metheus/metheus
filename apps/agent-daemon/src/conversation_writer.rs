//! Ordered write coordinator bridging HTTP requests, SQLite storage, and the Rig runtime.

use std::collections::HashSet;
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::mpsc as sync;

use axum::response::sse::Event;
use rig_core::conversation::MessageId;
use rig_harness::prelude::{Resource, Wake};
use serde::Serialize;
use tokio::sync::{SemaphorePermit, mpsc, oneshot};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::agent::autonomous_tasks;
use crate::agent::conversation::UserMessageSource;
use crate::agent::execution_permissions::ExecutionScope;
use crate::agent::{AgentCommand, ReplySink, TurnRequest};
use crate::desktop_tools::{DesktopSource, Desktops};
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
    Reply, ReplySegment, Store, SubagentReport, ToolConfirmation, ToolInput, ToolProgress,
    TurnEvent,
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

/// Outcome of confirming a tool, Subagent, or Precheck retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolRetryOutcome {
    Accepted,
    Unconfigured,
    DesktopRequired,
    Unavailable,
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
    #[cfg(test)]
    pub(crate) fn send(&self, command: ConversationCommand) -> bool {
        self.0.send(command).is_ok()
    }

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
        self.request(|reply| ConversationCommand::ManageScheduled {
            bot,
            args,
            source,
            initial,
            reply,
        })
        .await
    }

    pub(crate) async fn delete_scheduled(&self, bot: Uuid, id: Uuid) -> Result<bool, WriterError> {
        self.request(|reply| ConversationCommand::DeleteScheduled { bot, id, reply })
            .await
    }

    pub(crate) async fn toggle_scheduled(
        &self,
        bot: Uuid,
        id: Uuid,
        enabled: bool,
    ) -> Result<bool, WriterError> {
        self.request(|reply| ConversationCommand::ToggleScheduled {
            bot,
            id,
            enabled,
            reply,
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
            ConversationCommand::StartScheduled {
                bot,
                id,
                deadline,
                history,
                reply,
            }
        })
    }

    pub(crate) fn start_scheduled_event(
        &self,
        event: TriggerEvent,
        history: History,
    ) -> Result<Option<Run>, WriterError> {
        self.request_blocking("start_scheduled_event", |reply| {
            ConversationCommand::StartScheduledEvent {
                event,
                history,
                reply,
            }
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
            ConversationCommand::CompletePrecheck {
                id,
                observation,
                history,
                reply,
            }
        })
    }

    pub(crate) fn stop_scheduled_run(&self, bot: Uuid, run: Uuid) -> Result<bool, WriterError> {
        self.request_blocking("stop_scheduled_run", |reply| {
            ConversationCommand::StopScheduledRun { bot, run, reply }
        })
    }

    pub(crate) fn finish_scheduled(
        &self,
        id: Uuid,
        report: ScheduledReport,
    ) -> Result<Option<Published>, WriterError> {
        self.request_blocking("finish_scheduled", |reply| {
            ConversationCommand::FinishScheduled { id, report, reply }
        })
    }

    pub(crate) fn finish_subagent(
        &self,
        bot: Uuid,
        attempt: Option<ToolProgress>,
        report: SubagentReport,
        execution: Option<ExecutionScope>,
        source: Option<Report>,
    ) -> Result<Option<Published>, WriterError> {
        self.request_blocking("finish_subagent", |reply| {
            ConversationCommand::FinishSubagent {
                bot,
                attempt,
                report,
                execution,
                source,
                reply,
            }
        })
    }

    pub(crate) async fn delete_bot(&self, bot: Uuid) -> Result<bool, WriterError> {
        self.request(|reply| ConversationCommand::DeleteBot { bot, reply })
            .await
    }

    pub(crate) fn delete_bot_data(&self, bot: Uuid) -> Result<bool, WriterError> {
        self.request_blocking("delete_bot", |committed| {
            ConversationCommand::DeleteBotData { bot, committed }
        })
    }

    pub(crate) async fn update_settings(
        &self,
        input: SettingsUpdate,
        confirmation: SwitchConfirmation,
    ) -> Result<anyhow::Result<Update>, WriterError> {
        self.request_raw(|reply| ConversationCommand::Settings {
            input,
            confirmation,
            reply,
        })
        .await
    }

    pub(crate) async fn mutate_provider(
        &self,
        mutation: Mutation,
        confirmation: SwitchConfirmation,
    ) -> Result<Result<ProviderStatus, ProviderError>, WriterError> {
        self.request_raw(|reply| ConversationCommand::ProviderSettings {
            mutation,
            confirmation,
            reply,
        })
        .await
    }

    pub(crate) async fn retry_work(&self, source: UserMessageSource) -> Result<Retry, WriterError> {
        self.request(|reply| ConversationCommand::Retry { source, reply })
            .await
    }

    pub(crate) fn started(
        &self,
        bot: Uuid,
        turn: Uuid,
        sources: Vec<UserMessageSource>,
        reports: Vec<Report>,
    ) -> Result<Vec<i64>, WriterError> {
        self.request_blocking("start_turn", |reply| ConversationCommand::Started {
            bot,
            turn,
            sources,
            reports,
            reply,
        })
    }

    pub(crate) fn delegated(&self, source: UserMessageSource, turn: Uuid, report: Report) -> bool {
        self.commit_blocking("commit_delegation", |committed| {
            ConversationCommand::Delegated {
                source,
                turn,
                report,
                committed,
            }
        })
    }

    pub(crate) fn consumed_report(&self, bot: Uuid, report: Report) {
        let _ = self
            .0
            .send(ConversationCommand::ConsumedReport { bot, report });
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

    pub(crate) fn record_tool(&self, bot: Uuid, event: ToolProgress, input: Option<ToolInput>) {
        let _ = self.0.send(ConversationCommand::Tool {
            bot,
            event,
            input,
            committed: None,
        });
    }

    pub(crate) fn record_tool_sync(
        &self,
        bot: Uuid,
        event: ToolProgress,
        input: Option<ToolInput>,
    ) -> bool {
        self.commit_blocking("start_tool", |committed| ConversationCommand::Tool {
            bot,
            event,
            input,
            committed: Some(committed),
        })
    }

    pub(crate) async fn retry_tool(
        &self,
        bot: Uuid,
        call: Uuid,
        caller: Option<Uuid>,
    ) -> Result<ToolRetryOutcome, WriterError> {
        self.request(|reply| ConversationCommand::RetryTool {
            bot,
            call,
            caller,
            reply,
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
        let _ = self.0.send(ConversationCommand::Event {
            bot,
            name,
            data,
            streams,
        });
    }

    pub(crate) fn commit_interim_reply(
        &self,
        bot: Uuid,
        position: ReplySegment,
        entry: MessageId,
        text: String,
    ) -> Result<(ConversationEvent, i64), WriterError> {
        self.request_blocking("commit_interim_reply", |reply| {
            ConversationCommand::CommitInterimReply { bot, position, entry, text, reply }
        })
    }

    pub(crate) fn settle_provisional(&self, bot: Uuid, turn_id: Uuid) {
        let _ = self
            .0
            .send(ConversationCommand::SettleProvisional { bot, turn_id });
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
    Drain,
    ManageScheduled {
        bot: Uuid,
        args: Arguments,
        source: Option<UserMessageSource>,
        initial: Option<InitialSnapshot>,
        reply: oneshot::Sender<Result<serde_json::Value, WriterError>>,
    },
    DeleteScheduled {
        bot: Uuid,
        id: Uuid,
        reply: oneshot::Sender<Result<bool, WriterError>>,
    },
    ToggleScheduled {
        bot: Uuid,
        id: Uuid,
        enabled: bool,
        reply: oneshot::Sender<Result<bool, WriterError>>,
    },
    StartScheduled {
        bot: Uuid,
        id: Uuid,
        deadline: chrono::DateTime<chrono::Utc>,
        history: History,
        reply: sync::SyncSender<Result<Option<Run>, WriterError>>,
    },
    StartScheduledEvent {
        event: TriggerEvent,
        history: History,
        reply: sync::SyncSender<Result<Option<Run>, WriterError>>,
    },
    ReceiveWebhook {
        event: TriggerEvent,
        reply: oneshot::Sender<Result<WebhookOutcome, WriterError>>,
    },
    CompletePrecheck {
        id: Uuid,
        observation: Observation,
        history: History,
        reply: sync::SyncSender<Result<Option<Run>, WriterError>>,
    },
    StopScheduledRun {
        bot: Uuid,
        run: Uuid,
        reply: sync::SyncSender<Result<bool, WriterError>>,
    },
    FinishScheduled {
        id: Uuid,
        report: ScheduledReport,
        reply: sync::SyncSender<Result<Option<Published>, WriterError>>,
    },
    FinishSubagent {
        bot: Uuid,
        attempt: Option<ToolProgress>,
        report: SubagentReport,
        execution: Option<ExecutionScope>,
        source: Option<Report>,
        reply: sync::SyncSender<Result<Option<Published>, WriterError>>,
    },
    DeleteBot {
        bot: Uuid,
        reply: oneshot::Sender<Result<bool, WriterError>>,
    },
    DeleteBotData {
        bot: Uuid,
        committed: sync::SyncSender<Result<bool, WriterError>>,
    },
    Settings {
        input: SettingsUpdate,
        confirmation: SwitchConfirmation,
        reply: oneshot::Sender<anyhow::Result<Update>>,
    },
    ProviderSettings {
        mutation: Mutation,
        confirmation: SwitchConfirmation,
        reply: oneshot::Sender<Result<ProviderStatus, ProviderError>>,
    },
    Retry {
        source: UserMessageSource,
        reply: oneshot::Sender<Result<Retry, WriterError>>,
    },
    Started {
        bot: Uuid,
        turn: Uuid,
        sources: Vec<UserMessageSource>,
        reports: Vec<Report>,
        reply: sync::SyncSender<Result<Vec<i64>, WriterError>>,
    },
    Delegated {
        source: UserMessageSource,
        turn: Uuid,
        report: Report,
        committed: sync::SyncSender<bool>,
    },
    ConsumedReport {
        bot: Uuid,
        report: Report,
    },
    Message {
        bot: Uuid,
        input: MessageInput,
        desktop: Option<DesktopSource>,
        stream: Option<ReplySink>,
        accepted: oneshot::Sender<Result<MessageOutcome, WriterError>>,
    },
    Tool {
        bot: Uuid,
        event: ToolProgress,
        input: Option<ToolInput>,
        committed: Option<sync::SyncSender<bool>>,
    },
    RetryTool {
        bot: Uuid,
        call: Uuid,
        caller: Option<Uuid>,
        reply: oneshot::Sender<Result<ToolRetryOutcome, WriterError>>,
    },
    Event {
        bot: Uuid,
        name: &'static str,
        data: serde_json::Value,
        streams: Vec<ReplySink>,
    },
    CommitInterimReply {
        bot: Uuid,
        position: ReplySegment,
        entry: MessageId,
        text: String,
        reply: sync::SyncSender<Result<(ConversationEvent, i64), WriterError>>,
    },
    SettleProvisional {
        bot: Uuid,
        turn_id: Uuid,
    },
    Settled(SettledTurn),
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
    desktops: Desktops,
    startup: ConversationStartup,
) {
    let watches = Watches::new(startup.workspace, turns.clone(), wake.clone());
    let mut live = HashSet::new();
    recall.history_changed();
    let queued = match store.recovery_queue().await {
        Ok(queued) => queued,
        Err(error) => {
            log_storage_error(error);
            return;
        }
    };
    for source in queued {
        live.insert(source.bot);
        if turns.send(AgentCommand::Recover(source)).is_err() {
            return;
        }
    }
    match store.scheduled_plans(None).await {
        Ok(plans) => {
            for plan in plans {
                watches.set(plan.id, plan.registration(), None);
                if turns.send(AgentCommand::arm_scheduled(plan)).is_err() {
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
        if dispatch_scheduled(&turns, &wake, &mut live, run).is_err() {
            return;
        }
    }
    wake.wake();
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
                    match store.create_autonomous_task(bot, revision, args).await {
                        Ok(Some(change)) => { let _ = send_schedule_change(&turns, &wake, &watches, change, None); }
                        Ok(None) => {}
                        Err(error) => { log_storage_error(error); }
                    }
                }
                continue;
            }
        };
        let Some(command) = command else { break };
        match command {
            ConversationCommand::Drain => {
                commands.close();
                proposals.abort_all();
            }
            ConversationCommand::ManageScheduled {
                bot,
                args,
                source,
                initial,
                reply,
            } => {
                let result = store
                    .manage_scheduled(bot, args, source)
                    .await
                    .map_err(log_storage_error)
                    .and_then(|(value, change)| {
                        if let Some(change) = change {
                            send_schedule_change(&turns, &wake, &watches, change, initial)?;
                        }
                        Ok(value)
                    });
                let _ = reply.send(result);
            }
            ConversationCommand::DeleteScheduled { bot, id, reply } => {
                let result = store
                    .delete_scheduled(bot, id)
                    .await
                    .map_err(log_storage_error)
                    .and_then(|change| {
                        let Some(change) = change else {
                            return Ok(false);
                        };
                        send_schedule_change(&turns, &wake, &watches, change, None)?;
                        Ok(true)
                    });
                let _ = reply.send(result);
            }
            ConversationCommand::ToggleScheduled {
                bot,
                id,
                enabled,
                reply,
            } => {
                let result = store
                    .toggle_scheduled(bot, id, enabled)
                    .await
                    .map_err(log_storage_error)
                    .and_then(|result| {
                        let Some((_, change)) = result else {
                            return Ok(false);
                        };
                        if let Some(change) = change {
                            send_schedule_change(&turns, &wake, &watches, change, None)?;
                        }
                        Ok(true)
                    });
                let _ = reply.send(result);
            }
            ConversationCommand::StartScheduled {
                bot,
                id,
                deadline,
                history,
                reply,
            } => {
                let run = store
                    .start_scheduled(bot, id, deadline, history)
                    .await
                    .map_err(log_storage_error)
                    .and_then(|trigger| {
                        if trigger.next.is_some() {
                            // Hand off in writer order so a pending edit cannot replace this alarm
                            // with the occurrence we just consumed.
                            turns
                                .send(AgentCommand::ArmScheduled {
                                    task: id,
                                    bot,
                                    deadline: trigger.next,
                                })
                                .map_err(|_| WriterError::RuntimeUnavailable)?;
                            wake.wake();
                        }
                        Ok(trigger.run)
                    });
                track_scheduled_root(&mut live, run.as_ref().ok().and_then(Option::as_ref));
                let _ = reply.send(run);
            }
            ConversationCommand::StartScheduledEvent {
                event,
                history,
                reply,
            } => {
                let run = store
                    .start_scheduled_event(event, history)
                    .await
                    .map_err(log_storage_error);
                track_scheduled_root(&mut live, run.as_ref().ok().and_then(Option::as_ref));
                let _ = reply.send(run);
            }
            ConversationCommand::ReceiveWebhook { event, reply } => {
                let history = if live.contains(&event.registration.bot) {
                    History::Live
                } else {
                    History::Restore
                };
                let result = match store.admit_scheduled_event(event, history).await {
                    Ok(EventAdmission::Started(run)) => {
                        dispatch_scheduled(&turns, &wake, &mut live, run)
                            .map(|()| WebhookOutcome::Accepted)
                    }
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
            ConversationCommand::CompletePrecheck {
                id,
                observation,
                history,
                reply,
            } => {
                let run = store
                    .complete_precheck(id, observation, history)
                    .await
                    .map_err(log_storage_error)
                    .and_then(|completed| {
                        let Some(completed) = completed else {
                            return Ok(None);
                        };
                        dispatch_release(&turns, &wake, &watches, &mut live, completed.release)?;
                        Ok(completed.action)
                    });
                track_scheduled_root(&mut live, run.as_ref().ok().and_then(Option::as_ref));
                let _ = reply.send(run);
            }
            ConversationCommand::StopScheduledRun { bot, run, reply } => {
                let result = store
                    .stop_scheduled_run(bot, run)
                    .await
                    .map_err(log_storage_error)
                    .and_then(|stopped| {
                        let Some(release) = stopped else {
                            return Ok(false);
                        };
                        dispatch_release(&turns, &wake, &watches, &mut live, release)?;
                        Ok(true)
                    });
                let _ = reply.send(result);
            }
            ConversationCommand::FinishScheduled { id, report, reply } => {
                let message = store
                    .finish_scheduled(id, report)
                    .await
                    .map_err(log_storage_error)
                    .and_then(|finished| {
                        let Some(finished) = finished else {
                            return Ok(None);
                        };
                        if finished.published.is_some() {
                            recall.history_changed();
                        }
                        dispatch_release(&turns, &wake, &watches, &mut live, finished.release)?;
                        Ok(finished.published)
                    });
                let _ = reply.send(message);
            }
            ConversationCommand::FinishSubagent {
                bot,
                attempt,
                report,
                execution,
                source,
                reply,
            } => {
                let message = store
                    .finish_subagent(bot, attempt, report, execution, source)
                    .await
                    .map_err(log_storage_error);
                if matches!(message, Ok(Some(_))) {
                    recall.history_changed();
                }
                let _ = reply.send(message);
            }
            ConversationCommand::DeleteBot { bot, reply } => {
                match turns.send(AgentCommand::DeleteBot { bot, reply }) {
                    Ok(()) => wake.wake(),
                    Err(mpsc::error::SendError(AgentCommand::DeleteBot { reply, .. })) => {
                        let _ = reply.send(Err(WriterError::RuntimeUnavailable));
                    }
                    Err(_) => unreachable!("only a DeleteBot command was sent"),
                }
            }
            ConversationCommand::DeleteBotData { bot, committed } => {
                let result = store.delete_bot(bot).await.map_err(log_storage_error);
                if matches!(result, Ok(true)) {
                    live.remove(&bot);
                    watches.discard_bot(bot);
                }
                let _ = committed.send(result);
            }
            ConversationCommand::Settings {
                input,
                confirmation,
                reply,
            } => {
                let update = store.update_settings(input, confirmation).await;
                if matches!(update, Ok(Update::Saved(_))) {
                    wake.wake();
                }
                let _ = reply.send(update);
            }
            ConversationCommand::ProviderSettings {
                mutation,
                confirmation,
                reply,
            } => {
                let update = store.mutate_provider(mutation, confirmation).await;
                if update.is_ok() {
                    wake.wake();
                }
                let _ = reply.send(update);
            }
            ConversationCommand::Retry { source, reply } => {
                let result = match store.retry(source).await {
                    Ok(Retry::Queued) => turns
                        .send(AgentCommand::Recover(source))
                        .map_err(|_| WriterError::RuntimeUnavailable)
                        .map(|()| {
                            live.insert(source.bot);
                            wake.wake();
                            Retry::Queued
                        }),
                    Ok(other) => Ok(other),
                    Err(error) => Err(log_storage_error(error)),
                };
                let _ = reply.send(result);
            }
            ConversationCommand::Started { bot, turn, sources, reports, reply } => {
                let result = store.start_work(bot, turn, sources, reports).await.map_err(log_storage_error);
                let _ = reply.send(result);
            }
            ConversationCommand::Delegated {
                source,
                turn,
                report,
                committed,
            } => {
                let result = store
                    .add_delegation(source, turn, report)
                    .await
                    .map_err(log_storage_error);
                let _ = committed.send(result.is_ok());
            }
            ConversationCommand::ConsumedReport { bot, report } => {
                let _ = store
                    .consume_report(bot, report)
                    .await
                    .map_err(log_storage_error);
            }
            ConversationCommand::Message {
                bot,
                input,
                desktop,
                stream,
                accepted,
            } => {
                let history = if live.contains(&bot) {
                    History::Live
                } else {
                    History::Restore
                };
                let admission = match store.accept_message(bot, input, desktop, history).await {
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
                        recall.history_changed();
                        let receipt = card_response.as_ref().map(|response| {
                            Message::from_card_response(message_id, response.clone())
                        });
                        turns
                            .send(AgentCommand::Message(TurnRequest {
                                bot,
                                history: history.map(|history| *history),
                                message_id,
                                text,
                                card_response: card_response.map(Box::new),
                                attachments,
                                desktop,
                                model,
                                stream,
                                execution,
                                continuation: None,
                            }))
                            .map_err(|_| WriterError::RuntimeUnavailable)
                            .map(|()| {
                                live.insert(bot);
                                wake.wake();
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
            ConversationCommand::Tool {
                bot,
                event,
                input,
                committed,
            } => {
                let stored = store
                    .record_tool(bot, event, input)
                    .await
                    .map_err(log_storage_error);
                if let Some(committed) = committed {
                    let _ = committed.send(matches!(stored, Ok(true)));
                }
            }
            ConversationCommand::RetryTool {
                bot,
                call,
                caller,
                reply,
            } => {
                let history = if live.contains(&bot) {
                    History::Live
                } else {
                    History::Restore
                };
                let result = match store
                    .confirm_tool_retry(bot, call, caller, desktops.clone(), history)
                    .await
                {
                    Ok(ToolConfirmation::Accepted(retry)) => {
                        let capture = retry.capture_turn.is_some();
                        turns
                            .send(AgentCommand::RetryTool(retry))
                            .map_err(|_| WriterError::RuntimeUnavailable)
                            .map(|()| {
                                if capture {
                                    live.insert(bot);
                                }
                                wake.wake();
                                ToolRetryOutcome::Accepted
                            })
                    }
                    Ok(ToolConfirmation::Subagent(retry)) => turns
                        .send(AgentCommand::RetrySubagent(retry))
                        .map_err(|_| WriterError::RuntimeUnavailable)
                        .map(|()| {
                            live.insert(bot);
                            wake.wake();
                            ToolRetryOutcome::Accepted
                        }),
                    Ok(ToolConfirmation::Precheck(run)) => {
                        dispatch_scheduled(&turns, &wake, &mut live, run)
                            .map(|()| ToolRetryOutcome::Accepted)
                    }
                    Ok(ToolConfirmation::Unconfigured) => Ok(ToolRetryOutcome::Unconfigured),
                    Ok(ToolConfirmation::DesktopRequired) => Ok(ToolRetryOutcome::DesktopRequired),
                    Ok(ToolConfirmation::Unavailable) => Ok(ToolRetryOutcome::Unavailable),
                    Err(error) => Err(log_storage_error(error)),
                };
                let _ = reply.send(result);
            }
            ConversationCommand::Event {
                bot,
                name,
                data,
                streams,
            } => {
                let record = match store.record_event(bot, name, data).await {
                    Ok(record) => record,
                    Err(error) => {
                        log_storage_error(error);
                        continue;
                    }
                };
                let event = record.sse();
                for stream in streams {
                    stream.send(event.clone());
                }
            }
            ConversationCommand::CommitInterimReply { bot, position, entry, text, reply } => {
                let result = store
                    .commit_interim_reply(bot, position, entry, text)
                    .await
                    .map_err(log_storage_error);
                if result.is_ok() {
                    recall.history_changed();
                }
                let _ = reply.send(result);
            }
            ConversationCommand::SettleProvisional { bot, turn_id } => {
                let _ = store
                    .settle_provisional(bot, turn_id)
                    .await
                    .map_err(log_storage_error);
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
                            Some(answer) => store
                                .commit_reply(bot, turn_id, answer, duties, work)
                                .await
                                .map(|(record, id)| (record, Some(id))),
                            None => store
                                .settle_reply_without_message(bot, turn_id, duties, work)
                                .await
                                .map(|record| (record, None)),
                        };
                        match saved {
                            Ok((record, message_id)) => {
                                let source = reply.zip(message_id);
                                if source.is_some() || prompt.is_some() {
                                    let _ = turns.send(AgentCommand::ReplyCommitted { bot, source, prompt });
                                }
                                if message_id.is_some() {
                                    recall.history_changed();
                                }
                                if authored_turn && !shutdown.requested() {
                                    match store.claim_autonomous_planning(bot).await {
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
                        match store.fail_work(bot, turn_id, work, failure).await {
                            Ok(record) => record.sse(),
                            Err(error) => unsaved_turn(turn_id, &error),
                        }
                    }
                };
                drop(executions);
                for stream in streams {
                    stream.finish(terminal.clone());
                }
                wake.wake();
            }
        }
    }
}

fn send_schedule_change(
    turns: &mpsc::UnboundedSender<AgentCommand>,
    wake: &Wake,
    watches: &Watches,
    change: Change,
    initial: Option<InitialSnapshot>,
) -> Result<(), WriterError> {
    let command = match change {
        Change::Arm(plan) => {
            watches.set(plan.id, plan.registration(), initial);
            AgentCommand::arm_scheduled(*plan)
        }
        Change::Disarm { task, run } => {
            watches.set(task, None, None);
            AgentCommand::DisarmScheduled { task, run }
        }
    };
    turns
        .send(command)
        .map_err(|_| WriterError::RuntimeUnavailable)?;
    wake.wake();
    Ok(())
}

fn dispatch_scheduled(
    turns: &mpsc::UnboundedSender<AgentCommand>,
    wake: &Wake,
    live: &mut HashSet<Uuid>,
    run: Run,
) -> Result<(), WriterError> {
    track_scheduled_root(live, Some(&run));
    turns
        .send(AgentCommand::RunScheduled(Box::new(run)))
        .map_err(|_| WriterError::RuntimeUnavailable)?;
    wake.wake();
    Ok(())
}

fn dispatch_release(
    turns: &mpsc::UnboundedSender<AgentCommand>,
    wake: &Wake,
    watches: &Watches,
    live: &mut HashSet<Uuid>,
    release: Release,
) -> Result<(), WriterError> {
    if let Some(change) = release.change {
        send_schedule_change(turns, wake, watches, change, None)?;
    }
    if let Some(run) = release.run {
        dispatch_scheduled(turns, wake, live, run)?;
    }
    Ok(())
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
        code = "storage_writer_unavailable",
        %error,
        "Conversation writer unavailable"
    );
    WriterError::Unavailable
}
