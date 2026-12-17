use std::{io, sync::Arc, time::Duration};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use metheus_protocol::library::{UploadReceipt, UploadTarget};
use reqwest::{header::CONTENT_LENGTH, Body, RequestBuilder};
use tauri::ipc::Channel;
use tokio::sync::oneshot;

use super::*;
use crate::connection_ipc::CancellationHandle;

const CHUNK_BYTES: u32 = 64 * 1024;

#[derive(Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AttachmentUpload {
    bot_id: Uuid,
    target: UploadTarget,
    idempotency_key: Uuid,
    filename: String,
    byte_size: u32,
}

impl AttachmentUpload {
    pub(super) fn path(&self) -> Result<String, ShellError> {
        let name = &self.filename;
        let (stem, extension) = name
            .rsplit_once('.')
            .ok_or_else(|| request_denied("filename"))?;
        if name.len() > 255
            || name.trim() != name
            || name.contains(['/', '\\', ':'])
            || name.chars().any(char::is_control)
            || stem.trim_matches(['.', ' ']).is_empty()
            || extension.is_empty()
        {
            return Err(request_denied("filename"));
        }
        let limit = match extension.to_ascii_lowercase().as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" => MAX_IMAGE_BYTES,
            _ => MAX_DOCUMENT_BYTES,
        };
        if self.byte_size as usize > limit {
            return Err(too_large(limit));
        }
        let target = match self.target {
            UploadTarget::Chat => "chat",
            UploadTarget::Library => "library",
        };
        Ok(format!("/bots/{}/uploads?target={target}", self.bot_id))
    }

    pub(super) fn with_body(&self, request: RequestBuilder, body: Body) -> RequestBuilder {
        request
            .header("Idempotency-Key", self.idempotency_key.to_string())
            .header(
                "X-Metheus-Filename",
                URL_SAFE_NO_PAD.encode(self.filename.as_bytes()),
            )
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_LENGTH, self.byte_size)
            .timeout(Duration::from_secs(300))
            .body(body)
    }
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UploadChunkRequest {
    connection_generation: ConnectionGeneration,
    offset: u32,
    length: u32,
}

pub(crate) struct PendingChunk {
    offset: u32,
    length: u32,
    send: oneshot::Sender<Vec<u8>>,
}

// Pull exactly one slice as the HTTP transport becomes writable. Dropping the
// active cancellation registration also closes any pending slice request.
fn upload_body(
    proxy: Arc<Proxy>,
    handle: CancellationHandle,
    chunks: Channel<UploadChunkRequest>,
    size: u32,
) -> Body {
    Body::wrap_stream(futures_util::stream::try_unfold(
        (proxy, handle, chunks, 0),
        move |(proxy, handle, chunks, offset)| async move {
            if offset == size {
                return Ok::<_, io::Error>(None);
            }
            let length = (size - offset).min(CHUNK_BYTES);
            let (send, receive) = oneshot::channel();
            let closed = || io::Error::from(io::ErrorKind::BrokenPipe);
            {
                let mut requests = proxy.requests();
                let active = requests
                    .get_mut(&handle)
                    .filter(|active| !active.token.is_cancelled())
                    .ok_or_else(closed)?;
                active.upload_chunk = Some(PendingChunk {
                    offset,
                    length,
                    send,
                });
                chunks
                    .send(UploadChunkRequest {
                        connection_generation: handle.scope.connection_generation,
                        offset,
                        length,
                    })
                    .map_err(|_| closed())?;
            }
            let bytes = receive.await.map_err(|_| closed())?;
            Ok(Some((bytes, (proxy, handle, chunks, offset + length))))
        },
    ))
}

/// Upload a File in response to bounded slice requests on the registered handle.
#[tauri::command]
#[specta::specta]
pub(crate) async fn upload_daemon_attachment<R: Runtime>(
    webview: Webview<R>,
    handle: CancellationHandle,
    request: AttachmentUpload,
    chunks: Channel<UploadChunkRequest>,
) -> Result<AttachmentResponse<UploadReceipt>, ShellError> {
    require_main(&webview)?;
    let proxy = webview.state::<CurrentProxy>().get();
    let body = upload_body(proxy.clone(), handle.clone(), chunks, request.byte_size);
    fetch_attachment(
        &webview,
        &proxy,
        &handle.scope,
        Some(handle.cancellation_id),
        Transfer::Upload(&request, body),
        |response, _| async {
            let invalid = || {
                ShellError::new(
                    ShellProblem::ShellDaemonResponseInvalid,
                    "Invalid upload receipt",
                )
            };
            let bytes = read_body(response, MAX_PROBLEM_BYTES, invalid).await?;
            let receipt: UploadReceipt = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            if receipt.byte_size != request.byte_size
                || receipt.filename != request.filename
                || receipt.document_id.is_some() != (request.target == UploadTarget::Library)
            {
                return Err(invalid());
            }
            Ok(receipt)
        },
    )
    .await
}

/// Supply only the current requested slice of the original file.
#[tauri::command]
#[specta::specta]
pub(crate) fn write_daemon_upload_chunk<R: Runtime>(
    webview: Webview<R>,
    handle: CancellationHandle,
    offset: u32,
    bytes: Vec<u8>,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    let proxy = webview.state::<CurrentProxy>().get();
    let mut requests = proxy.requests();
    proxy.paired_connection(&handle.scope)?;
    let active = requests
        .get_mut(&handle)
        .filter(|active| !active.token.is_cancelled())
        .ok_or_else(request_cancelled)?;
    let pending = active
        .upload_chunk
        .take()
        .ok_or_else(|| request_denied("offset"))?;
    if pending.offset != offset || bytes.len() != pending.length as usize {
        return Err(request_denied("bytes"));
    }
    pending.send.send(bytes).map_err(|_| request_cancelled())
}
