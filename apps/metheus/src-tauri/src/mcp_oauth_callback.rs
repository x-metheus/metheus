//! One-shot OAuth redirects from the system browser to the Desktop App.

use std::collections::HashMap;
use std::convert::Infallible;
use std::future;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use http_body_util::Full;
use hyper::body::{Body, Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{header, Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use metheus_protocol::ShellProblem::{
    ShellCommandFailed, ShellMcpCallbackFailed, ShellMcpCallbackLimit,
};
use serde::Serialize;
use tauri::State;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::{self, Instant};
use url::form_urlencoded;
use uuid::Uuid;

use crate::shell_error::ShellError;

const CALLBACK_PATH: &str = "/mcp/oauth/callback";
const CALLBACK_LIFETIME: Duration = Duration::from_secs(10 * 60);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING_CALLBACKS: usize = 8;
const MAX_QUERY_BYTES: usize = 8 * 1024;
const MAX_HTTP_BUFFER_BYTES: usize = 16 * 1024;
const COMPLETION_PAGE: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
    <title>Return to Metheus</title><h1>Return to Metheus</h1>\
    <p>The browser response was received. You can close this tab and check the result in Metheus.</p></html>";

type CallbackResult = Result<String, ShellError>;

fn registry_unavailable() -> ShellError {
    ShellError::new(
        ShellCommandFailed,
        "The MCP authorization callback registry is unavailable",
    )
}

struct PendingCallback {
    result: Option<oneshot::Receiver<CallbackResult>>,
    // Dropping an entry also wakes the task and releases its listener.
    _cancel: oneshot::Sender<()>,
}

/// The App's in-memory registry of pending callback attempts.
#[derive(Default)]
pub(super) struct McpOauthCallbacks {
    pending: Arc<Mutex<HashMap<Uuid, PendingCallback>>>,
}

/// A handle for IPC and the redirect URI that can be sent to the provider.
#[derive(Debug, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct PreparedCallback {
    id: Uuid,
    redirect_uri: String,
}

/// Bind the ephemeral loopback port before handing its redirect URI to the caller.
///
/// # Errors
/// Returns an error when the listener cannot start or the pending attempt limit is reached.
#[tauri::command]
#[specta::specta]
pub(super) async fn prepare_mcp_oauth_callback(
    callbacks: State<'_, McpOauthCallbacks>,
) -> Result<PreparedCallback, ShellError> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| {
            ShellError::new(
                ShellMcpCallbackFailed,
                "Could not start the MCP authorization callback listener",
            )
            .detail(error)
        })?;
    let authority = listener
        .local_addr()
        .map_err(|error| {
            ShellError::new(
                ShellMcpCallbackFailed,
                "Could not determine the MCP authorization callback address",
            )
            .detail(error)
        })?
        .to_string();
    let redirect_uri = format!("http://{authority}{CALLBACK_PATH}");
    let id = Uuid::new_v4();
    let (result, received) = oneshot::channel();
    let (cancel, mut cancelled) = oneshot::channel();

    {
        let mut pending = callbacks
            .pending
            .lock()
            .map_err(|_| registry_unavailable())?;
        if pending.len() >= MAX_PENDING_CALLBACKS {
            return Err(ShellError::new(
                ShellMcpCallbackLimit,
                "Too many pending MCP authorizations",
            ));
        }
        pending.insert(
            id,
            PendingCallback {
                result: Some(received),
                _cancel: cancel,
            },
        );
    }

    let pending = Arc::downgrade(&callbacks.pending);
    let deadline = Instant::now() + CALLBACK_LIFETIME;
    tauri::async_runtime::spawn(async move {
        let outcome = tokio::select! {
            biased;
            _ = &mut cancelled => return,
            outcome = time::timeout_at(deadline, wait_for_callback(listener, &authority)) => {
                outcome.unwrap_or_else(|_| Err(ShellError::new(ShellMcpCallbackFailed, "MCP authorization timed out")))
            }
        };
        let _ = result.send(outcome);

        // A fast redirect can arrive before the App invokes receive. Retain its
        // result until that command claims it, the App cancels, or the attempt expires.
        tokio::select! {
            _ = cancelled => {},
            _ = time::sleep_until(deadline) => {
                if let Some(pending) = pending.upgrade() {
                    if let Ok(mut pending) = pending.lock() {
                        pending.remove(&id);
                    }
                }
            }
        }
    });

    Ok(PreparedCallback { id, redirect_uri })
}

/// Return the original query without its leading `?`, for daemon validation over pairing.
///
/// # Errors
/// An unknown, cancelled, expired, or already claimed attempt returns a coded problem.
#[tauri::command]
#[specta::specta]
pub(super) async fn receive_mcp_oauth_callback(
    id: Uuid,
    callbacks: State<'_, McpOauthCallbacks>,
) -> Result<String, ShellError> {
    let received = callbacks
        .pending
        .lock()
        .map_err(|_| registry_unavailable())?
        .get_mut(&id)
        .and_then(|callback| callback.result.take())
        .ok_or_else(|| {
            ShellError::new(
                ShellMcpCallbackFailed,
                "The MCP authorization callback is no longer available",
            )
        })?;
    let result = received.await;
    let attempt = callbacks
        .pending
        .lock()
        .map_err(|_| registry_unavailable())?
        .remove(&id);
    match result {
        Ok(Ok(query)) if attempt.is_some() => Ok(query),
        Ok(Err(error)) => Err(error),
        _ => Err(ShellError::new(
            ShellMcpCallbackFailed,
            "MCP authorization was cancelled or expired",
        )),
    }
}

/// Stop the listener and discard any unread response for the attempt.
#[tauri::command]
#[specta::specta]
pub(super) fn cancel_mcp_oauth_callback(
    id: Uuid,
    callbacks: State<'_, McpOauthCallbacks>,
) -> Result<(), ShellError> {
    callbacks
        .pending
        .lock()
        .map_err(|_| registry_unavailable())?
        .remove(&id);
    Ok(())
}

async fn wait_for_callback(listener: TcpListener, authority: &str) -> CallbackResult {
    loop {
        let (stream, _) = listener.accept().await.map_err(|error| {
            ShellError::new(
                ShellMcpCallbackFailed,
                "Could not receive the MCP authorization callback",
            )
            .detail(error)
        })?;
        if let Some(query) = serve_request(stream, authority).await {
            return Ok(query);
        }
    }
}

async fn serve_request(stream: TcpStream, authority: &str) -> Option<String> {
    let received = OnceLock::new();
    let service = service_fn(|request: Request<Incoming>| {
        let mut response = Response::new(Full::default());
        match callback_query(&request, authority).filter(|_| request.body().is_end_stream()) {
            Some(query) if received.set(query.to_owned()).is_ok() => {
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("text/html; charset=utf-8"),
                );
                *response.body_mut() = Full::new(Bytes::from_static(COMPLETION_PAGE.as_bytes()));
            }
            _ => *response.status_mut() = StatusCode::BAD_REQUEST,
        }
        let headers = response.headers_mut();
        headers.insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        headers.insert(
            header::REFERRER_POLICY,
            header::HeaderValue::from_static("no-referrer"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            header::HeaderValue::from_static(
                "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
            ),
        );
        future::ready(Ok::<_, Infallible>(response))
    });
    let connection = http1::Builder::new()
        .keep_alive(false)
        .header_read_timeout(None)
        .max_buf_size(MAX_HTTP_BUFFER_BYTES)
        .serve_connection(TokioIo::new(stream), service);
    // A valid callback still counts if the browser disconnects before reading the page.
    let _ = time::timeout(CONNECTION_TIMEOUT, connection).await;
    received.into_inner()
}

fn callback_query<'a, B>(request: &'a Request<B>, authority: &str) -> Option<&'a str> {
    let uri = request.uri();
    if request.method() != Method::GET
        || uri.scheme().is_some()
        || uri.authority().is_some()
        || uri.path() != CALLBACK_PATH
    {
        return None;
    }
    let mut hosts = request.headers().get_all(header::HOST).iter();
    if hosts.next()?.as_bytes() != authority.as_bytes() || hosts.next().is_some() {
        return None;
    }
    let query = uri.query()?;
    if query.len() > MAX_QUERY_BYTES || !valid_percent_encoding(query.as_bytes()) {
        return None;
    }

    // Check the expected shape here. The Agent Daemon verifies the state and issuer.
    let (mut state, mut code, mut error, mut issuer) = (false, false, false, false);
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        let present = match key.as_ref() {
            "state" => &mut state,
            "code" => &mut code,
            "error" => &mut error,
            "iss" => &mut issuer,
            _ => continue,
        };
        if *present || value.is_empty() || !value.bytes().all(|byte| matches!(byte, b' '..=b'~')) {
            return None;
        }
        *present = true;
    }
    (state && code != error).then_some(query)
}

fn valid_percent_encoding(query: &[u8]) -> bool {
    query
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'%')
        .all(|(index, _)| {
            query
                .get(index + 1..index + 3)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTHORITY: &str = "127.0.0.1:45678";

    fn request(method: Method, target: &str, host: &str) -> Request<()> {
        Request::builder()
            .method(method)
            .uri(target)
            .header(header::HOST, host)
            .body(())
            .expect("callback request fixture")
    }

    #[test]
    fn accepts_success_and_denial_without_reserializing_the_query() {
        for query in [
            "code=a%2bb%25&state=state&iss=https%3A%2F%2Fissuer.example",
            "error=access_denied&state=state&error_description=User+declined",
        ] {
            let request = request(Method::GET, &format!("{CALLBACK_PATH}?{query}"), AUTHORITY);
            assert_eq!(callback_query(&request, AUTHORITY), Some(query));
        }
    }

    #[test]
    fn rejects_requests_outside_the_exact_redirect_address() {
        let target = format!("{CALLBACK_PATH}?code=c&state=s");
        for request in [
            request(Method::POST, &target, AUTHORITY),
            request(Method::GET, &target, "localhost:45678"),
            request(Method::GET, &target, "127.0.0.1:45679"),
            request(
                Method::GET,
                "/mcp/oauth/callback/?code=c&state=s",
                AUTHORITY,
            ),
            request(
                Method::GET,
                &format!("http://{AUTHORITY}{target}"),
                AUTHORITY,
            ),
        ] {
            assert!(callback_query(&request, AUTHORITY).is_none());
        }
        let mut request = request(Method::GET, &target, AUTHORITY);
        request
            .headers_mut()
            .append(header::HOST, header::HeaderValue::from_static(AUTHORITY));
        assert!(callback_query(&request, AUTHORITY).is_none());
    }

    #[test]
    fn rejects_incomplete_ambiguous_or_oversized_queries() {
        let oversized = format!("state=s&code={}", "a".repeat(MAX_QUERY_BYTES));
        for query in [
            "code=c",
            "state=s",
            "state=s&code=",
            "state=s&code=c&error=access_denied",
            "state=s&code=c&%63ode=d",
            "state=s&state=other&code=c",
            "state=s&code=c&iss=one&iss=two",
            "state=s&code=%0A",
            "state=s&code=%2",
            &oversized,
        ] {
            let request = request(Method::GET, &format!("{CALLBACK_PATH}?{query}"), AUTHORITY);
            assert_eq!(callback_query(&request, AUTHORITY), None);
        }
    }
}
