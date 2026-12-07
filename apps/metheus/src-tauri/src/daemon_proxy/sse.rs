use reqwest::header::{ACCEPT, CACHE_CONTROL, CONTENT_TYPE};
use reqwest::{Method, Response};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{ipc::Channel, Runtime, State, Webview};
use tokio::sync::oneshot;

use super::{
    daemon_request_error, decode_json_outcome, immediate_outcome, paired_request,
    request_cancelled, request_denied, require_main, valid_segment, CurrentProxy, JsonOutcome,
    JsonResponse, Proxy,
};
use crate::connection_ipc::{CancellationHandle, ConnectionGeneration};
use crate::shell_error::ShellError;
use metheus_protocol::ShellProblem;

// Bound incomplete frames as well as frames waiting to cross IPC. Leave headroom for
// timeline items that contain full messages or Bot Cards.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_PROBLEM_BYTES: usize = 64 * 1024;

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StreamRequest {
    path: String,
    last_event_id: Option<String>,
}

impl StreamRequest {
    fn validate(&self) -> Result<(), ShellError> {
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
        Ok(())
    }
}

/// One delivery on a Conversation or Conversation Sync stream.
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

/// Stream Conversation or Conversation Sync events for a registered request.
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
            request.validate()?;
            let mut outgoing =
                paired_request(&webview, &proxy, connection, Method::GET, &request.path)
                    .await?
                    .header(ACCEPT, "text/event-stream")
                    .header(CACHE_CONTROL, "no-store");
            if let Some(cursor) = request.last_event_id {
                outgoing = outgoing.header("last-event-id", cursor);
            }
            let mut response = outgoing.send().await.map_err(daemon_request_error)?;
            let status = response.status();
            let outcome = if status.is_success() {
                forward_events(&proxy, &handle, &frames, &mut response).await?;
                JsonOutcome::Empty
            } else if let Some(outcome) = immediate_outcome(status, false)? {
                outcome
            } else {
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(daemon_request_error)? {
                    if body.len() + chunk.len() > MAX_PROBLEM_BYTES {
                        return Err(invalid_stream(
                            "The Agent Daemon stream error exceeded the size limit",
                        ));
                    }
                    body.extend_from_slice(&chunk);
                }
                decode_json_outcome(status, &body)
            };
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
    let mut requests = proxy.requests()?;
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
    let mut decoder = SseDecoder::default();
    while let Some(chunk) = response.chunk().await.map_err(daemon_request_error)? {
        for &byte in &chunk {
            if let Some(event) = decoder.push(byte)? {
                sequence = sequence.checked_add(1).ok_or_else(|| {
                    invalid_stream("The Agent Daemon stream exceeded the frame count limit")
                })?;
                deliver(proxy, handle, frames, sequence, event).await?;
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
        let mut requests = proxy.requests()?;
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

#[derive(Default)]
struct SseDecoder {
    line: Vec<u8>,
    skip_lf: bool,
    seen_first_line: bool,
    frame_bytes: usize,
    id: Option<String>,
    event: Option<String>,
    data: Option<String>,
}

impl SseDecoder {
    fn push(&mut self, byte: u8) -> Result<Option<StreamPayload>, ShellError> {
        if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
            return Ok(None);
        }
        self.frame_bytes += 1;
        if self.frame_bytes > MAX_FRAME_BYTES {
            return Err(invalid_stream(
                "The Agent Daemon stream frame exceeded the size limit",
            ));
        }
        if !matches!(byte, b'\r' | b'\n') {
            self.line.push(byte);
            return Ok(None);
        }
        self.skip_lf = byte == b'\r';
        let line = std::str::from_utf8(&self.line)
            .map_err(|_| invalid_stream("The Agent Daemon stream frame was not UTF-8"))?;
        let line = if std::mem::replace(&mut self.seen_first_line, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            self.line.clear();
            self.frame_bytes = 0;
            let id = self.id.take();
            let event = self.event.take().filter(|event| !event.is_empty());
            return Ok(self.data.take().map(|data| StreamPayload::Event {
                id,
                event: event.unwrap_or_else(|| "message".into()),
                data,
            }));
        }
        let (field, value) = line.split_once(':').map_or((line, ""), |(field, value)| {
            (field, value.strip_prefix(' ').unwrap_or(value))
        });
        match field {
            "id" if !value.contains('\0') => self.id = Some(value.into()),
            "event" => self.event = Some(value.into()),
            "data" => {
                if let Some(data) = &mut self.data {
                    data.push('\n');
                    data.push_str(value);
                } else {
                    self.data = Some(value.into());
                }
            }
            _ => {}
        }
        self.line.clear();
        Ok(None)
    }
}

fn invalid_stream(message: &'static str) -> ShellError {
    ShellError::new(ShellProblem::ShellDaemonResponseInvalid, message)
}
