mod approvals;
mod credential_requests;
mod desktop;
mod events;
mod mcp;
mod pairing;
mod providers;
mod scheduled_tasks;
#[cfg(test)]
mod tests;
mod vault;
mod web_search;
mod webhooks;

use std::borrow::Cow;
use std::collections::HashSet;
use std::convert::Infallible;
use std::num::NonZeroUsize;
use std::path::PathBuf;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::middleware;
use axum::response::sse::Event;
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use metheus_protocol::{Problem as DaemonProblem, ProblemBody};
use rig_core::conversation::MessageId;
use rig_harness::prelude::Wake;
use ring::digest::Digest;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::agent::autonomous_tasks;
use crate::agent::conversation::UserMessageSource;
use crate::agent::execution_permissions::ExecutionScope;
use crate::agent::{AgentCommand, ReplySink, TurnRequest};
use crate::attachments::{Input as AttachmentInput, MAX_ATTACHMENTS};
use crate::desktop_tools::{DesktopSource, Desktops};
use crate::duties;
use crate::file_changes::{InitialSnapshot, Watches};
use crate::precheck::Observation;
use crate::recall::{Availability, Recall};
use crate::settings::providers::{Error as ProviderError, Mutation, Status as ProviderStatus};
use crate::settings::{SettingsStatus, SettingsUpdate, SwitchConfirmation, Update};
use crate::store::scheduled_tasks::{
    Arguments, Change, EventAdmission, Published, Release, Report as ScheduledReport, Run, Stage,
    WebhookPendingFull, events::Event as TriggerEvent,
};
use crate::store::work::{Report, Retry, Settlement};
use crate::store::{
    Admission, Bot, BotUpdate, CardRejection, CardSubmission, ConversationSnapshot,
    ConversationTimelinePage, History, Message, MessageInput, Reply, Store, SubagentFailure,
    ToolConfirmation, ToolInput, ToolProgress, TurnEvent,
};

use pairing::{Access, PairedDevice, Pairing};

#[derive(Clone)]
struct Daemon {
    store: Store,
    conversations: mpsc::UnboundedSender<ConversationCommand>,
    recall: Recall,
    desktops: Desktops,
    pairing: Pairing,
    webhook_signer: webhooks::Signer,
}

pub(crate) fn router(
    store: Store,
    conversations: mpsc::UnboundedSender<ConversationCommand>,
    settings_token: Digest,
    instance_id: Uuid,
    recall: Recall,
    desktops: Desktops,
) -> Router {
    let pairing = Pairing::new(store.clone(), settings_token, instance_id);
    let conversations_router = Router::new()
        .route("/bots", get(list_bots).post(create_bot))
        .route(
            "/bots/{bot}",
            get(read_bot).patch(update_bot).delete(delete_bot),
        )
        .route("/bots/{bot}/timeline", get(read_timeline))
        .route("/bots/{bot}/messages", post(send_message))
        .route("/bots/{bot}/card-responses", post(respond_to_card))
        .route("/bots/{bot}/work/{message}/retry", post(retry_work))
        .route("/bots/{bot}/tools/{call}/retry", post(retry_tool))
        .route("/bots/{bot}/approvals/{id}", post(approvals::respond))
        .route("/bots/{bot}/events", get(events::read))
        .route("/conversations/events", get(events::sync))
        .route("/bots/{bot}/attachments/{id}", get(read_attachment))
        .route("/recall/status", get(recall_status))
        .merge(scheduled_tasks::routes())
        .merge(webhooks::setup_routes());
    let settings_router = providers::routes()
        .merge(mcp::routes())
        .merge(vault::routes())
        .merge(web_search::routes())
        .route("/settings", get(read_settings).put(write_settings))
        .route(
            "/settings/bot-permissions",
            get(approvals::read).put(approvals::write),
        );
    pairing
        .protect(conversations_router, Access::Conversation)
        .merge(pairing.protect(settings_router, Access::Settings))
        .merge(pairing.protect(credential_requests::routes(), Access::Device))
        .merge(pairing.protect(desktop::routes(), Access::Device))
        .merge(mcp::browser_routes())
        .merge(webhooks::ingress_routes())
        .merge(pairing.routes())
        .layer(middleware::from_fn(pairing::cors))
        .with_state(Daemon {
            store,
            conversations,
            recall,
            desktops,
            pairing,
            webhook_signer: webhooks::Signer::new(settings_token),
        })
}

async fn recall_status(State(daemon): State<Daemon>) -> Json<Availability> {
    Json(daemon.recall.availability())
}

async fn read_settings(State(daemon): State<Daemon>) -> Result<Json<SettingsStatus>, ApiError> {
    daemon
        .store
        .settings()
        .await
        .map(Json)
        .map_err(|error| settings_storage_error(&error))
}

async fn write_settings(
    State(daemon): State<Daemon>,
    confirmation: Result<Query<SwitchConfirmation>, axum::extract::rejection::QueryRejection>,
    input: Result<Json<SettingsUpdate>, JsonRejection>,
) -> Result<Json<SettingsStatus>, ApiError> {
    let confirmation = providers::switch_confirmation(confirmation)?;
    let Json(input) = input.map_err(|error| {
        settings_request_invalid(
            error.status(),
            "expected a Settings JSON object with provider, model, and optional apiKey",
        )
    })?;
    let (reply, result) = oneshot::channel();
    daemon
        .conversations
        .send(ConversationCommand::Settings {
            input,
            confirmation,
            reply,
        })
        .map_err(|_| SETTINGS_STORAGE_FAILED)?;
    match result
        .await
        .map_err(|_| SETTINGS_STORAGE_FAILED)?
        .map_err(|error| settings_storage_error(&error))?
    {
        Update::Saved(status) => Ok(Json(status)),
        Update::ConfirmationRequired => Err(SWITCH_CONFIRMATION_REQUIRED),
        Update::InvalidModel => Err(ProviderError::InvalidModel.into()),
        Update::InvalidKey => Err(ProviderError::InvalidKey.into()),
        Update::CredentialRequired => Err(ProviderError::CredentialRequired.into()),
    }
}

#[derive(Deserialize)]
struct BotName {
    name: String,
}

impl BotName {
    fn into_name(self) -> Result<String, ApiError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                Problem::new("empty_name", "Bot name must be nonempty"),
            ));
        }
        if name.len() == self.name.len() {
            Ok(self.name)
        } else {
            Ok(name.to_owned())
        }
    }
}

async fn list_bots(State(daemon): State<Daemon>) -> Result<Json<Vec<Bot>>, ApiError> {
    Ok(Json(daemon.store.list_bots().await.map_err(store_error)?))
}

async fn create_bot(
    State(daemon): State<Daemon>,
    Json(input): Json<BotName>,
) -> Result<(StatusCode, Json<Bot>), ApiError> {
    let bot = daemon
        .store
        .create_bot(input.into_name()?)
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(bot)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EditBot {
    name: Option<String>,
    allow_autonomous_task_creation: Option<bool>,
}

async fn update_bot(
    State(daemon): State<Daemon>,
    Path(bot): Path<Uuid>,
    Json(input): Json<EditBot>,
) -> Result<Json<Bot>, ApiError> {
    let name = input
        .name
        .map(|name| BotName { name }.into_name())
        .transpose()?;
    daemon
        .store
        .update_bot(
            bot,
            BotUpdate {
                name,
                allow_autonomous_task_creation: input.allow_autonomous_task_creation,
            },
        )
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or(BOT_NOT_FOUND)
}

async fn read_bot(
    State(daemon): State<Daemon>,
    Path(bot): Path<Uuid>,
) -> Result<Json<ConversationSnapshot>, ApiError> {
    daemon
        .store
        .conversation_snapshot(bot)
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or(BOT_NOT_FOUND)
}

#[derive(Deserialize)]
struct TimelineQuery {
    before: i64,
    limit: NonZeroUsize,
}

async fn read_timeline(
    State(daemon): State<Daemon>,
    Path(bot): Path<Uuid>,
    Query(TimelineQuery { before, limit }): Query<TimelineQuery>,
) -> Result<Json<ConversationTimelinePage>, ApiError> {
    daemon
        .store
        .conversation_timeline_page(bot, before, limit)
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or(BOT_NOT_FOUND)
}

async fn delete_bot(
    State(daemon): State<Daemon>,
    Path(bot): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (reply, result) = oneshot::channel();
    daemon
        .conversations
        .send(ConversationCommand::DeleteBot { bot, reply })
        .map_err(|_| UNAVAILABLE)?;
    if result.await.map_err(|_| UNAVAILABLE)?? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(BOT_NOT_FOUND)
    }
}

async fn read_attachment(
    State(daemon): State<Daemon>,
    Path((bot, id)): Path<(Uuid, Uuid)>,
) -> Result<impl IntoResponse, ApiError> {
    let attachment = daemon
        .store
        .attachment(bot, id)
        .await
        .map_err(store_error)?
        .ok_or(ATTACHMENT_NOT_FOUND)?;
    let content = attachment.content.ok_or(ApiError(
        StatusCode::GONE,
        Problem::new(
            "attachment_unavailable",
            "attachment content is unavailable",
        ),
    ))?;
    let media_type = match attachment.metadata.media_type.as_str() {
        "text/plain" => "text/plain; charset=utf-8",
        media_type => media_type,
    };
    Ok((
        [
            (header::CONTENT_TYPE, media_type),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        content,
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendMessage {
    text: String,
    request_id: Option<Uuid>,
    #[serde(default)]
    attachments: Vec<AttachmentInput>,
}

impl SendMessage {
    fn validate(&self) -> Result<(), ApiError> {
        if self.text.trim().is_empty() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                Problem::new("empty_message", "message text must be nonempty"),
            ));
        }
        if self.attachments.len() > MAX_ATTACHMENTS
            || !self.attachments.iter().all(AttachmentInput::valid_metadata)
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                Problem::new(
                    "invalid_attachments",
                    "expected at most eight attachments with valid metadata",
                ),
            ));
        }
        Ok(())
    }
}

async fn send_message(
    State(daemon): State<Daemon>,
    Path(bot): Path<Uuid>,
    device: Option<Extension<PairedDevice>>,
    input: Result<Json<SendMessage>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(input) = input.map_err(|error| {
        ApiError(
            error.status(),
            Problem::new(
                "invalid_message",
                "expected message JSON with valid attachment entries and an optional UUID requestId",
            ),
        )
    })?;
    if let Err(rejection) = input.validate() {
        if let Some(request_id) = input.request_id
            && let Some(receipt) = daemon
                .store
                .message_receipt(bot, request_id)
                .await
                .map_err(store_error)?
        {
            return Ok(message_receipt_response(receipt));
        }
        return Err(rejection);
    }
    let SendMessage {
        text,
        request_id,
        attachments,
    } = input;
    let submissions = if attachments.is_empty() {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || {
            attachments
                .into_iter()
                .map(AttachmentInput::prepare)
                .collect()
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    };
    let (events, stream) = mpsc::channel(64);
    let receipt = admit_message(
        &daemon,
        bot,
        device,
        MessageInput::Text {
            request_id,
            text,
            submissions,
        },
        Some(ReplySink::new(events)),
    )
    .await?;
    if let Some(receipt) = receipt {
        return Ok(message_receipt_response(receipt));
    }
    Ok(Sse::new(ReceiverStream::new(stream).map(Ok::<_, Infallible>)).into_response())
}

fn message_receipt_response(receipt: Message) -> Response {
    Sse::new(tokio_stream::once(Ok::<_, Infallible>(event(
        "message", receipt,
    ))))
    .into_response()
}

async fn respond_to_card(
    State(daemon): State<Daemon>,
    Path(bot): Path<Uuid>,
    device: Option<Extension<PairedDevice>>,
    input: Result<Json<CardSubmission>, JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    let Json(input) = input.map_err(|error| {
        ApiError(
            error.status(),
            Problem::new(
                "invalid_card_response",
                "expected a request ID, card link, and answers or a single selection",
            ),
        )
    })?;
    let receipt = admit_message(&daemon, bot, device, MessageInput::Card(input), None)
        .await?
        .ok_or(UNAVAILABLE)?;
    Ok((StatusCode::ACCEPTED, Json(receipt)))
}

async fn admit_message(
    daemon: &Daemon,
    bot: Uuid,
    device: Option<Extension<PairedDevice>>,
    input: MessageInput,
    stream: Option<ReplySink>,
) -> Result<Option<Message>, ApiError> {
    let desktop = device.map(|Extension(PairedDevice(id))| DesktopSource(id));
    let (accepted, admission) = oneshot::channel();
    daemon
        .conversations
        .send(ConversationCommand::Message {
            bot,
            input,
            desktop,
            stream,
            accepted,
        })
        .map_err(|_| UNAVAILABLE)?;
    admission.await.map_err(|_| UNAVAILABLE)?
}

async fn retry_work(
    State(daemon): State<Daemon>,
    Path((bot, message_id)): Path<(Uuid, i64)>,
) -> Result<StatusCode, ApiError> {
    let (reply, result) = oneshot::channel();
    daemon
        .conversations
        .send(ConversationCommand::Retry {
            source: UserMessageSource { bot, message_id },
            reply,
        })
        .map_err(|_| UNAVAILABLE)?;
    result.await.map_err(|_| UNAVAILABLE)?
}

async fn retry_tool(
    State(daemon): State<Daemon>,
    Path((bot, call)): Path<(Uuid, Uuid)>,
    device: Option<Extension<PairedDevice>>,
) -> Result<StatusCode, ApiError> {
    let caller = device.map(|Extension(PairedDevice(id))| id);
    let (reply, result) = oneshot::channel();
    daemon
        .conversations
        .send(ConversationCommand::RetryTool {
            bot,
            call,
            caller,
            reply,
        })
        .map_err(|_| UNAVAILABLE)?;
    result.await.map_err(|_| UNAVAILABLE)?
}

pub(crate) enum ConversationCommand {
    ManageScheduled {
        bot: Uuid,
        args: Arguments,
        source: Option<UserMessageSource>,
        initial: Option<InitialSnapshot>,
        reply: oneshot::Sender<Result<serde_json::Value, ApiError>>,
    },
    DeleteScheduled {
        bot: Uuid,
        id: Uuid,
        reply: oneshot::Sender<Result<bool, ApiError>>,
    },
    ToggleScheduled {
        bot: Uuid,
        id: Uuid,
        enabled: bool,
        reply: oneshot::Sender<Result<bool, ApiError>>,
    },
    StartScheduled {
        bot: Uuid,
        id: Uuid,
        deadline: chrono::DateTime<chrono::Utc>,
        history: History,
        reply: std::sync::mpsc::SyncSender<Result<Option<Run>, ApiError>>,
    },
    StartScheduledEvent {
        event: TriggerEvent,
        history: History,
        reply: std::sync::mpsc::SyncSender<Result<Option<Run>, ApiError>>,
    },
    ReceiveWebhook {
        event: TriggerEvent,
        reply: oneshot::Sender<Result<StatusCode, ApiError>>,
    },
    CompletePrecheck {
        id: Uuid,
        observation: Observation,
        history: History,
        reply: std::sync::mpsc::SyncSender<Result<Option<Run>, ApiError>>,
    },
    StopScheduledRun {
        bot: Uuid,
        run: Uuid,
        reply: std::sync::mpsc::SyncSender<Result<bool, ApiError>>,
    },
    FinishScheduled {
        id: Uuid,
        report: ScheduledReport,
        reply: std::sync::mpsc::SyncSender<Result<Option<Published>, ApiError>>,
    },
    FinishSubagent {
        bot: Uuid,
        attempt: Option<ToolProgress>,
        answer: Reply,
        failure: Option<Box<SubagentFailure>>,
        execution: Option<ExecutionScope>,
        source: Option<Report>,
        reply: std::sync::mpsc::SyncSender<Result<Option<Published>, ApiError>>,
    },
    DeleteBot {
        bot: Uuid,
        reply: oneshot::Sender<Result<bool, ApiError>>,
    },
    DeleteBotData {
        bot: Uuid,
        committed: std::sync::mpsc::SyncSender<Result<bool, ApiError>>,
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
        reply: oneshot::Sender<Result<StatusCode, ApiError>>,
    },
    Started {
        sources: Vec<UserMessageSource>,
        committed: std::sync::mpsc::SyncSender<bool>,
    },
    Delegated {
        source: UserMessageSource,
        report: Report,
        committed: std::sync::mpsc::SyncSender<bool>,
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
        accepted: oneshot::Sender<Result<Option<Message>, ApiError>>,
    },
    Tool {
        bot: Uuid,
        event: ToolProgress,
        input: Option<ToolInput>,
        committed: Option<std::sync::mpsc::SyncSender<bool>>,
    },
    RetryTool {
        bot: Uuid,
        call: Uuid,
        caller: Option<Uuid>,
        reply: oneshot::Sender<Result<StatusCode, ApiError>>,
    },
    Event {
        bot: Uuid,
        name: &'static str,
        data: serde_json::Value,
        streams: Vec<ReplySink>,
    },
    SettleProvisional {
        bot: Uuid,
        turn_id: Uuid,
    },
    Settled {
        bot: Uuid,
        turn_id: Uuid,
        answer: Option<Reply>,
        incomplete_context: Option<crate::agent::memory::IncompleteContext>,
        reply: Option<MessageId>,
        duties: Option<duties::Update>,
        work: Settlement,
        streams: Vec<ReplySink>,
    },
}

fn send_schedule_change(
    turns: &mpsc::UnboundedSender<AgentCommand>,
    wake: &Wake,
    watches: &Watches,
    change: Change,
    initial: Option<InitialSnapshot>,
) -> Result<(), ApiError> {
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
    turns.send(command).map_err(|_| UNAVAILABLE)?;
    wake.wake();
    Ok(())
}

fn dispatch_scheduled(
    turns: &mpsc::UnboundedSender<AgentCommand>,
    wake: &Wake,
    live: &mut HashSet<Uuid>,
    run: Run,
) -> Result<(), ApiError> {
    track_scheduled_root(live, Some(&run));
    turns
        .send(AgentCommand::RunScheduled(Box::new(run)))
        .map_err(|_| UNAVAILABLE)?;
    wake.wake();
    Ok(())
}

fn dispatch_release(
    turns: &mpsc::UnboundedSender<AgentCommand>,
    wake: &Wake,
    watches: &Watches,
    live: &mut HashSet<Uuid>,
    release: Release,
) -> Result<(), ApiError> {
    if let Some(change) = release.change {
        send_schedule_change(turns, wake, watches, change, None)?;
    }
    if let Some(run) = release.run {
        dispatch_scheduled(turns, wake, live, run)?;
    }
    Ok(())
}

/// Scheduled Work to dispatch and the workspace to watch as the writer starts.
#[derive(Default)]
pub(crate) struct ConversationStartup {
    pub(crate) workspace: Option<PathBuf>,
    pub(crate) runs: Vec<Run>,
}

pub(crate) async fn run_conversations(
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
            store_error(error);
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
            store_error(error);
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
    // Keep SQLite admission and reply commits in order with their runtime handoff.
    loop {
        let command = tokio::select! {
            command = commands.recv() => command,
            proposal = proposals.join_next(), if !proposals.is_empty() => {
                if let Some(Ok(Some((bot, revision, args)))) = proposal {
                    match store.create_autonomous_task(bot, revision, args).await {
                        Ok(Some(change)) => { let _ = send_schedule_change(&turns, &wake, &watches, change, None); }
                        Ok(None) => {}
                        Err(error) => { store_error(error); }
                    }
                }
                continue;
            }
        };
        let Some(command) = command else { break };
        match command {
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
                    .map_err(store_error)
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
                    .map_err(store_error)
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
                    .map_err(store_error)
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
                    .map_err(store_error)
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
                                .map_err(|_| UNAVAILABLE)?;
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
                    .map_err(store_error);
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
                            .map(|()| StatusCode::ACCEPTED)
                    }
                    Ok(EventAdmission::Pending) => Ok(StatusCode::ACCEPTED),
                    Ok(EventAdmission::Rejected) => Ok(StatusCode::NO_CONTENT),
                    Err(error) if error.is::<WebhookPendingFull>() => {
                        Ok(StatusCode::TOO_MANY_REQUESTS)
                    }
                    Err(error) => Err(store_error(error)),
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
                    .map_err(store_error)
                    .and_then(|completed| {
                        let Some(completed) = completed else {
                            return Ok(None);
                        };
                        if completed.published {
                            recall.history_changed();
                        }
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
                    .map_err(store_error)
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
                    .map_err(store_error)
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
                answer,
                failure,
                execution,
                source,
                reply,
            } => {
                let message = store
                    .finish_subagent(
                        bot,
                        attempt,
                        answer,
                        failure.map(|failure| *failure),
                        execution,
                        source,
                    )
                    .await
                    .map_err(store_error);
                if matches!(message, Ok(Some(_))) {
                    recall.history_changed();
                }
                let _ = reply.send(message);
            }
            ConversationCommand::DeleteBot { bot, reply } => {
                if turns.send(AgentCommand::DeleteBot { bot, reply }).is_ok() {
                    wake.wake();
                }
            }
            ConversationCommand::DeleteBotData { bot, committed } => {
                let result = store.delete_bot(bot).await.map_err(store_error);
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
                        .map_err(|_| UNAVAILABLE)
                        .map(|()| {
                            live.insert(source.bot);
                            wake.wake();
                            StatusCode::ACCEPTED
                        }),
                    Ok(Retry::NotFound) => Err(ApiError(
                        StatusCode::NOT_FOUND,
                        Problem::new("work_not_found", "Conversation work not found"),
                    )),
                    Ok(Retry::NotInterrupted) => Err(ApiError(
                        StatusCode::CONFLICT,
                        Problem::new(
                            "work_not_interrupted",
                            "only interrupted work can be retried",
                        ),
                    )),
                    Ok(Retry::DesktopConfirmation) => Err(ApiError(
                        StatusCode::CONFLICT,
                        Problem::new(
                            "retry_desktop_required",
                            "Confirm Retry in Conversation activity from a paired desktop. The original target must be connected and approve the operation again.",
                        ),
                    )),
                    Err(error) => Err(store_error(error)),
                };
                let _ = reply.send(result);
            }
            ConversationCommand::Started { sources, committed } => {
                let result = store.start_work(sources).await.map_err(store_error);
                let _ = committed.send(result.is_ok());
            }
            ConversationCommand::Delegated {
                source,
                report,
                committed,
            } => {
                let result = store
                    .add_delegation(source, report)
                    .await
                    .map_err(store_error);
                let _ = committed.send(result.is_ok());
            }
            ConversationCommand::ConsumedReport { bot, report } => {
                let _ = store.consume_report(bot, report).await.map_err(store_error);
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
                            }))
                            .map_err(|_| UNAVAILABLE)
                            .map(|()| {
                                live.insert(bot);
                                wake.wake();
                                receipt
                            })
                    }
                    Ok(Admission::BotNotFound) => Err(BOT_NOT_FOUND),
                    Ok(Admission::AttachmentNotFound) => Err(ATTACHMENT_NOT_FOUND),
                    Ok(Admission::Unconfigured) => Err(UNCONFIGURED),
                    Ok(Admission::Replay(receipt)) => Ok(Some(receipt)),
                    Ok(Admission::CardRejected(reason)) => Err(match reason {
                        CardRejection::NotFound => ApiError(
                            StatusCode::NOT_FOUND,
                            Problem::new(
                                "card_not_found",
                                "The card is unavailable for a response.",
                            ),
                        ),
                        CardRejection::Closed => ApiError(
                            StatusCode::CONFLICT,
                            Problem::new("card_closed", "This card is already closed."),
                        ),
                        CardRejection::InvalidSelection(reason) => ApiError(
                            StatusCode::BAD_REQUEST,
                            Problem::Legacy {
                                code: "invalid_card_selection",
                                message: reason.into(),
                            },
                        ),
                    }),
                    Err(error) => Err(store_error(error)),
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
                    .map_err(store_error);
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
                            .map_err(|_| UNAVAILABLE)
                            .map(|()| {
                                if capture {
                                    live.insert(bot);
                                }
                                wake.wake();
                                StatusCode::ACCEPTED
                            })
                    }
                    Ok(ToolConfirmation::Subagent(retry)) => turns
                        .send(AgentCommand::RetrySubagent(retry))
                        .map_err(|_| UNAVAILABLE)
                        .map(|()| {
                            live.insert(bot);
                            wake.wake();
                            StatusCode::ACCEPTED
                        }),
                    Ok(ToolConfirmation::Precheck(run)) => {
                        dispatch_scheduled(&turns, &wake, &mut live, run)
                            .map(|()| StatusCode::ACCEPTED)
                    }
                    Ok(ToolConfirmation::Unconfigured) => Err(UNCONFIGURED),
                    Ok(ToolConfirmation::DesktopRequired) => Err(ApiError(
                        StatusCode::CONFLICT,
                        Problem::new(
                            "retry_desktop_required",
                            "A paired desktop must confirm this retry while the original target is connected. Approval happens on the original target.",
                        ),
                    )),
                    Ok(ToolConfirmation::Unavailable) => Err(ApiError(
                        StatusCode::CONFLICT,
                        Problem::new(
                            "tool_retry_unavailable",
                            "This operation has no available retry confirmation.",
                        ),
                    )),
                    Err(error) => Err(store_error(error)),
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
                        store_error(error);
                        continue;
                    }
                };
                let event = record.sse();
                for stream in streams {
                    stream.send(event.clone());
                }
            }
            ConversationCommand::SettleProvisional { bot, turn_id } => {
                let _ = store
                    .settle_provisional(bot, turn_id)
                    .await
                    .map_err(store_error);
            }
            ConversationCommand::Settled {
                bot,
                turn_id,
                answer,
                incomplete_context,
                reply,
                duties,
                work,
                streams,
            } => {
                let terminal = match answer {
                    Some(answer) => {
                        let prompt = duties
                            .as_ref()
                            .map(|update| duties::system_prompt(Some(&update.duties)));
                        let authored_turn = !work.started.is_empty();
                        match store.commit_reply(bot, turn_id, answer, duties, work).await {
                            Ok((record, message_id)) => {
                                let _ = turns.send(AgentCommand::ReplyCommitted {
                                    bot,
                                    entry: reply,
                                    message_id,
                                    prompt,
                                });
                                recall.history_changed();
                                if authored_turn {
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
                                            store_error(error);
                                        }
                                    }
                                }
                                record.sse()
                            }
                            Err(error) => unsaved_turn(turn_id, &error),
                        }
                    }
                    None => {
                        let retryable = incomplete_context.is_some_and(|failure| failure.retryable);
                        let problem = match incomplete_context {
                            Some(_) if retryable => ProblemBody::new(
                                DaemonProblem::TurnContextRetryable,
                                Cow::Borrowed(crate::agent::memory::INCOMPLETE_CONTEXT),
                            ),
                            Some(_) => ProblemBody::new(
                                DaemonProblem::TurnContextAfterTools,
                                Cow::Borrowed(
                                    "The current Turn exceeded the model context after tool execution",
                                ),
                            ),
                            None => ProblemBody::new(
                                DaemonProblem::TurnReplyIncomplete,
                                Cow::Borrowed(
                                    "Rig did not complete a reply; check the model and provider configuration",
                                ),
                            ),
                        };
                        tracing::warn!(%bot, %turn_id, problem = ?problem.problem, "Agent Turn did not complete a reply");
                        match store
                            .fail_work(bot, turn_id, work, problem, retryable)
                            .await
                        {
                            Ok(record) => record.sse(),
                            Err(error) => unsaved_turn(turn_id, &error),
                        }
                    }
                };
                for stream in streams {
                    stream.send(terminal.clone());
                }
                wake.wake();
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
    event(
        "error",
        TurnEvent {
            turn_id,
            data: ProblemBody::new(
                DaemonProblem::TurnResultUnsaved,
                Cow::Borrowed("the Agent Daemon could not store the Turn result"),
            ),
        },
    )
}

fn event(name: &'static str, value: impl Serialize) -> Event {
    Event::default()
        .event(name)
        .json_data(value)
        .expect("serialize reply event")
}

#[derive(Clone, Serialize)]
#[serde(untagged)]
enum Problem {
    Legacy {
        code: &'static str,
        message: Cow<'static, str>,
    },
    Coded(ProblemBody),
}

impl Problem {
    const fn new(code: &'static str, message: &'static str) -> Self {
        Self::Legacy {
            code,
            message: Cow::Borrowed(message),
        }
    }
}

pub(crate) struct ApiError(StatusCode, Problem);

impl ApiError {
    const fn coded(status: StatusCode, problem: DaemonProblem, message: &'static str) -> Self {
        Self(
            status,
            Problem::Coded(ProblemBody::new(problem, Cow::Borrowed(message))),
        )
    }

    fn field(
        status: StatusCode,
        problem: DaemonProblem,
        message: &'static str,
        field: &str,
    ) -> Self {
        let mut body = ProblemBody::new(problem, Cow::Borrowed(message));
        body.field = Some(field.to_owned());
        Self(status, Problem::Coded(body))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

const BOT_NOT_FOUND: ApiError = ApiError::coded(
    StatusCode::NOT_FOUND,
    DaemonProblem::BotNotFound,
    "Bot not found",
);
const ATTACHMENT_NOT_FOUND: ApiError = ApiError(
    StatusCode::NOT_FOUND,
    Problem::new(
        "attachment_not_found",
        "attachment is unavailable to this Conversation",
    ),
);
pub(crate) const UNAVAILABLE: ApiError = ApiError(
    StatusCode::SERVICE_UNAVAILABLE,
    Problem::new("agent_unavailable", "the Rig runtime is unavailable"),
);
const UNCONFIGURED: ApiError = ApiError::coded(
    StatusCode::SERVICE_UNAVAILABLE,
    DaemonProblem::ProviderUnconfigured,
    "configure a provider credential and model in daemon Settings before sending messages",
);
const SWITCH_CONFIRMATION_REQUIRED: ApiError = ApiError::coded(
    StatusCode::CONFLICT,
    DaemonProblem::ProviderSwitchConfirmationRequired,
    "Switching the active provider or model can interrupt work on this Agent Daemon.",
);
const SETTINGS_STORAGE_FAILED: ApiError = ApiError::coded(
    StatusCode::INTERNAL_SERVER_ERROR,
    DaemonProblem::SettingsStorageFailed,
    "daemon Settings could not be stored or read",
);

fn settings_request_invalid(status: StatusCode, message: &'static str) -> ApiError {
    // Extraction diagnostics may include submitted values.
    ApiError::coded(status, DaemonProblem::SettingsRequestInvalid, message)
}

fn settings_storage_error(error: &anyhow::Error) -> ApiError {
    crate::logging::failure(
        "settings_storage_failed",
        "Settings storage operation failed",
        error,
    );
    SETTINGS_STORAGE_FAILED
}

fn store_error(_: anyhow::Error) -> ApiError {
    tracing::error!(
        code = "storage_failed",
        "Conversation storage operation failed"
    );
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        Problem::new(
            "storage_failed",
            "the Conversation could not be stored or read",
        ),
    )
}
