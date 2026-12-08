mod approvals;
mod credential_requests;
mod desktop;
mod events;
mod mcp;
mod pairing;
mod providers;
mod request;
mod scheduled_tasks;
#[cfg(test)]
mod tests;
mod vault;
mod web_search;
mod webhooks;

use std::borrow::Cow;
use std::convert::Infallible;
use std::fmt::Display;
use std::num::NonZeroUsize;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use metheus_protocol::{Problem as DaemonProblem, ProblemBody};
use ring::digest::Digest;
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::agent::ReplySink;
use crate::agent::conversation::UserMessageSource;
use crate::attachments::{Input as AttachmentInput, MAX_ATTACHMENTS};
use crate::conversation_writer::{
    ConversationWriter, MessageOutcome, ToolRetryOutcome, WriterError, event,
};
use crate::desktop_tools::{DesktopSource, Desktops};
use crate::recall::{Availability, Recall};
use crate::settings::providers::Error as ProviderError;
use crate::settings::{SettingsStatus, SettingsUpdate, SwitchConfirmation, Update};
use crate::store::work::Retry;
use crate::store::{
    Bot, BotUpdate, CardRejection, CardSubmission, ConversationSnapshot, ConversationTimelinePage,
    Message, MessageInput, Store,
};

use pairing::{Access, PairedDevice, Pairing};
use request::{RequestJson, RequestPath, RequestQuery};

#[derive(Clone)]
struct Daemon {
    store: Store,
    conversations: ConversationWriter,
    recall: Recall,
    desktops: Desktops,
    pairing: Pairing,
    webhook_signer: webhooks::Signer,
}

pub(crate) fn router(
    store: Store,
    conversations: ConversationWriter,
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
    daemon.store.settings().await.map(Json).map_err(store_error)
}

async fn write_settings(
    State(daemon): State<Daemon>,
    RequestQuery(confirmation): RequestQuery<SwitchConfirmation>,
    RequestJson(input): RequestJson<SettingsUpdate>,
) -> Result<Json<SettingsStatus>, ApiError> {
    match daemon
        .conversations
        .update_settings(input, confirmation)
        .await?
        .map_err(store_error)?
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
            return Err(ApiError::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::BotNameRequired,
                "Bot name must be nonempty",
                "name",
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
    RequestJson(input): RequestJson<BotName>,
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
    RequestPath(bot): RequestPath<Uuid>,
    RequestJson(input): RequestJson<EditBot>,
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
    RequestPath(bot): RequestPath<Uuid>,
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
    RequestPath(bot): RequestPath<Uuid>,
    RequestQuery(TimelineQuery { before, limit }): RequestQuery<TimelineQuery>,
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
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    if daemon.conversations.delete_bot(bot).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(BOT_NOT_FOUND)
    }
}

async fn read_attachment(
    State(daemon): State<Daemon>,
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
) -> Result<impl IntoResponse, ApiError> {
    let attachment = daemon
        .store
        .attachment(bot, id)
        .await
        .map_err(store_error)?
        .ok_or(ATTACHMENT_NOT_FOUND)?;
    let content = attachment.content.ok_or(ApiError::coded(
        StatusCode::GONE,
        DaemonProblem::AttachmentUnavailable,
        "attachment content is unavailable",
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
            return Err(ApiError::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::MessageTextRequired,
                "message text must be nonempty",
                "text",
            ));
        }
        if self.attachments.len() > MAX_ATTACHMENTS as usize {
            return Err(ApiError::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::AttachmentCountExceeded {
                    max_count: MAX_ATTACHMENTS,
                },
                "too many attachments in this message",
                "attachments",
            ));
        }
        if !self.attachments.iter().all(AttachmentInput::valid_metadata) {
            return Err(ApiError::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::AttachmentMetadataInvalid,
                "an attachment has an invalid name or media type",
                "attachments",
            ));
        }
        Ok(())
    }
}

async fn send_message(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    device: Option<Extension<PairedDevice>>,
    RequestJson(input): RequestJson<SendMessage>,
) -> Result<Response, ApiError> {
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
    RequestPath(bot): RequestPath<Uuid>,
    device: Option<Extension<PairedDevice>>,
    RequestJson(input): RequestJson<CardSubmission>,
) -> Result<impl IntoResponse, ApiError> {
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
    match daemon
        .conversations
        .admit_message(bot, input, desktop, stream)
        .await?
    {
        MessageOutcome::Accepted(receipt) => Ok(receipt),
        MessageOutcome::BotNotFound => Err(BOT_NOT_FOUND),
        MessageOutcome::AttachmentNotFound => Err(ApiError::field(
            StatusCode::NOT_FOUND,
            DaemonProblem::AttachmentNotFound,
            "a referenced attachment is unavailable to this Conversation",
            "attachments",
        )),
        MessageOutcome::Unconfigured => Err(UNCONFIGURED),
        MessageOutcome::CardRejected(reason) => Err(reason.into()),
    }
}

async fn retry_work(
    State(daemon): State<Daemon>,
    RequestPath((bot, message_id)): RequestPath<(Uuid, i64)>,
) -> Result<StatusCode, ApiError> {
    match daemon
        .conversations
        .retry_work(UserMessageSource { bot, message_id })
        .await?
    {
        Retry::Queued => Ok(StatusCode::ACCEPTED),
        Retry::NotFound => Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            DaemonProblem::TurnRetryNotFound,
            "Conversation work not found",
        )),
        Retry::NotInterrupted => Err(ApiError::coded(
            StatusCode::CONFLICT,
            DaemonProblem::TurnRetryNotInterrupted,
            "only interrupted work can be retried",
        )),
        Retry::DesktopConfirmation => Err(ApiError::coded(
            StatusCode::CONFLICT,
            DaemonProblem::TurnRetryDesktopRequired,
            "Confirm Retry in Conversation activity from a paired desktop. The original target must be connected and approve the operation again.",
        )),
    }
}

async fn retry_tool(
    State(daemon): State<Daemon>,
    RequestPath((bot, call)): RequestPath<(Uuid, Uuid)>,
    device: Option<Extension<PairedDevice>>,
) -> Result<StatusCode, ApiError> {
    let caller = device.map(|Extension(PairedDevice(id))| id);
    match daemon.conversations.retry_tool(bot, call, caller).await? {
        ToolRetryOutcome::Accepted => Ok(StatusCode::ACCEPTED),
        ToolRetryOutcome::Unconfigured => Err(UNCONFIGURED),
        ToolRetryOutcome::DesktopRequired => Err(ApiError::coded(
            StatusCode::CONFLICT,
            DaemonProblem::TurnRetryDesktopRequired,
            "A paired desktop must confirm this retry while the original target is connected. Approval happens on the original target.",
        )),
        ToolRetryOutcome::Unavailable => Err(ApiError::coded(
            StatusCode::CONFLICT,
            DaemonProblem::ToolRetryUnavailable,
            "This operation has no available retry confirmation.",
        )),
    }
}

pub(crate) struct ApiError(StatusCode, ProblemBody);

impl ApiError {
    const fn coded(status: StatusCode, problem: DaemonProblem, message: &'static str) -> Self {
        Self(status, ProblemBody::new(problem, Cow::Borrowed(message)))
    }

    fn field(
        status: StatusCode,
        problem: DaemonProblem,
        message: &'static str,
        field: &str,
    ) -> Self {
        let mut body = ProblemBody::new(problem, Cow::Borrowed(message));
        body.field = Some(field.to_owned());
        Self(status, body)
    }
}

impl From<WriterError> for ApiError {
    fn from(error: WriterError) -> Self {
        match error {
            WriterError::Unavailable => Self::coded(
                StatusCode::SERVICE_UNAVAILABLE,
                DaemonProblem::StorageWriterUnavailable,
                "the Conversation writer could not accept or acknowledge the operation",
            ),
            WriterError::RuntimeUnavailable => UNAVAILABLE,
            WriterError::ShuttingDown => SHUTTING_DOWN,
            WriterError::Storage => STORAGE_FAILED,
        }
    }
}

impl From<CardRejection> for ApiError {
    fn from(rejection: CardRejection) -> Self {
        match rejection {
            CardRejection::NotFound => Self::coded(
                StatusCode::NOT_FOUND,
                DaemonProblem::CardNotFound,
                "The card is unavailable for a response.",
            ),
            CardRejection::Closed => Self::coded(
                StatusCode::CONFLICT,
                DaemonProblem::CardClosed,
                "This card is already closed.",
            ),
            CardRejection::InvalidSelection(error) => {
                let status = if error.is_invalid_definition() {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::BAD_REQUEST
                };
                Self(status, error.into())
            }
        }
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
const ATTACHMENT_NOT_FOUND: ApiError = ApiError::coded(
    StatusCode::NOT_FOUND,
    DaemonProblem::AttachmentNotFound,
    "attachment is unavailable to this Conversation",
);
pub(crate) const SHUTTING_DOWN: ApiError = ApiError::coded(
    StatusCode::SERVICE_UNAVAILABLE,
    DaemonProblem::TurnRuntimeUnavailable,
    "the Agent Daemon is shutting down",
);
const UNAVAILABLE: ApiError = ApiError::coded(
    StatusCode::SERVICE_UNAVAILABLE,
    DaemonProblem::TurnRuntimeUnavailable,
    "the Agent Daemon could not hand off work for execution",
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
const STORAGE_FAILED: ApiError = ApiError::coded(
    StatusCode::INTERNAL_SERVER_ERROR,
    DaemonProblem::StorageFailed,
    "the Agent Daemon could not read or save data",
);

fn store_error(error: anyhow::Error) -> ApiError {
    crate::logging::failure("storage_failed", "Storage operation failed", &error);
    STORAGE_FAILED
}

fn writer_unavailable(error: impl Display) -> ApiError {
    tracing::error!(
        code = "storage_writer_unavailable",
        %error,
        "Conversation writer unavailable"
    );
    WriterError::Unavailable.into()
}
