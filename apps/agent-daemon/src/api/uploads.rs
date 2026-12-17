//! Paired raw binary transfers. Filenames never appear in URLs or paths.

use axum::{
    Extension, Json,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use metheus_protocol::library::{UploadReceipt, UploadTarget};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    ApiError, Daemon, DaemonProblem, PairedDevice, RequestPath, RequestQuery, Routes, Shared,
    store_error,
};
use crate::store::knowledge::assets::{Upload, UploadError};

pub(super) fn routes(routes: &mut Routes<'_>) {
    routes.both(
        Shared::Conversation,
        "/bots/{bot}/attachments/{id}",
        get(read_attachment),
    );
    routes.both(Shared::Device, "/bots/{bot}/uploads", post(upload));
    routes.both(Shared::Device, "/bots/{bot}/uploads/{id}", delete(cancel));
    routes.both(
        Shared::Device,
        "/bots/{bot}/attachments/{id}/thumbnail",
        get(thumbnail),
    );
}

async fn cancel(
    State(daemon): State<Daemon>,
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    daemon
        .store
        .knowledge_index(bot)
        .discard_staged(id)
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn read_attachment(
    State(daemon): State<Daemon>,
    device: Option<Extension<PairedDevice>>,
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
) -> Result<impl IntoResponse, ApiError> {
    let attachment = if device.is_some() {
        daemon.store.attachment(bot, id).await
    } else {
        daemon.store.message_attachment(bot, id).await
    }
    .map_err(store_error)?
    .ok_or(super::ATTACHMENT_NOT_FOUND)?;
    let content = attachment.content.ok_or(ApiError::coded(
        StatusCode::GONE,
        DaemonProblem::AttachmentUnavailable,
        "attachment content is unavailable",
    ))?;
    let media_type = match attachment.metadata.media_type.as_str() {
        "text/plain" if std::str::from_utf8(&content).is_ok() => "text/plain; charset=utf-8",
        media_type => media_type,
    };
    Ok(download(media_type, content))
}

async fn thumbnail(
    State(daemon): State<Daemon>,
    RequestPath((bot, id)): RequestPath<(Uuid, Uuid)>,
) -> Result<impl IntoResponse, ApiError> {
    let png = daemon
        .store
        .knowledge_index(bot)
        .thumbnail(id)
        .await
        .map_err(store_error)?
        .ok_or(super::ATTACHMENT_NOT_FOUND)?;
    Ok(download("image/png", png))
}

pub(super) fn download(media_type: &str, bytes: Vec<u8>) -> axum::response::Response {
    (
        [
            (header::CONTENT_TYPE, media_type),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    target: UploadTarget,
}

async fn upload(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    RequestQuery(Destination { target }): RequestQuery<Destination>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<UploadReceipt>, ApiError> {
    let invalid = || {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            DaemonProblem::RequestInvalid,
            "Invalid binary upload headers",
        )
    };
    if ["idempotency-key", "x-metheus-filename", "content-type"]
        .iter()
        .any(|name| headers.get_all(*name).iter().count() > 1)
    {
        return Err(invalid());
    }
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .ok_or_else(invalid)?;
    let filename = headers
        .get("x-metheus-filename")
        .and_then(|value| String::from_utf8(URL_SAFE_NO_PAD.decode(value).ok()?).ok())
        .ok_or_else(invalid)?;
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .map(|value| value.to_str().map(str::to_owned).map_err(|_| invalid()))
        .transpose()?;
    let request = Upload {
        target,
        key,
        filename,
        media_type,
    };
    let index = daemon.store.knowledge_index(bot);
    let result = tokio::select! {
        _ = daemon.store.shutdown().wait_for_request() => return Err(ApiError::coded(StatusCode::SERVICE_UNAVAILABLE, DaemonProblem::StorageWriterUnavailable, "Daemon is shutting down")),
        _ = tokio::time::sleep(std::time::Duration::from_secs(300)) => return Err(ApiError::coded(StatusCode::REQUEST_TIMEOUT, DaemonProblem::RequestInvalid, "Upload timed out")),
        result = index.upload(request, body.into_data_stream()) => result,
    };
    result
        .map(Json)
        .map_err(|error| match error.downcast_ref::<UploadError>() {
            Some(UploadError::Invalid) => ApiError::coded(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                DaemonProblem::RequestInvalid,
                "Invalid or unsupported file",
            ),
            Some(UploadError::TooLarge) => ApiError::coded(
                StatusCode::PAYLOAD_TOO_LARGE,
                DaemonProblem::RequestBodyTooLarge,
                "File exceeds the upload limit",
            ),
            Some(UploadError::Quota) => ApiError::coded(
                StatusCode::INSUFFICIENT_STORAGE,
                DaemonProblem::RequestBodyTooLarge,
                "Bot Library quota exceeded",
            ),
            Some(UploadError::KeyConflict) => ApiError::coded(
                StatusCode::CONFLICT,
                DaemonProblem::RequestInvalid,
                "Upload key already used",
            ),
            None => store_error(error),
        })
}
