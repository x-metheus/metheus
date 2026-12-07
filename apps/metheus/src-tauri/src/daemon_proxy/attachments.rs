use std::path::PathBuf;

use metheus_protocol::{Problem, ProblemBody, ShellProblem};
use reqwest::header::{CACHE_CONTROL, CONTENT_TYPE};
use reqwest::{Method, Response, StatusCode};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{Manager, Runtime, Webview};
use uuid::Uuid;

use super::{
    daemon_request_error, decode_json_outcome, immediate_outcome, paired_request,
    request_cancelled, request_denied, require_main, valid_segment, CurrentProxy, JsonOutcome,
    Proxy,
};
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
            fetch_attachment(&webview, &proxy, &scope, &path),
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
    let response = proxy
        .run_until_cancelled(
            &scope,
            token,
            fetch_attachment(webview, &proxy, &scope, &request.path),
        )
        .await?;
    let outcome = match response.outcome {
        AttachmentOutcome::Success { value } => {
            let writer = proxy.clone();
            let write_scope = scope.clone();
            let token = token.clone();
            let path = tauri::async_runtime::spawn_blocking(move || {
                let directory = directory()?;
                let proxy = writer;
                // Serialize the last scope check and file write with retirement and cancellation.
                let _requests = proxy.requests()?;
                proxy.paired_connection(&write_scope)?;
                if token.is_cancelled() {
                    return Err(request_cancelled());
                }
                crate::attachments::write_attachment(&directory, &request.filename, &value.bytes)
            })
            .await
            .map_err(|error| {
                ShellError::new(
                    ShellProblem::ShellDownloadSaveFailed,
                    "Could not save the download",
                )
                .detail(error)
            })??;
            AttachmentOutcome::Success {
                value: path.display().to_string(),
            }
        }
        AttachmentOutcome::Problem { problem } => AttachmentOutcome::Problem { problem },
        AttachmentOutcome::ProtocolMismatch { protocol_version } => {
            AttachmentOutcome::ProtocolMismatch { protocol_version }
        }
    };
    proxy.require_current(Some(&scope))?;
    Ok(AttachmentResponse {
        connection_generation: response.connection_generation,
        status: response.status,
        outcome,
    })
}

async fn fetch_attachment<R: Runtime>(
    webview: &Webview<R>,
    proxy: &Proxy,
    scope: &ConnectionScope,
    path: &str,
) -> Result<AttachmentResponse<AttachmentPreview>, ShellError> {
    let connection = proxy.paired_connection(scope)?;
    validate_path(path)?;
    let response = paired_request(webview, proxy, connection, Method::GET, path)
        .await?
        .header(CACHE_CONTROL, "no-store")
        .send()
        .await
        .map_err(daemon_request_error)?;
    let status = response.status();
    let outcome = if status == StatusCode::OK {
        AttachmentOutcome::Success {
            value: read_attachment(response).await?,
        }
    } else {
        attachment_failure(response).await?
    };
    Ok(AttachmentResponse {
        connection_generation: scope.connection_generation,
        status: status.as_u16(),
        outcome,
    })
}

async fn attachment_failure(
    response: Response,
) -> Result<AttachmentOutcome<AttachmentPreview>, ShellError> {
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
        const MAX_PROBLEM_BYTES: usize = 64 * 1024;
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
        JsonOutcome::ProtocolMismatch { protocol_version } => {
            Ok(AttachmentOutcome::ProtocolMismatch { protocol_version })
        }
        _ => Err(ShellError::new(
            ShellProblem::ShellDaemonResponseInvalid,
            "The Agent Daemon did not return an attachment",
        )),
    }
}

async fn read_attachment(response: Response) -> Result<AttachmentPreview, ShellError> {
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
    let bytes = read_body(response, max_kib as usize * 1024, || {
        ShellError::new(
            ShellProblem::ShellAttachmentTooLarge { max_kib },
            "The attachment exceeded its size limit",
        )
    })
    .await?;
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

async fn read_body(
    mut response: Response,
    limit: usize,
    too_large: impl Fn() -> ShellError,
) -> Result<Vec<u8>, ShellError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(daemon_request_error)? {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
