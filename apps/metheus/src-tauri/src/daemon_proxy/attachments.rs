pub(crate) mod upload;

use std::future::Future;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use metheus_protocol::library::{MAX_DOCUMENT_BYTES, MAX_IMAGE_BYTES};
use metheus_protocol::{Problem, ProblemBody, ShellProblem};
use reqwest::header::{CACHE_CONTROL, CONTENT_TYPE};
use reqwest::{Method, Response, StatusCode};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{Manager, Runtime, Webview};
use uuid::Uuid;

use super::opened_files::OpenDirectory;
use super::{
    daemon_request_error, decode_json_outcome, immediate_outcome, paired_request, read_body,
    request_cancelled, request_denied, require_main, valid_segment, CurrentProxy, JsonOutcome,
    Proxy, MAX_PROBLEM_BYTES,
};
use crate::attachments::{persist_attachment, prepare_attachment, save_failed};
use crate::connection_ipc::{CancellationId, ConnectionGeneration, ConnectionScope};
use crate::shell_error::ShellError;

/// An attachment result from the requested connection generation.
#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachmentResponse<T> {
    connection_generation: ConnectionGeneration,
    status: u16,
    outcome: AttachmentOutcome<T>,
}

#[derive(Debug, Serialize, Type)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum AttachmentOutcome<T> {
    Success { value: T },
    Problem { problem: ProblemBody },
    UnknownDaemonProblem { code: String, message: String },
    ProtocolMismatch { protocol_version: u32 },
}

/// The original attachment MIME type and bounded binary data.
#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachmentPreview {
    content_type: String,
    bytes: Vec<u8>,
}

/// Load a bounded attachment preview from the currently paired Agent Daemon.
#[tauri::command]
#[specta::specta]
pub(crate) async fn preview_daemon_attachment<R: Runtime>(
    webview: Webview<R>,
    scope: ConnectionScope,
    path: String,
    cancellation_id: Option<CancellationId>,
) -> Result<AttachmentResponse<AttachmentPreview>, ShellError> {
    require_main(&webview)?;
    let proxy = webview.state::<CurrentProxy>().get();
    fetch_attachment(
        &webview,
        &proxy,
        &scope,
        cancellation_id,
        Transfer::Read(&path),
        |response, _| read_attachment(response),
    )
    .await
}

/// The allowed attachment route and the requested Downloads filename.
#[derive(Debug, Deserialize, Type)]
pub(crate) struct AttachmentDownload {
    path: String,
    filename: String,
}

/// Download a complete attachment in Rust and save it to Downloads.
#[tauri::command]
#[specta::specta]
pub(crate) async fn download_daemon_attachment<R: Runtime>(
    webview: Webview<R>,
    scope: ConnectionScope,
    request: AttachmentDownload,
    cancellation_id: Option<CancellationId>,
) -> Result<AttachmentResponse<String>, ShellError> {
    let app = webview.app_handle().clone();
    download_to(&webview, scope, request, cancellation_id, move || {
        app.path().download_dir().map_err(|error| {
            ShellError::new(
                ShellProblem::ShellDownloadSaveFailed,
                "Could not locate Downloads",
            )
            .detail(error)
        })
    })
    .await
}

pub(super) async fn download_to<R: Runtime>(
    webview: &Webview<R>,
    scope: ConnectionScope,
    request: AttachmentDownload,
    cancellation_id: Option<CancellationId>,
    directory: impl FnOnce() -> Result<PathBuf, ShellError> + Send + 'static,
) -> Result<AttachmentResponse<String>, ShellError> {
    require_main(webview)?;
    let proxy = webview.state::<CurrentProxy>().get();
    let filename = request.filename.clone();
    save_file(
        webview,
        &proxy,
        &scope,
        &request.path,
        cancellation_id,
        |_| {
            let directory = directory()?;
            proxy.paired_connection(&scope)?;
            let file = prepare_attachment(&directory, &request.filename)?;
            let writer = file.reopen().map_err(save_failed)?;
            Ok((file, writer))
        },
        move |file| {
            let directory = file
                .path()
                .parent()
                .expect("staged file has a directory")
                .to_owned();
            let path = persist_attachment(file, &directory, &filename)?;
            Ok(path.display().to_string())
        },
    )
    .await
}

/// Open a private copy of the paired original with the desktop's default reader.
#[tauri::command]
#[specta::specta]
pub(crate) async fn open_daemon_attachment<R: Runtime>(
    webview: Webview<R>,
    scope: ConnectionScope,
    path: String,
    cancellation_id: Option<CancellationId>,
) -> Result<AttachmentResponse<()>, ShellError> {
    open_with(&webview, scope, path, cancellation_id, |path| {
        tauri_plugin_opener::open_path(path, None::<&str>).map_err(|error| {
            ShellError::new(
                ShellProblem::ShellCommandFailed,
                "Could not open the downloaded attachment",
            )
            .detail(error)
        })
    })
    .await
}

pub(super) async fn open_with<R: Runtime>(
    webview: &Webview<R>,
    scope: ConnectionScope,
    path: String,
    cancellation_id: Option<CancellationId>,
    open: impl FnOnce(&Path) -> Result<(), ShellError> + Send + 'static,
) -> Result<AttachmentResponse<()>, ShellError> {
    require_main(webview)?;
    let proxy = webview.state::<CurrentProxy>().get();
    let opening = proxy.opened_files.begin(validate_path(&path)?);
    let cancelled = opening.cancelled.clone();
    let save = save_file(
        webview,
        &proxy,
        &scope,
        &path,
        cancellation_id,
        |content_type| {
            // Neither a remote filename nor a WebView path may select an executable.
            let suffix = match content_type.split(';').next().unwrap_or_default().trim() {
                "application/pdf" => ".pdf",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
                    ".docx"
                }
                "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
                    ".pptx"
                }
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => ".xlsx",
                "application/vnd.ms-excel" => ".xls",
                "application/vnd.oasis.opendocument.spreadsheet" => ".ods",
                "image/png" => ".png",
                "image/jpeg" => ".jpg",
                "image/gif" => ".gif",
                "image/webp" => ".webp",
                "text/csv" => ".csv",
                "text/plain" | "text/markdown" | "application/yaml" | "application/json" => ".txt",
                _ => return Err(request_denied("contentType")),
            };
            webview
                .state::<OpenDirectory>()
                .create(suffix)
                .map_err(save_failed)
        },
        move |mut file| {
            let path = file.path().map_err(save_failed)?;
            opening.publish(file, || open(&path))
        },
    );
    proxy.run_until_cancelled(&scope, &cancelled, save).await
}

async fn save_file<R: Runtime, F: Send + 'static, T: Send + 'static>(
    webview: &Webview<R>,
    proxy: &Arc<Proxy>,
    scope: &ConnectionScope,
    path: &str,
    cancellation_id: Option<CancellationId>,
    prepare: impl FnOnce(&str) -> Result<(F, std::fs::File), ShellError>,
    publish: impl FnOnce(F) -> Result<T, ShellError> + Send + 'static,
) -> Result<AttachmentResponse<T>, ShellError> {
    fetch_attachment(
        webview,
        proxy,
        scope,
        cancellation_id,
        Transfer::Read(path),
        |response, token| async move {
            let file = stage_file(response, &token, prepare).await?;
            // Dropping the request must unlink the stage even if the worker is still queued.
            let staged = Arc::new(Mutex::new(Some(file)));
            let pending = Arc::downgrade(&staged);
            let proxy = proxy.clone();
            let scope = scope.clone();
            tokio::task::spawn_blocking(move || {
                // Claim the stage after any queue delay, then release the registry before I/O.
                let file = {
                    let _requests = proxy.requests();
                    proxy.paired_connection(&scope)?;
                    if token.is_cancelled() {
                        return Err(request_cancelled());
                    }
                    pending
                        .upgrade()
                        .and_then(|stage| stage.lock().expect("staged file lock poisoned").take())
                        .ok_or_else(request_cancelled)?
                };
                publish(file)
            })
            .await
            .map_err(|error| save_failed(std::io::Error::other(error)))?
        },
    )
    .await
}

async fn stage_file<F>(
    mut response: Response,
    token: &CancellationToken,
    prepare: impl FnOnce(&str) -> Result<(F, std::fs::File), ShellError>,
) -> Result<F, ShellError> {
    let (media_type, limit) = attachment_metadata(&response);
    let mut remaining = limit;
    if response
        .content_length()
        .is_some_and(|size| size > remaining as u64)
    {
        return Err(too_large(limit));
    }
    let (file, writer) = prepare(&media_type)?;
    let mut writer = tokio::fs::File::from_std(writer);
    while let Some(chunk) = response.chunk().await.map_err(daemon_request_error)? {
        if token.is_cancelled() {
            return Err(request_cancelled());
        }
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or_else(|| too_large(limit))?;
        writer.write_all(&chunk).await.map_err(save_failed)?;
    }
    writer.flush().await.map_err(save_failed)?;
    drop(writer);
    Ok(file)
}

/// Discard a completed chat upload that was never submitted.
#[tauri::command]
#[specta::specta]
pub(crate) async fn cancel_daemon_upload<R: Runtime>(
    webview: Webview<R>,
    scope: ConnectionScope,
    bot_id: Uuid,
    asset_id: Uuid,
    cancellation_id: Option<CancellationId>,
) -> Result<AttachmentResponse<()>, ShellError> {
    require_main(&webview)?;
    let proxy = webview.state::<CurrentProxy>().get();
    fetch_attachment(
        &webview,
        &proxy,
        &scope,
        cancellation_id,
        Transfer::Discard { bot_id, asset_id },
        |_, _| async { Ok(()) },
    )
    .await
}

// Only reads accept a path from IPC. Write routes are constructed from typed IDs.
enum Transfer<'a> {
    Read(&'a str),
    Upload(&'a upload::AttachmentUpload, reqwest::Body),
    Discard { bot_id: Uuid, asset_id: Uuid },
}

async fn fetch_attachment<R: Runtime, T, F: Future<Output = Result<T, ShellError>>>(
    webview: &Webview<R>,
    proxy: &Proxy,
    scope: &ConnectionScope,
    cancellation_id: Option<CancellationId>,
    transfer: Transfer<'_>,
    read: impl FnOnce(Response, CancellationToken) -> F,
) -> Result<AttachmentResponse<T>, ShellError> {
    let cancellation = proxy.start_cancellation(scope, cancellation_id)?;
    let token = cancellation
        .as_ref()
        .map_or(&proxy.retired, |request| &request.token);
    let response = proxy
        .run_until_cancelled(
            scope,
            token,
            send_attachment(webview, proxy, scope, transfer, |response| {
                read(response, token.clone())
            }),
        )
        .await?;
    // Serialize the last check and any protocol-state update with cancellation and retirement.
    let _requests = proxy.requests();
    proxy.paired_connection(scope)?;
    if token.is_cancelled() {
        return Err(request_cancelled());
    }
    if let AttachmentOutcome::ProtocolMismatch { protocol_version } = &response.outcome {
        proxy.remember_protocol_conflict(*protocol_version);
    }
    Ok(response)
}

async fn send_attachment<R: Runtime, T, F: Future<Output = Result<T, ShellError>>>(
    webview: &Webview<R>,
    proxy: &Proxy,
    scope: &ConnectionScope,
    transfer: Transfer<'_>,
    read: impl FnOnce(Response) -> F,
) -> Result<AttachmentResponse<T>, ShellError> {
    let connection = proxy.paired_connection(scope)?;
    let (method, path) = match &transfer {
        Transfer::Read(path) => {
            validate_path(path)?;
            (Method::GET, path.to_string())
        }
        Transfer::Upload(request, _) => (Method::POST, request.path()?),
        Transfer::Discard { bot_id, asset_id } => {
            (Method::DELETE, format!("/bots/{bot_id}/uploads/{asset_id}"))
        }
    };
    let outgoing = match paired_request(webview, proxy, connection, method.clone(), &path).await? {
        ControlFlow::Continue(outgoing) => outgoing,
        ControlFlow::Break(protocol_version) => {
            return Ok(AttachmentResponse {
                connection_generation: scope.connection_generation,
                status: StatusCode::CONFLICT.as_u16(),
                outcome: AttachmentOutcome::ProtocolMismatch { protocol_version },
            })
        }
    };
    let expected = if method == Method::DELETE {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::OK
    };
    let outgoing = match transfer {
        Transfer::Discard { .. } | Transfer::Read(_) => outgoing,
        Transfer::Upload(request, body) => request.with_body(outgoing, body),
    };
    let response = outgoing
        .header(CACHE_CONTROL, "no-store")
        .send()
        .await
        .map_err(daemon_request_error)?;
    let status = response.status();
    let outcome = if status == expected {
        AttachmentOutcome::Success {
            value: read(response).await?,
        }
    } else {
        attachment_failure(response, &method).await?
    };
    Ok(AttachmentResponse {
        connection_generation: scope.connection_generation,
        status: status.as_u16(),
        outcome,
    })
}

async fn attachment_failure<T>(
    response: Response,
    method: &Method,
) -> Result<AttachmentOutcome<T>, ShellError> {
    let status = response.status();
    let terminal_problem = match (method, status) {
        (&Method::GET, StatusCode::NOT_FOUND) => {
            Some((Problem::AttachmentNotFound, "The attachment was not found"))
        }
        (&Method::GET, StatusCode::GONE) => Some((
            Problem::AttachmentUnavailable,
            "The attachment is no longer available",
        )),
        _ => None,
    };
    if let Some((code, message)) = terminal_problem {
        return Ok(AttachmentOutcome::Problem {
            problem: ProblemBody::new(code, message.into()),
        });
    }
    let outcome = if let Some(outcome) = immediate_outcome(status, false)? {
        outcome
    } else {
        let bytes = read_body(response, MAX_PROBLEM_BYTES, || {
            ShellError::new(
                ShellProblem::ShellDaemonResponseInvalid,
                "The Agent Daemon attachment error exceeded the size limit",
            )
        })
        .await?;
        decode_json_outcome(status, &bytes)
    };
    match outcome {
        JsonOutcome::Problem { problem } => Ok(AttachmentOutcome::Problem { problem }),
        JsonOutcome::UnknownDaemonProblem { code, message } => {
            Ok(AttachmentOutcome::UnknownDaemonProblem { code, message })
        }
        JsonOutcome::ProtocolMismatch { protocol_version } => {
            Ok(AttachmentOutcome::ProtocolMismatch { protocol_version })
        }
        _ => Err(ShellError::new(
            ShellProblem::ShellDaemonResponseInvalid,
            "The Agent Daemon did not return an attachment",
        )),
    }
}

fn attachment_metadata(response: &Response) -> (String, usize) {
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let limit = if response.url().path().ends_with("/thumbnail")
        || content_type
            .split_once('/')
            .is_some_and(|(kind, _)| kind.trim().eq_ignore_ascii_case("image"))
    {
        MAX_IMAGE_BYTES
    } else {
        MAX_DOCUMENT_BYTES
    };
    (content_type, limit)
}

fn too_large(limit: usize) -> ShellError {
    ShellError::new(
        ShellProblem::ShellAttachmentTooLarge {
            max_kib: (limit / 1024) as u32,
        },
        "The attachment exceeded its size limit",
    )
}

async fn read_attachment(response: Response) -> Result<AttachmentPreview, ShellError> {
    let (content_type, limit) = attachment_metadata(&response);
    let bytes = read_body(response, limit, || too_large(limit)).await?;
    Ok(AttachmentPreview {
        content_type,
        bytes,
    })
}

fn validate_path(path: &str) -> Result<Uuid, ShellError> {
    fn id(segment: Option<&str>) -> Option<Uuid> {
        Uuid::try_parse(segment.filter(|part| valid_segment(part))?).ok()
    }
    fn positive(segment: Option<&str>, max: u64) -> bool {
        segment
            .is_some_and(|s| !s.starts_with(['+', '0']) && s.parse::<u64>().is_ok_and(|n| n <= max))
    }
    let mut segments = path
        .strip_prefix("/bots/")
        .ok_or_else(|| request_denied("path"))?
        .split('/');
    let bot = id(segments.next()).ok_or_else(|| request_denied("path"))?;
    let route = segments.next();
    id(segments.next()).ok_or_else(|| request_denied("path"))?;
    let allowed = match route {
        Some("attachments") => matches!(segments.next(), None | Some("thumbnail")),
        Some("library") => {
            segments.next() == Some("revisions")
                && positive(segments.next(), i64::MAX as u64)
                && match segments.next() {
                    Some("image") => true,
                    Some("pages") => positive(segments.next(), u64::from(u32::MAX)),
                    _ => false,
                }
        }
        _ => false,
    };
    if allowed && segments.next().is_none() {
        Ok(bot)
    } else {
        Err(request_denied("path"))
    }
}
