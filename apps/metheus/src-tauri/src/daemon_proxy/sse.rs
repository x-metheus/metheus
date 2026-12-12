use std::ops::ControlFlow;

use reqwest::header::{ACCEPT, CACHE_CONTROL, CONTENT_TYPE};
use reqwest::{Method, Response};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{ipc::Channel, Runtime, State, Webview};
use tokio::sync::oneshot;

use super::{
    app_protocol_conflict, daemon_request_error, decode_json_outcome, immediate_outcome,
    paired_request, read_body, request_cancelled, request_denied, require_main, valid_segment,
    CurrentProxy, JsonOutcome, JsonResponse, Proxy, MAX_PROBLEM_BYTES,
};
use crate::connection_ipc::{CancellationHandle, ConnectionGeneration};
use crate::http::{SseDecoder, SseFrame};
use crate::shell_error::ShellError;
use metheus_protocol::ShellProblem;

// Bound incomplete frames as well as frames waiting to cross IPC. Leave headroom for
// timeline items that contain full messages or Bot Cards.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StreamRequest {
    path: String,
    last_event_id: Option<String>,
}

impl StreamRequest {
    fn validate(&self) -> Result<usize, ShellError> {
        if let Some(bot) = self.path.strip_prefix("/bots/").and_then(|path| {
            path.strip_suffix("/computer/watch")
                .or_else(|| path.strip_suffix("/computer/controller"))
        }) {
            if !valid_segment(bot) {
                return Err(request_denied("path"));
            }
            if self.last_event_id.is_some() {
                return Err(request_denied("lastEventId"));
            }
            // A 1 MiB JPEG in base64 plus the JSON and SSE envelope.
            return Ok(1_400_000);
        }
        if self.path != "/conversations/events" {
            let bot = self
                .path
                .strip_prefix("/bots/")
                .and_then(|path| path.strip_suffix("/events"));
            if !bot.is_some_and(valid_segment) {
                return Err(request_denied("path"));
            }
        }
        if let Some(cursor) = &self.last_event_id {
            if cursor.is_empty()
                || !cursor.bytes().all(|byte| byte.is_ascii_digit())
                || cursor.parse::<i64>().is_err()
            {
                return Err(request_denied("lastEventId"));
            }
        }
        Ok(MAX_FRAME_BYTES)
    }
}

/// One scoped delivery on a paired daemon stream.
#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StreamFrame {
    connection_generation: ConnectionGeneration,
    sequence: u32,
    payload: StreamPayload,
}

#[derive(Debug, Serialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StreamPayload {
    Connected,
    Event {
        id: Option<String>,
        event: String,
        data: String,
    },
}

/// Stream paired events for a registered request.
#[tauri::command]
#[specta::specta]
pub(crate) async fn stream_daemon_events<R: Runtime>(
    webview: Webview<R>,
    proxy: State<'_, CurrentProxy>,
    handle: CancellationHandle,
    request: StreamRequest,
    frames: Channel<StreamFrame>,
) -> Result<JsonResponse, ShellError> {
    require_main(&webview)?;
    let proxy = proxy.get();
    proxy
        .run(&handle.scope, Some(handle.cancellation_id), async {
            let connection = proxy.paired_connection(&handle.scope)?;
            let max_bytes = request.validate()?;
            let outgoing =
                match paired_request(&webview, &proxy, connection, Method::GET, &request.path)
                    .await?
                {
                    ControlFlow::Continue(outgoing) => outgoing,
                    ControlFlow::Break(version) => {
                        return Ok(app_protocol_conflict(&handle.scope, version))
                    }
                };
            let mut outgoing = outgoing
                .header(ACCEPT, "text/event-stream")
                .header(CACHE_CONTROL, "no-store");
            if let Some(cursor) = request.last_event_id {
                outgoing = outgoing.header("last-event-id", cursor);
            }
            let mut response = outgoing.send().await.map_err(daemon_request_error)?;
            let status = response.status();
            let outcome = if status.is_success() {
                forward_events(&proxy, &handle, &frames, &mut response, max_bytes).await?;
                JsonOutcome::Empty
            } else if let Some(outcome) = immediate_outcome(status, false)? {
                outcome
            } else {
                let body = read_body(response, MAX_PROBLEM_BYTES, || {
                    invalid_stream("The Agent Daemon stream error exceeded the size limit")
                })
                .await?;
                decode_json_outcome(status, &body)
            };
            if let JsonOutcome::ProtocolMismatch { protocol_version } = &outcome {
                proxy.remember_protocol_conflict(*protocol_version);
            }
            Ok(JsonResponse {
                connection_generation: handle.scope.connection_generation,
                status: status.as_u16(),
                outcome,
            })
        })
        .await
}

/// Release the next frame only after the WebView has processed this delivery.
#[tauri::command]
#[specta::specta]
pub(crate) fn acknowledge_daemon_stream<R: Runtime>(
    webview: Webview<R>,
    proxy: State<'_, CurrentProxy>,
    handle: CancellationHandle,
    sequence: u32,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    let proxy = proxy.get();
    let mut requests = proxy.requests();
    proxy.paired_connection(&handle.scope)?;
    let request = requests.get_mut(&handle).ok_or_else(request_cancelled)?;
    if let Some((_, acknowledge)) = request
        .pending_frame
        .take_if(|(pending, _)| *pending == sequence)
    {
        let _ = acknowledge.send(());
    }
    Ok(())
}

async fn forward_events(
    proxy: &Proxy,
    handle: &CancellationHandle,
    frames: &Channel<StreamFrame>,
    response: &mut Response,
    max_bytes: usize,
) -> Result<(), ShellError> {
    let event_stream = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/event-stream"));
    if !event_stream {
        return Err(invalid_stream(
            "The Agent Daemon did not return an event stream",
        ));
    }
    let mut sequence: u32 = 0;
    deliver(proxy, handle, frames, sequence, StreamPayload::Connected).await?;
    let mut decoder = SseDecoder::new(max_bytes);
    while let Some(chunk) = response.chunk().await.map_err(daemon_request_error)? {
        for &byte in &chunk {
            if let Some(SseFrame::Event { id, event, data }) = decoder.push(byte)? {
                sequence = sequence.checked_add(1).ok_or_else(|| {
                    invalid_stream("The Agent Daemon stream exceeded the frame count limit")
                })?;
                deliver(
                    proxy,
                    handle,
                    frames,
                    sequence,
                    StreamPayload::Event { id, event, data },
                )
                .await?;
            }
        }
    }
    Ok(())
}

async fn deliver(
    proxy: &Proxy,
    handle: &CancellationHandle,
    frames: &Channel<StreamFrame>,
    sequence: u32,
    payload: StreamPayload,
) -> Result<(), ShellError> {
    let (acknowledge, received) = oneshot::channel();
    {
        let mut requests = proxy.requests();
        proxy.require_current(Some(&handle.scope))?;
        let request = requests.get_mut(handle).ok_or_else(request_cancelled)?;
        if request.token.is_cancelled() {
            return Err(request_cancelled());
        }
        request.pending_frame = Some((sequence, acknowledge));
        frames
            .send(StreamFrame {
                connection_generation: handle.scope.connection_generation,
                sequence,
                payload,
            })
            .map_err(|_| request_cancelled())?;
    }
    // Channel::send queues work in Tauri. Wait for the receiving end before reading
    // or decoding any more events. Proxy::run drops this wait on abort or retirement.
    received.await.map_err(|_| request_cancelled())
}

fn invalid_stream(message: &'static str) -> ShellError {
    ShellError::new(ShellProblem::ShellDaemonResponseInvalid, message)
}
