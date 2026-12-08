//! Shared native TLS root-store cache, HTTP client builders, bounded body reading, and SSE decoder.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use metheus_protocol::ShellProblem::ShellDaemonResponseInvalid;
use reqwest::{Client, ClientBuilder, Response};
use rustls::RootCertStore;

use crate::shell_error::ShellError;

static NATIVE_ROOTS: LazyLock<RootCertStore> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    roots
});

/// Returns the process-wide cached OS root certificate store.
pub(super) fn native_roots() -> &'static RootCertStore {
    LazyLock::force(&NATIVE_ROOTS)
}

/// Loads the process-wide OS root certificate store off the async executor on first access.
pub(super) async fn native_roots_async() -> Result<&'static RootCertStore, tauri::Error> {
    match LazyLock::get(&NATIVE_ROOTS) {
        Some(roots) => Ok(roots),
        None => tauri::async_runtime::spawn_blocking(native_roots).await,
    }
}

/// Builds a hardened `reqwest::ClientBuilder` backed by Rustls with proxies and redirects disabled.
pub(super) fn client_builder(roots: RootCertStore) -> Result<ClientBuilder, rustls::Error> {
    // Reqwest needs an explicit crypto provider even when the requests use HTTP.
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none()))
}

/// Builds an HTTPS-only client using the cached OS root certificates.
pub(super) fn https_client(
    connect_timeout: Duration,
) -> Result<Client, Box<dyn std::error::Error + Send + Sync>> {
    Ok(client_builder(native_roots().clone())?
        .https_only(true)
        .connect_timeout(connect_timeout)
        .build()?)
}

/// Streams a response body into `buffer`, rejecting bodies larger than `limit` bytes.
pub(super) async fn read_bounded_into<E>(
    response: &mut Response,
    buffer: &mut Vec<u8>,
    limit: usize,
    on_error: impl FnOnce(reqwest::Error) -> E,
    on_too_large: impl FnOnce() -> E,
) -> Result<(), E> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(on_too_large());
    }
    let mut on_error = Some(on_error);
    let mut on_too_large = Some(on_too_large);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| on_error.take().expect("single error")(error))?
    {
        if chunk.len() > limit.saturating_sub(buffer.len()) {
            return Err(on_too_large.take().expect("single size failure")());
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(())
}

/// A decoded Server-Sent Events frame or comment keepalive.
pub(super) enum SseFrame {
    Keepalive,
    Event {
        id: Option<String>,
        event: String,
        data: String,
    },
}

/// Streaming byte-by-byte Server-Sent Events decoder with UTF-8, CRLF, BOM, and size enforcement.
pub(super) struct SseDecoder {
    max_frame_bytes: usize,
    line: Vec<u8>,
    skip_lf: bool,
    seen_first_line: bool,
    seen_comment: bool,
    frame_bytes: usize,
    id: Option<String>,
    event: Option<String>,
    data: Option<String>,
}

impl SseDecoder {
    pub(super) fn new(max_frame_bytes: usize) -> Self {
        Self {
            max_frame_bytes,
            line: Vec::new(),
            skip_lf: false,
            seen_first_line: false,
            seen_comment: false,
            frame_bytes: 0,
            id: None,
            event: None,
            data: None,
        }
    }

    pub(super) fn push(&mut self, byte: u8) -> Result<Option<SseFrame>, ShellError> {
        if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
            return Ok(None);
        }
        self.frame_bytes += 1;
        if self.frame_bytes > self.max_frame_bytes {
            return Err(ShellError::new(
                ShellDaemonResponseInvalid,
                "The Agent Daemon stream frame exceeded the size limit",
            ));
        }
        if !matches!(byte, b'\r' | b'\n') {
            self.line.push(byte);
            return Ok(None);
        }
        self.skip_lf = byte == b'\r';
        let line = std::str::from_utf8(&self.line).map_err(|_| {
            ShellError::new(
                ShellDaemonResponseInvalid,
                "The Agent Daemon stream frame was not UTF-8",
            )
        })?;
        let line = if std::mem::replace(&mut self.seen_first_line, true) {
            line
        } else {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            self.line.clear();
            self.frame_bytes = 0;
            let comment = std::mem::take(&mut self.seen_comment);
            let id = self.id.take();
            let event = self.event.take().filter(|event| !event.is_empty());
            if let Some(data) = self.data.take() {
                return Ok(Some(SseFrame::Event {
                    id,
                    event: event.unwrap_or_else(|| "message".into()),
                    data,
                }));
            }
            return Ok(comment.then_some(SseFrame::Keepalive));
        }
        if line.starts_with(':') {
            self.seen_comment = true;
            self.line.clear();
            return Ok(None);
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
