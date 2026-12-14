//! The WebView supplies a Bot id, never a URL, credential or socket address.

use std::ops::ControlFlow;

use metheus_protocol::{ShellProblem, RFB_UPGRADE};
use reqwest::{header, Method, StatusCode, Version};
use tauri::{
    ipc::{Channel, InvokeResponseBody, IpcResponse},
    Runtime, State, Webview,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
};

use super::{
    app_protocol_conflict, daemon_request_error, decode_json_outcome, immediate_outcome,
    paired_request, read_body, request_cancelled, request_denied, require_main, CurrentProxy,
    JsonOutcome, JsonResponse, Proxy, MAX_PROBLEM_BYTES,
};
use crate::{connection_ipc::CancellationHandle, shell_error::ShellError};

const CHUNK: usize = 64 * 1024;

// Vec<u8> alone would serialize each framebuffer byte as a JSON number.
pub(crate) struct ScreenBytes(Vec<u8>);

impl IpcResponse for ScreenBytes {
    fn body(self) -> tauri::Result<InvokeResponseBody> {
        Ok(InvokeResponseBody::Raw(self.0))
    }
}

impl specta::Type for ScreenBytes {
    fn definition(_: &mut specta::Types) -> specta::datatype::DataType {
        specta_typescript::define("ArrayBuffer").into()
    }
}

pub(super) struct Write {
    bytes: Vec<u8>,
    written: oneshot::Sender<()>,
}

#[derive(serde::Deserialize, specta::Type)]
pub(crate) struct ScreenGrant {
    connection: uuid::Uuid,
    revision: uuid::Uuid,
}

/// Stream raw RFB chunks. Acknowledge each chunk with acknowledgeDaemonStream
/// on the same handle, using consecutive sequence numbers starting at zero.
#[tauri::command]
#[specta::specta]
pub(crate) async fn watch_bot_screen<R: Runtime>(
    webview: Webview<R>,
    proxy: State<'_, CurrentProxy>,
    handle: CancellationHandle,
    bot: String,
    grant: Option<ScreenGrant>,
    frames: Channel<ScreenBytes>,
) -> Result<JsonResponse, ShellError> {
    require_main(&webview)?;
    let proxy = proxy.get();
    proxy
        .run(&handle.scope, Some(handle.cancellation_id), async {
            let connection = proxy.paired_connection(&handle.scope)?;
            let bot = uuid::Uuid::parse_str(&bot).map_err(|_| request_denied("bot"))?;
            let path = match grant {
                Some(ScreenGrant {
                    connection,
                    revision,
                }) => format!(
                    "/bots/{bot}/computer/watch?connection={connection}&revision={revision}"
                ),
                None => format!("/bots/{bot}/computer/watch"),
            };
            let request =
                match paired_request(&webview, &proxy, connection, Method::GET, &path).await? {
                    ControlFlow::Continue(request) => request,
                    ControlFlow::Break(version) => {
                        return Ok(app_protocol_conflict(&handle.scope, version))
                    }
                };
            let response = request
                .version(Version::HTTP_11)
                .header(header::CONNECTION, "upgrade")
                .header(header::UPGRADE, RFB_UPGRADE)
                .send()
                .await
                .map_err(daemon_request_error)?;
            let status = response.status();
            let outcome = if status == StatusCode::SWITCHING_PROTOCOLS
                && response
                    .headers()
                    .get(header::UPGRADE)
                    .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(RFB_UPGRADE.as_bytes()))
            {
                let stream = response.upgrade().await.map_err(daemon_request_error)?;
                relay(&proxy, &handle, &frames, stream).await?;
                JsonOutcome::Empty
            } else if status.is_success() || status.is_informational() {
                // Never buffer a non-upgraded stream.
                return Err(ShellError::new(
                    ShellProblem::ShellDaemonResponseInvalid,
                    "Expected a Bot Screen upgrade",
                ));
            } else if let Some(outcome) = immediate_outcome(status, false)? {
                outcome
            } else {
                let body = read_body(response, MAX_PROBLEM_BYTES, || {
                    ShellError::new(
                        ShellProblem::ShellDaemonResponseInvalid,
                        "Bot Screen error exceeded the size limit",
                    )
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

async fn relay(
    proxy: &Proxy,
    handle: &CancellationHandle,
    frames: &Channel<ScreenBytes>,
    stream: reqwest::Upgraded,
) -> Result<(), ShellError> {
    let (send, mut writes) = mpsc::channel::<Write>(1);
    proxy
        .requests()
        .get_mut(handle)
        .ok_or_else(request_cancelled)?
        .screen_writer = Some(send);
    let (mut reader, mut writer) = tokio::io::split(stream);
    // Keep writes live while waiting for a WebView acknowledgment, and drop
    // both halves together on cancellation, generation change or disconnect.
    let receive = async {
        let mut bytes = vec![0; CHUNK];
        let mut sequence = 0u32;
        loop {
            let n = reader.read(&mut bytes).await.map_err(disconnected)?;
            if n == 0 {
                return Ok(());
            }
            proxy
                .deliver(handle, frames, sequence, ScreenBytes(bytes[..n].to_vec()))
                .await?;
            sequence = sequence.wrapping_add(1);
        }
    };
    let transmit = async {
        while let Some(write) = writes.recv().await {
            writer.write_all(&write.bytes).await.map_err(disconnected)?;
            let _ = write.written.send(());
        }
        Ok(())
    };
    tokio::select! {
        result = receive => result,
        result = transmit => result,
    }
}

fn disconnected(error: std::io::Error) -> ShellError {
    ShellError::new(
        ShellProblem::ShellDaemonUnreachable,
        "Bot Screen disconnected",
    )
    .detail(error)
}

/// Send up to 64 KiB of RFB protocol bytes. Await each write before sending the next.
#[tauri::command]
#[specta::specta]
pub(crate) async fn write_bot_screen<R: Runtime>(
    webview: Webview<R>,
    proxy: State<'_, CurrentProxy>,
    handle: CancellationHandle,
    bytes: Vec<u8>,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    if bytes.is_empty() || bytes.len() > CHUNK {
        return Err(request_denied("bytes"));
    }
    let proxy = proxy.get();
    let (written, done) = oneshot::channel();
    {
        let requests = proxy.requests();
        proxy.paired_connection(&handle.scope)?;
        let writer = requests
            .get(&handle)
            .filter(|request| !request.token.is_cancelled())
            .and_then(|request| request.screen_writer.as_ref())
            .ok_or_else(request_cancelled)?;
        writer
            .try_send(Write { bytes, written })
            .map_err(|_| request_denied("bytes"))?;
    }
    done.await.map_err(|_| request_cancelled())?;
    proxy.require_current(Some(&handle.scope))
}
