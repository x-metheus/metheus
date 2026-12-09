use std::future::Future;
use std::ops::ControlFlow;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;

use metheus_protocol::{Problem, ProblemBody, ShellProblem};
use reqwest::header::{CACHE_CONTROL, CONTENT_TYPE};
use reqwest::{Method, Response, StatusCode};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{Manager, Runtime, Webview};
use uuid::Uuid;

use super::{
    daemon_request_error, decode_json_outcome, immediate_outcome, paired_request, read_body,
    request_cancelled, request_denied, require_main, valid_segment, CurrentProxy, JsonOutcome,
    Proxy, MAX_PROBLEM_BYTES,
};
use crate::attachments::{persist_attachment, prepare_attachment, save_failed};
use crate::connection_ipc::{CancellationId, ConnectionGeneration, ConnectionScope};
use crate::shell_error::ShellError;

// Match the Agent Daemon's attachment exchange limits.
const MAX_TEXT_KIB: u32 = 64;
const MAX_ATTACHMENT_KIB: u32 = 1024;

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
    proxy
        .run(
            &scope,
            cancellation_id,
            fetch_attachment(&webview, &proxy, &scope, &path, read_attachment),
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
    let cancellation = proxy.start_cancellation(&scope, cancellation_id)?;
    let token = cancellation
        .as_ref()
        .map_or(&proxy.retired, |request| &request.token);
    proxy
        .run_until_cancelled(
            &scope,
            token,
            fetch_attachment(webview, &proxy, &scope, &request.path, |response| {
                save_download(
                    response,
                    directory,
                    &request.filename,
                    &proxy,
                    &scope,
                    token,
                )
            }),
        )
        .await
}

async fn save_download(
    mut response: Response,
    directory: impl FnOnce() -> Result<PathBuf, ShellError>,
    filename: &str,
    proxy: &Proxy,
    scope: &ConnectionScope,
    token: &tokio_util::sync::CancellationToken,
) -> Result<String, ShellError> {
    let (_, max_kib) = attachment_metadata(&response);
    let mut remaining = max_kib as usize * 1024;
    if response
        .content_length()
        .is_some_and(|size| size > remaining as u64)
    {
        return Err(too_large(max_kib));
    }
    let directory = directory()?;
    proxy.paired_connection(scope)?;
    let file = prepare_attachment(&directory, filename)?;
    let mut writer = tokio::fs::File::from_std(file.reopen().map_err(save_failed)?);
    while let Some(chunk) = response.chunk().await.map_err(daemon_request_error)? {
        if token.is_cancelled() {
            return Err(request_cancelled());
        }
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or_else(|| too_large(max_kib))?;
        writer.write_all(&chunk).await.map_err(save_failed)?;
    }
    writer.flush().await.map_err(save_failed)?;
    drop(writer);
    let _requests = proxy.requests();
    proxy.paired_connection(scope)?;
    if token.is_cancelled() {
        return Err(request_cancelled());
    }
    let path = persist_attachment(file, &directory, filename)?;
    Ok(path.display().to_string())
}

async fn fetch_attachment<R: Runtime, T, F: Future<Output = Result<T, ShellError>>>(
    webview: &Webview<R>,
    proxy: &Proxy,
    scope: &ConnectionScope,
    path: &str,
    read: impl FnOnce(Response) -> F,
) -> Result<AttachmentResponse<T>, ShellError> {
    let connection = proxy.paired_connection(scope)?;
    validate_path(path)?;
    let outgoing = match paired_request(webview, proxy, connection, Method::GET, path).await? {
        ControlFlow::Continue(outgoing) => outgoing,
        ControlFlow::Break(protocol_version) => {
            return Ok(AttachmentResponse {
                connection_generation: scope.connection_generation,
                status: StatusCode::CONFLICT.as_u16(),
                outcome: AttachmentOutcome::ProtocolMismatch { protocol_version },
            })
        }
    };
    let response = outgoing
        .header(CACHE_CONTROL, "no-store")
        .send()
        .await
        .map_err(daemon_request_error)?;
    let status = response.status();
    let outcome = if status == StatusCode::OK {
        AttachmentOutcome::Success {
            value: read(response).await?,
        }
    } else {
        attachment_failure(response).await?
    };
    if let AttachmentOutcome::ProtocolMismatch { protocol_version } = &outcome {
        proxy.remember_protocol_conflict(*protocol_version);
    }
    Ok(AttachmentResponse {
        connection_generation: scope.connection_generation,
        status: status.as_u16(),
        outcome,
    })
}

async fn attachment_failure<T>(response: Response) -> Result<AttachmentOutcome<T>, ShellError> {
    let status = response.status();
    let terminal_problem = match status {
        StatusCode::NOT_FOUND => {
            Some((Problem::AttachmentNotFound, "The attachment was not found"))
        }
        StatusCode::GONE => Some((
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

fn attachment_metadata(response: &Response) -> (String, u32) {
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let max_kib = if content_type
        .split(';')
        .next()
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("text/plain"))
    {
        MAX_TEXT_KIB
    } else {
        MAX_ATTACHMENT_KIB
    };
    (content_type, max_kib)
}

fn too_large(max_kib: u32) -> ShellError {
    ShellError::new(
        ShellProblem::ShellAttachmentTooLarge { max_kib },
        "The attachment exceeded its size limit",
    )
}

async fn read_attachment(response: Response) -> Result<AttachmentPreview, ShellError> {
    let (content_type, max_kib) = attachment_metadata(&response);
    let bytes = read_body(response, max_kib as usize * 1024, || too_large(max_kib)).await?;
    Ok(AttachmentPreview {
        content_type,
        bytes,
    })
}

fn validate_path(path: &str) -> Result<(), ShellError> {
    let mut segments = path.split('/');
    fn is_id(segment: Option<&str>) -> bool {
        segment.is_some_and(|part| valid_segment(part) && Uuid::try_parse(part).is_ok())
    }
    if segments.next() == Some("")
        && segments.next() == Some("bots")
        && is_id(segments.next())
        && segments.next() == Some("attachments")
        && is_id(segments.next())
        && segments.next().is_none()
    {
        Ok(())
    } else {
        Err(request_denied("path"))
    }
}
