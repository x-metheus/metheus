mod approvals;
mod card_errors;
mod card_functions;
mod computer;
mod credential_requests;
mod desktop;
mod diagnostics;
mod events;
mod library;
mod mcp;
mod pairing;
mod providers;
mod request;
mod routes;
mod scheduled_tasks;
#[cfg(test)]
mod tests;
mod update;
mod vault;
mod web_search;
mod webhooks;

pub(crate) mod shutdown;

use std::borrow::Cow;
use std::convert::Infallible;
use std::num::NonZeroUsize;
use std::time::Instant;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::sse::Event;
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use metheus_daemon_core::stream_event::StreamEvent;
use metheus_protocol::{Problem as DaemonProblem, ProblemBody};
use ring::digest::Digest;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::attachments::{Input as AttachmentInput, MAX_ATTACHMENTS};
use crate::conversation_writer::{ConversationWriter, MessageOutcome, ReplySink, WriterError};
use crate::desktop_tools::TargetDevices;
use crate::recall::{Availability, Recall};
use crate::settings::providers::Error as ProviderError;
use crate::settings::{SettingsStatus, SettingsUpdate, SwitchConfirmation, Update};
use crate::store::work::Retry;
use crate::store::work::UserMessageSource;
use crate::store::{
    Bot, BotAvatar, BotUpdate, CardRejection, CardSubmission, ConversationSnapshot,
    ConversationTimelinePage, MessageInput, Receipt, Space, Store,
};
use crate::updates::Updates;
use metheus_daemon_core::bot_computer::{BotComputer, BotComputerStatus, ScreenState};

use pairing::{Access, PairedDevice, Pairing};
use request::{RequestJson, RequestPath, RequestQuery};
pub(crate) use routes::Audience;
use routes::{Local, Routes, Shared};

#[cfg(test)]
pub(crate) fn register_response_types(types: specta::Types) -> specta::Types {
    pairing::register_response_types(types)
        .register::<Availability>()
        .register::<BotCapabilities>()
        .register::<metheus_protocol::library::LibraryPage>()
        .register::<metheus_protocol::library::LibraryMetadata>()
        .register::<metheus_protocol::library::LibraryChanged>()
        .register::<metheus_protocol::library::LibraryFilter>()
        .register::<Space>()
        .register::<crate::store::PendingDeletion>()
        .register::<computer::BotScreenPreview>()
        .register::<metheus_daemon_core::bot_computer::ScreenControl>()
        .register::<metheus_daemon_core::bot_computer::Action>()
        .register::<crate::store::web_search::Status>()
        .register::<providers::Models>()
        .register::<update::InstallVersion>()
        .register::<webhooks::Setup>()
}

#[derive(Clone)]
struct Daemon {
    store: Store,
    conversations: ConversationWriter,
    recall: Recall,
    desktops: TargetDevices,
    computer: BotComputer,
    pairing: Pairing,
    webhook_signer: webhooks::Signer,
}

#[derive(Clone)]
pub(crate) struct DiagnosticsSource {
    pub(crate) started_at: Instant,
    pub(crate) diagnostics: metheus_logging::Diagnostics,
}

pub(crate) struct StatusSources {
    pub(crate) computer: BotComputer,
    pub(crate) diagnostics: DiagnosticsSource,
    pub(crate) updates: Updates,
}

pub(crate) struct Api {
    daemon: Daemon,
    diagnostics: DiagnosticsSource,
    updates: Updates,
}

impl Api {
    pub(crate) fn new(
        store: Store,
        conversations: ConversationWriter,
        settings_token: Digest,
        instance_id: Uuid,
        recall: Recall,
        desktops: TargetDevices,
        status: StatusSources,
    ) -> Self {
        let pairing = Pairing::new(store.clone(), settings_token, instance_id);
        let daemon = Daemon {
            store,
            conversations,
            recall,
            desktops,
            computer: status.computer,
            pairing,
            webhook_signer: webhooks::Signer::new(settings_token),
        };
        Self {
            daemon,
            diagnostics: status.diagnostics,
            updates: status.updates,
        }
    }

    pub(crate) fn router(&self, audience: Audience, managed: Option<shutdown::Managed>) -> Router {
        use Shared::{Conversation, Settings};
        let mut routes = Routes::new(audience, &self.daemon);
        routes.both(Conversation, "/spaces", get(list_spaces).post(create_space));
        routes.both(
            Conversation,
            "/spaces/{space}",
            patch(rename_space).delete(delete_space),
        );
        routes.both(Conversation, "/bots", get(list_bots).post(create_bot));
        routes.both(Conversation, "/bot-deletions", get(pending_deletions));
        routes.both(
            Conversation,
            "/bot-deletions/{bot}/retry",
            post(retry_deletion),
        );
        routes.both(
            Conversation,
            "/bots/{bot}",
            get(read_bot).patch(update_bot).delete(delete_bot),
        );
        routes.both(
            Conversation,
            "/bots/{bot}/capabilities",
            get(bot_capabilities),
        );
        library::routes(&mut routes);
        routes.both(Conversation, "/bots/{bot}/timeline", get(read_timeline));
        routes.both(Conversation, "/bots/{bot}/messages", post(send_message));
        routes.both(
            Conversation,
            "/bots/{bot}/card-responses",
            post(respond_to_card),
        );
        routes.both(
            Conversation,
            "/bots/{bot}/card-functions",
            post(card_functions::reject),
        );
        routes.both(
            Conversation,
            "/bots/{bot}/card-errors",
            post(card_errors::report),
        );
        routes.both(
            Conversation,
            "/bots/{bot}/work/{message}/retry",
            post(retry_work),
        );
        routes.both(
            Conversation,
            "/bots/{bot}/approvals/{id}",
            post(approvals::respond),
        );
        routes.both(Conversation, "/bots/{bot}/events", get(events::read));
        routes.both(Conversation, "/conversations/events", get(events::sync));
        routes.both(Conversation, "/conversations/search", post(search_messages));
        routes.both(
            Conversation,
            "/bots/{bot}/attachments/{id}",
            get(read_attachment),
        );
        routes.both(Conversation, "/recall/status", get(recall_status));
        routes.both(
            Settings,
            "/settings",
            get(read_settings).put(write_settings),
        );
        routes.both(
            Settings,
            "/settings/bot-permissions",
            get(approvals::read).put(approvals::write),
        );
        scheduled_tasks::routes(&mut routes);
        webhooks::routes(&mut routes);
        providers::routes(&mut routes);
        mcp::routes(&mut routes);
        vault::routes(&mut routes);
        web_search::routes(&mut routes);
        credential_requests::routes(&mut routes);
        desktop::routes(&mut routes);
        computer::routes(&mut routes);
        diagnostics::routes(&mut routes, self.diagnostics.clone());
        pairing::routes(&mut routes);
        update::routes(&mut routes, audience, self.updates.clone());
        if let Some(managed) = managed {
            shutdown::routes(&mut routes, managed);
        }
        routes.finish()
    }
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
struct CreateBot {
    name: String,
    space: Option<Uuid>,
    avatar: Option<BotAvatar>,
}

fn bot_name(input: String) -> Result<String, ApiError> {
    let name = input.trim();
    if name.is_empty() {
        return Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::BotNameRequired,
            "Bot name must be nonempty",
            "name",
        ));
    }
    if name.len() == input.len() {
        Ok(input)
    } else {
        Ok(name.to_owned())
    }
}

async fn list_spaces(State(daemon): State<Daemon>) -> Result<Json<Vec<Space>>, ApiError> {
    Ok(Json(daemon.store.list_spaces().await.map_err(store_error)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpaceName {
    name: String,
}

fn space_name(input: SpaceName) -> Result<String, ApiError> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::RequestInvalid,
            "Space name must be nonempty",
            "name",
        ));
    }
    Ok(name.to_owned())
}

async fn create_space(
    State(daemon): State<Daemon>,
    RequestJson(input): RequestJson<SpaceName>,
) -> Result<(StatusCode, Json<Space>), ApiError> {
    let space = daemon
        .store
        .create_space(space_name(input)?)
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(space)))
}

async fn rename_space(
    State(daemon): State<Daemon>,
    RequestPath(space): RequestPath<Uuid>,
    RequestJson(input): RequestJson<SpaceName>,
) -> Result<Json<Space>, ApiError> {
    daemon
        .store
        .rename_space(space, space_name(input)?)
        .await
        .map(Json)
        .map_err(store_error)
}

async fn delete_space(
    State(daemon): State<Daemon>,
    RequestPath(space): RequestPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    daemon
        .store
        .delete_space(space)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_bots(State(daemon): State<Daemon>) -> Result<Json<Vec<Bot>>, ApiError> {
    Ok(Json(daemon.store.list_bots().await.map_err(store_error)?))
}

async fn create_bot(
    State(daemon): State<Daemon>,
    RequestJson(input): RequestJson<CreateBot>,
) -> Result<(StatusCode, Json<Bot>), ApiError> {
    let bot = daemon
        .store
        .create_bot_with_avatar(bot_name(input.name)?, input.avatar, input.space)
        .await
        .map_err(store_error)?;
    Ok((StatusCode::CREATED, Json(bot)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EditBot {
    pin: Option<crate::store::PinPlacement>,
    space: Option<crate::store::SpacePlacement>,
    name: Option<String>,
    avatar: Option<BotAvatar>,
    allow_autonomous_task_creation: Option<bool>,
}

async fn update_bot(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    RequestJson(input): RequestJson<EditBot>,
) -> Result<Json<Bot>, ApiError> {
    let name = input.name.map(bot_name).transpose()?;
    daemon
        .store
        .update_bot(
            bot,
            BotUpdate {
                pin: input.pin,
                space: input.space,
                name,
                avatar: input.avatar,
                allow_autonomous_task_creation: input.allow_autonomous_task_creation,
            },
        )
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or(BOT_NOT_FOUND)
}

#[derive(Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename_all = "camelCase")]
struct BotCapabilities {
    bot_computer: BotComputerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    screen: Option<ScreenState>,
}

async fn bot_capabilities(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<Json<BotCapabilities>, ApiError> {
    if !daemon.store.bot_exists(bot).await.map_err(store_error)? {
        return Err(BOT_NOT_FOUND);
    }
    let (bot_computer, screen) = match daemon.computer.screen_state(bot).await {
        Ok((_, screen)) => (BotComputerStatus::Available, screen),
        Err(status) => (status, None),
    };
    Ok(Json(BotCapabilities {
        bot_computer,
        screen,
    }))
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
#[serde(rename_all = "camelCase")]
struct MessageSearch {
    query: String,
    before: Option<String>,
    #[serde(default)]
    kind: crate::store::SearchKind,
}

async fn search_messages(
    State(daemon): State<Daemon>,
    RequestJson(input): RequestJson<MessageSearch>,
) -> Result<Json<crate::store::MessageSearchPage>, ApiError> {
    let query = input.query.trim();
    if query.is_empty() || query.chars().count() > 128 {
        return Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::RequestInvalid,
            "Search requires 1 to 128 characters",
            "query",
        ));
    }
    let before = input
        .before
        .map(|value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|&position| position > 0)
                .ok_or_else(|| {
                    ApiError::field(
                        StatusCode::BAD_REQUEST,
                        DaemonProblem::RequestInvalid,
                        "Invalid timeline position",
                        "before",
                    )
                })
        })
        .transpose()?;
    daemon
        .store
        .search_messages(query.to_owned(), before, input.kind)
        .await
        .map(Json)
        .map_err(store_error)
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

async fn pending_deletions(
    State(daemon): State<Daemon>,
) -> Result<Json<Vec<crate::store::PendingDeletion>>, ApiError> {
    Ok(Json(
        daemon
            .store
            .pending_deletions()
            .await
            .map_err(store_error)?,
    ))
}

async fn retry_deletion(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
) -> Result<StatusCode, ApiError> {
    daemon.conversations.retry_deletion(bot).await?;
    Ok(StatusCode::NO_CONTENT)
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
    Ok(Sse::new(ReceiverStream::new(stream).map(sse_event)).into_response())
}

fn message_receipt_response(receipt: impl Serialize) -> Response {
    Sse::new(tokio_stream::once(Ok::<_, Infallible>(event(
        "message", receipt,
    ))))
    .into_response()
}

fn event(name: &'static str, value: impl Serialize) -> Event {
    Event::default()
        .event(name)
        .json_data(value)
        .expect("stream event serializes")
}

fn sse_frame(event: StreamEvent) -> Event {
    let mut frame = Event::default();
    if let Some(id) = event.id {
        frame = frame.id(id.to_string());
    }
    frame.event(event.name).data(event.data)
}

pub(crate) fn sse_event(event: StreamEvent) -> Result<Event, Infallible> {
    Ok(sse_frame(event))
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
) -> Result<Option<Receipt>, ApiError> {
    let desktop = device.map(|Extension(PairedDevice(id))| id);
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
        Retry::Unavailable => Err(ApiError::coded(
            StatusCode::CONFLICT,
            DaemonProblem::TurnRetryUnavailable,
            "Only work interrupted by a daemon restart or a retryable infrastructure failure can be retried",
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
            CardRejection::RequestConflict => Self::coded(
                StatusCode::CONFLICT,
                DaemonProblem::RequestInvalid,
                "This request ID already belongs to a different answer.",
            ),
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
    if error.is::<crate::store::knowledge::LibraryBotUnavailable>() {
        return BOT_NOT_FOUND;
    }
    if error.is::<crate::store::UnknownSpace>() {
        return ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::RequestInvalid,
            "Unknown Space",
            "space",
        );
    }
    crate::logging::failure("storage_failed", "Storage operation failed", &error);
    STORAGE_FAILED
}
