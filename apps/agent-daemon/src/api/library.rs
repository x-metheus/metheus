//! Paired Bot Library access. Keep search text out of URLs and access logs.

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use metheus_protocol::library::{
    LibraryAction, LibraryFilter, LibraryItem, LibraryLocator, LibraryMetadata, LibraryPage,
    TranscriptionPlan, TranscriptionRequest, TranscriptionStatus,
};
use ring::digest;
use serde::Deserialize;
use uuid::Uuid;

use super::{
    ApiError, Daemon, DaemonProblem, RequestJson, RequestPath, RequestQuery, Routes, Shared,
    store_error,
};
use crate::store::knowledge::{Document, KnowledgeIndex};

pub(super) fn routes(routes: &mut Routes<'_>) {
    routes.both(Shared::Device, "/bots/{bot}/library", get(list));
    routes.both(
        Shared::Device,
        "/bots/{bot}/messages/{message}/sources/{id}",
        get(source_link),
    );
    routes.both(
        Shared::Device,
        "/bots/{bot}/library/{document}/transcription/plan",
        post(plan),
    );
    routes.both(
        Shared::Device,
        "/bots/{bot}/library/{document}/transcription",
        get(status).post(transcribe),
    );
    routes.both(
        Shared::Device,
        "/bots/{bot}/library/{document}/transcription/{request}",
        delete(cancel),
    );
    routes.both(Shared::Device, "/bots/{bot}/library/search", post(search));
    routes.both(
        Shared::Device,
        "/bots/{bot}/library/{document}/authorization",
        delete(disconnect),
    );
    routes.both(
        Shared::Device,
        "/bots/{bot}/library/{document}/preview",
        post(preview),
    );
    routes.both(
        Shared::Device,
        "/bots/{bot}/library/{document}/revisions/{revision}/pages/{page}",
        get(pdf_page),
    );
    routes.both(
        Shared::Device,
        "/bots/{bot}/library/{document}/revisions/{revision}/image",
        get(linked_image),
    );
    routes.both(
        Shared::Device,
        "/bots/{bot}/library/{document}",
        get(metadata).delete(remove),
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    #[serde(default)]
    filter: LibraryFilter,
    limit: Option<u32>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct Search {
    query: String,
    #[serde(flatten)]
    page: Page,
}

async fn plan(
    State(daemon): State<Daemon>,
    RequestPath((bot, doc)): RequestPath<(Uuid, Uuid)>,
    RequestJson(request): RequestJson<TranscriptionRequest>,
) -> Result<Json<TranscriptionPlan>, ApiError> {
    daemon
        .store
        .knowledge_index(bot)
        .transcription_plan(doc, request, &metheus_agent::providers::VisualTranscription)
        .await
        .map(Json)
        .map_err(|_| transcription_unavailable())
}

async fn transcribe(
    State(daemon): State<Daemon>,
    RequestPath((bot, doc)): RequestPath<(Uuid, Uuid)>,
    RequestJson(request): RequestJson<TranscriptionRequest>,
) -> Result<Json<TranscriptionStatus>, ApiError> {
    daemon
        .store
        .knowledge_index(bot)
        .request_transcription(doc, request, &metheus_agent::providers::VisualTranscription)
        .await
        .map(Json)
        .map_err(|_| transcription_unavailable())
}

fn transcription_unavailable() -> ApiError {
    ApiError::coded(
        StatusCode::CONFLICT,
        DaemonProblem::RequestInvalid,
        "Visual transcription unavailable or interrupted. Refresh coverage and check provider, page selection and budget before requesting approval.",
    )
}

async fn status(
    State(daemon): State<Daemon>,
    RequestPath((bot, doc)): RequestPath<(Uuid, Uuid)>,
) -> Result<Json<TranscriptionStatus>, ApiError> {
    daemon
        .store
        .knowledge_index(bot)
        .transcription_status(doc)
        .await
        .map(Json)
        .map_err(|_| document_not_found())
}

async fn cancel(
    State(daemon): State<Daemon>,
    RequestPath((bot, doc, request)): RequestPath<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    if daemon
        .store
        .knowledge_index(bot)
        .cancel_transcription(doc, request)
        .await
        .map_err(store_error)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(document_not_found())
    }
}

async fn list(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    RequestQuery(page): RequestQuery<Page>,
) -> Result<Json<LibraryPage>, ApiError> {
    page.read(&daemon, bot, "").await
}

async fn search(
    State(daemon): State<Daemon>,
    RequestPath(bot): RequestPath<Uuid>,
    RequestJson(input): RequestJson<Search>,
) -> Result<Json<LibraryPage>, ApiError> {
    if input.query.chars().count() > 128 {
        return Err(ApiError::field(
            StatusCode::BAD_REQUEST,
            DaemonProblem::RequestInvalid,
            "Search accepts up to 128 characters",
            "query",
        ));
    }
    input.page.read(&daemon, bot, input.query.trim()).await
}

impl Page {
    async fn read(
        self,
        daemon: &Daemon,
        bot: Uuid,
        query: &str,
    ) -> Result<Json<LibraryPage>, ApiError> {
        let limit = self.limit.unwrap_or(40);
        if !(1..=100).contains(&limit) {
            return Err(ApiError::field(
                StatusCode::BAD_REQUEST,
                DaemonProblem::RequestInvalid,
                "Library page size must be between 1 and 100",
                "limit",
            ));
        }
        let offset = match &self.cursor {
            None => 0,
            Some(cursor) => cursor
                .split_once('.')
                .and_then(|(offset, _)| offset.parse::<u32>().ok())
                .filter(|offset| *offset > 0 && offset.checked_add(limit).is_some())
                .ok_or_else(invalid_cursor)?,
        };
        let page = daemon
            .store
            .knowledge_index(bot)
            .search_page(query, self.filter, limit + 1, offset)
            .await
            .map_err(store_error)?;
        let library_revision = page.library_revision;
        // Offsets are stable only within a single revision and result set. The digest
        // detects a stale/misapplied cursor. Store admission always authorizes the read.
        let cursor_for = |offset: u32| {
            let scope = format!(
                "{bot}/{library_revision}/{:?}/{:?}/{:?}/{offset}/{query}",
                self.filter, page.mode, page.model_id
            );
            let hash = digest::digest(&digest::SHA256, scope.as_bytes());
            format!("{offset}.{}", URL_SAFE_NO_PAD.encode(hash))
        };
        if self
            .cursor
            .is_some_and(|cursor| cursor != cursor_for(offset))
        {
            return Err(invalid_cursor());
        }
        let next_cursor =
            (page.documents.len() > limit as usize).then(|| cursor_for(offset + limit));
        let local_time = daemon.store.library_local_time();
        let items = page
            .documents
            .into_iter()
            .take(limit as usize)
            .map(|document| item(document, &local_time))
            .collect::<Result<_, _>>()?;
        Ok(Json(LibraryPage {
            bot_id: bot,
            library_revision,
            local_now: local_time(chrono::Utc::now().timestamp_millis()).map_err(store_error)?,
            items,
            next_cursor,
            mode: page.mode,
            note: page.note,
        }))
    }
}

fn invalid_cursor() -> ApiError {
    ApiError::field(
        StatusCode::BAD_REQUEST,
        DaemonProblem::RequestInvalid,
        "Invalid or outdated Library cursor",
        "cursor",
    )
}

fn document_not_found() -> ApiError {
    ApiError::coded(
        StatusCode::NOT_FOUND,
        DaemonProblem::LibraryDocumentNotFound,
        "Document not found in this Bot's Library",
    )
}

async fn disconnect(
    State(daemon): State<Daemon>,
    RequestPath((bot, document)): RequestPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    daemon
        .store
        .knowledge_index(bot)
        .revoke_workspace_link(document)
        .await
        .map_err(store_error)?
        .ok_or_else(document_not_found)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(daemon): State<Daemon>,
    RequestPath((bot, document)): RequestPath<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    daemon
        .store
        .knowledge_index(bot)
        .remove(document)
        .await
        .map_err(store_error)?
        .ok_or_else(document_not_found)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Preview {
    document_revision: i64,
    locator: Option<LibraryLocator>,
}

async fn preview(
    State(daemon): State<Daemon>,
    RequestPath((bot, document)): RequestPath<(Uuid, Uuid)>,
    RequestJson(input): RequestJson<Preview>,
) -> Result<Json<String>, ApiError> {
    daemon
        .store
        .knowledge_index(bot)
        .preview_text(document, input.document_revision, input.locator)
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or_else(document_not_found)
}

async fn source_link(
    State(daemon): State<Daemon>,
    RequestPath((bot, message, id)): RequestPath<(Uuid, i64, Uuid)>,
) -> Result<Json<metheus_protocol::library::SourceLink>, ApiError> {
    daemon
        .store
        .resolve_source_link(bot, message, id)
        .await
        .map_err(store_error)?
        .map(Json)
        .ok_or_else(document_not_found)
}

async fn linked_image(
    State(daemon): State<Daemon>,
    RequestPath((bot, document, revision)): RequestPath<(Uuid, Uuid, i64)>,
) -> Result<axum::response::Response, ApiError> {
    let (mime, bytes) = daemon
        .store
        .knowledge_index(bot)
        .linked_image(document, revision)
        .await
        .map_err(store_error)?
        .ok_or_else(document_not_found)?;
    Ok(super::uploads::download(&mime, bytes))
}

async fn pdf_page(
    State(daemon): State<Daemon>,
    RequestPath((bot, document, revision, page)): RequestPath<(Uuid, Uuid, i64, u32)>,
) -> Result<axum::response::Response, ApiError> {
    let png = daemon
        .store
        .knowledge_index(bot)
        .render_pdf_page(document, revision, page)
        .await
        .map_err(store_error)?
        .ok_or_else(document_not_found)?;
    Ok(super::uploads::download("image/png", png))
}

async fn metadata(
    State(daemon): State<Daemon>,
    RequestPath((bot, document)): RequestPath<(Uuid, Uuid)>,
) -> Result<Json<LibraryMetadata>, ApiError> {
    let (library_revision, document) = daemon
        .store
        .knowledge_index(bot)
        .document(document)
        .await
        .map_err(store_error)?
        .ok_or_else(document_not_found)?;
    Ok(Json(LibraryMetadata {
        bot_id: bot,
        library_revision,
        item: item(document, &daemon.store.library_local_time())?,
    }))
}

fn item(
    document: Document,
    local_time: &impl Fn(i64) -> anyhow::Result<String>,
) -> Result<LibraryItem, ApiError> {
    let available_actions = if document.source_status != "available" {
        vec![LibraryAction::Remove]
    } else if document.storage_mode == "workspace_link" {
        vec![
            LibraryAction::Preview,
            LibraryAction::Disconnect,
            LibraryAction::Remove,
        ]
    } else {
        let mut actions = vec![
            LibraryAction::Preview,
            LibraryAction::Open,
            LibraryAction::Remove,
        ];
        if document.supports_transcription() {
            actions.push(LibraryAction::Transcribe);
        }
        actions
    };
    Ok(LibraryItem {
        document_id: document.id,
        document_revision: document.document_revision,
        title: document.title,
        kind: document.kind,
        caption: document.caption,
        filename: document.filename,
        source_uri: document.source_uri,
        origin: document.origin,
        storage_mode: document.storage_mode,
        asset_id: document.asset_id,
        media_type: document.media_type,
        byte_size: document.byte_size,
        created_at: document.created_at,
        created_local: local_time(document.created_at).map_err(store_error)?,
        updated_at: document.updated_at,
        source_status: document.source_status,
        parse_status: document.parse_status.as_str(),
        ocr_status: document.ocr_status,
        embed_status: document.embed_status,
        available_actions,
    })
}
