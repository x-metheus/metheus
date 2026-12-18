//! Restricted native transport for desktop Agent Daemon requests.

use std::collections::{hash_map::Entry, HashMap};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::{fmt, future::Future, time::Duration};

use metheus_protocol::{
    accepts_daemon, diagnostics::DaemonDiagnostics, Problem, ProblemBody, ProblemKind, ShellProblem,
};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use specta::Type;
use tauri::{Manager, Runtime, State, Webview};
use tokio::sync::{oneshot, OnceCell};
use tokio_util::sync::CancellationToken;

use crate::agent_daemon::{daemon_request_error, probe_remote_health, LocalDaemon};
use crate::connection::is_daemon_update_request;
use crate::connection_ipc::{
    CancellationHandle, CancellationId, ConnectionGeneration, ConnectionScope,
};
use crate::http::{read_bounded_into, remote_client, ReadBoundedError};
use crate::{shell_error::ShellError, Connection};

pub(super) mod attachments;
pub(super) mod opened_files;
pub(super) mod screen;
pub(super) mod sse;

const MAX_PROBLEM_BYTES: usize = 64 * 1024;
const MAX_DIAGNOSTICS_BYTES: usize = 64 * 1024;
const MAX_SCREEN_RESPONSE_BYTES: usize = 64 * 1024;

/// In-flight commands keep the exact proxy they started with, even after publication.
pub(super) struct CurrentProxy(RwLock<Arc<Proxy>>);

impl CurrentProxy {
    pub(super) fn new(proxy: Proxy) -> Self {
        Self(RwLock::new(Arc::new(proxy)))
    }

    pub(super) fn get(&self) -> Arc<Proxy> {
        Arc::clone(&self.0.read().expect("current proxy lock poisoned"))
    }

    pub(super) fn replace(&self, next: Proxy) {
        let mut current = self.0.write().expect("current proxy lock poisoned");
        current.retire();
        *current = Arc::new(next);
    }
}

pub(super) struct Proxy {
    pub(super) connection: Option<Connection>,
    pub(super) generation: ConnectionGeneration,
    remote: OnceCell<Client>,
    protocol_mismatch: Mutex<Option<PeerProtocolMismatch>>,
    retired: CancellationToken,
    opened_files: opened_files::OpenedFiles,
    requests: Mutex<HashMap<CancellationHandle, CancellableRequest>>,
}

#[derive(Clone, Copy)]
enum PeerProtocolMismatch {
    DaemonTooOld(u32),
    AppTooOld(u32),
}

struct CancellableRequest {
    token: CancellationToken,
    started: bool,
    pending_frame: Option<(u32, oneshot::Sender<()>)>,
    screen_writer: Option<tokio::sync::mpsc::Sender<screen::Write>>,
    upload_chunk: Option<attachments::upload::PendingChunk>,
}

struct ActiveCancellation<'a> {
    proxy: &'a Proxy,
    handle: CancellationHandle,
    token: CancellationToken,
}

impl Drop for ActiveCancellation<'_> {
    fn drop(&mut self) {
        self.proxy.requests().remove(&self.handle);
    }
}

impl Proxy {
    pub(super) fn new(connection: Option<Connection>, generation: ConnectionGeneration) -> Self {
        Self {
            connection,
            generation,
            remote: OnceCell::new(),
            protocol_mismatch: Mutex::new(None),
            retired: CancellationToken::new(),
            opened_files: opened_files::OpenedFiles::default(),
            requests: Mutex::new(HashMap::new()),
        }
    }

    /// Prevent further frame delivery and file writes, and cancel outstanding transport work.
    pub(super) fn retire(&self) {
        // Serialize retirement with Channel delivery and download writes.
        {
            let _requests = self.requests();
            self.retired.cancel();
        }
        self.opened_files.retire();
    }

    pub(super) fn require_generation(
        &self,
        generation: ConnectionGeneration,
    ) -> Result<(), ShellError> {
        if generation != self.generation {
            return Err(connection_changed());
        }
        self.require_current(None)
    }

    pub(super) fn require_current(
        &self,
        scope: Option<&ConnectionScope>,
    ) -> Result<(), ShellError> {
        if self.retired.is_cancelled()
            || scope.is_some_and(|scope| scope.connection_generation != self.generation)
        {
            return Err(connection_changed());
        }
        Ok(())
    }

    fn remember_protocol_conflict(&self, version: u32) {
        *self
            .protocol_mismatch
            .lock()
            .expect("proxy protocol lock poisoned") =
            Some(PeerProtocolMismatch::AppTooOld(version));
    }

    fn observe_remote_protocol(&self, version: u32) {
        let mut mismatch = self
            .protocol_mismatch
            .lock()
            .expect("proxy protocol lock poisoned");
        // The daemon's advertised version does not tell us its minimum client version.
        if !matches!(*mismatch, Some(PeerProtocolMismatch::AppTooOld(_))) {
            *mismatch =
                (!accepts_daemon(version)).then_some(PeerProtocolMismatch::DaemonTooOld(version));
        }
    }

    fn requests(&self) -> MutexGuard<'_, HashMap<CancellationHandle, CancellableRequest>> {
        self.requests.lock().expect("proxy requests lock poisoned")
    }

    fn register(&self, handle: CancellationHandle) -> Result<(), ShellError> {
        // Bound registrations that haven't yet been consumed by an IPC request.
        const MAX_CANCELLABLE_REQUESTS: usize = 256;
        let mut requests = self.requests();
        if requests.len() >= MAX_CANCELLABLE_REQUESTS {
            return Err(request_denied("cancellationId"));
        }
        match requests.entry(handle) {
            Entry::Vacant(entry) => {
                entry.insert(CancellableRequest {
                    token: self.retired.child_token(),
                    started: false,
                    pending_frame: None,
                    screen_writer: None,
                    upload_chunk: None,
                });
                Ok(())
            }
            Entry::Occupied(_) => Err(request_denied("cancellationId")),
        }
    }

    fn cancel(&self, handle: &CancellationHandle) {
        if let Entry::Occupied(entry) = self.requests().entry(handle.clone()) {
            entry.get().token.cancel();
            if !entry.get().started {
                entry.remove();
            }
        }
    }

    fn start(&self, handle: CancellationHandle) -> Result<ActiveCancellation<'_>, ShellError> {
        let mut requests = self.requests();
        let request = requests.get_mut(&handle).ok_or_else(request_cancelled)?;
        if request.started {
            return Err(request_denied("cancellationId"));
        }
        request.started = true;
        Ok(ActiveCancellation {
            proxy: self,
            handle,
            token: request.token.clone(),
        })
    }

    async fn run<T>(
        &self,
        scope: &ConnectionScope,
        cancellation_id: Option<CancellationId>,
        operation: impl Future<Output = Result<T, ShellError>>,
    ) -> Result<T, ShellError> {
        let cancellation = self.start_cancellation(scope, cancellation_id)?;
        let token = cancellation
            .as_ref()
            .map_or(&self.retired, |request| &request.token);
        self.run_until_cancelled(scope, token, operation).await
    }

    /// Channel::send queues work in Tauri. Allow a single unacknowledged
    /// delivery per stream. Proxy::run cancels the wait on abort or retirement.
    async fn deliver<T: tauri::ipc::IpcResponse>(
        &self,
        handle: &CancellationHandle,
        frames: &tauri::ipc::Channel<T>,
        sequence: u32,
        frame: T,
    ) -> Result<(), ShellError> {
        let (acknowledge, received) = oneshot::channel();
        {
            let mut requests = self.requests();
            self.require_current(Some(&handle.scope))?;
            let request = requests.get_mut(handle).ok_or_else(request_cancelled)?;
            if request.token.is_cancelled() {
                return Err(request_cancelled());
            }
            request.pending_frame = Some((sequence, acknowledge));
            frames.send(frame).map_err(|_| request_cancelled())?;
        }
        received.await.map_err(|_| request_cancelled())
    }

    fn start_cancellation(
        &self,
        scope: &ConnectionScope,
        cancellation_id: Option<CancellationId>,
    ) -> Result<Option<ActiveCancellation<'_>>, ShellError> {
        self.require_current(Some(scope))?;
        cancellation_id
            .map(|cancellation_id| {
                self.start(CancellationHandle {
                    scope: scope.clone(),
                    cancellation_id,
                })
            })
            .transpose()
    }

    async fn run_until_cancelled<T>(
        &self,
        scope: &ConnectionScope,
        token: &CancellationToken,
        operation: impl Future<Output = Result<T, ShellError>>,
    ) -> Result<T, ShellError> {
        let result = tokio::select! {
            biased;
            () = token.cancelled() => Err(request_cancelled()),
            result = operation => result,
        };
        self.require_current(Some(scope))?;
        result
    }

    async fn remote_client(&self) -> Result<&Client, ShellError> {
        self.remote
            .get_or_try_init(|| async {
                let client =
                    tauri::async_runtime::spawn_blocking(|| remote_client(Duration::from_secs(5)))
                        .await
                        .map_err(|error| {
                            ShellError::new(
                                ShellProblem::ShellCommandFailed,
                                "Could not start the remote Agent Daemon client",
                            )
                            .detail(error)
                        })?;
                client.map_err(|error| {
                    ShellError::new(
                        ShellProblem::ShellDaemonUnreachable,
                        "Could not create the remote Agent Daemon client",
                    )
                    .detail(error)
                })
            })
            .await
    }

    pub(super) fn paired_connection(
        &self,
        scope: &ConnectionScope,
    ) -> Result<&Connection, ShellError> {
        self.require_current(Some(scope))?;
        self.connection
            .as_ref()
            .filter(|connection| connection.base_url == scope.expected_origin)
            .ok_or_else(connection_changed)
    }

    fn probe_origin(&self, scope: &ConnectionScope) -> Result<(), ShellError> {
        self.require_current(Some(scope))?;
        let url = crate::service_origin(&scope.expected_origin)?;
        if url.origin().ascii_serialization() != scope.expected_origin
            || (self
                .connection
                .as_ref()
                .is_some_and(|active| active.base_url != scope.expected_origin))
        {
            return Err(connection_changed());
        }
        Ok(())
    }
}

pub(super) fn connection_changed() -> ShellError {
    ShellError::new(
        ShellProblem::ShellConnectionChanged,
        "The Agent Daemon connection changed",
    )
}

pub(super) fn require_main<R: Runtime>(webview: &Webview<R>) -> Result<(), ShellError> {
    if webview.label() == "main" {
        Ok(())
    } else {
        Err(ShellError::new(
            ShellProblem::ShellCommandFailed,
            "Agent Daemon requests are restricted to the main WebView",
        ))
    }
}

#[derive(Deserialize, Type)]
#[serde(deny_unknown_fields)]
pub(super) struct JsonRequest {
    method: String,
    path: String,
    body: Option<String>,
}

impl fmt::Debug for JsonRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JsonRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field(
                "body",
                &self
                    .body
                    .as_ref()
                    .map(|body| format!("<redacted {} bytes>", body.len())),
            )
            .finish()
    }
}

async fn read_body(
    mut response: Response,
    limit: usize,
    too_large: impl FnOnce() -> ShellError,
) -> Result<Vec<u8>, ShellError> {
    let mut bytes = Vec::new();
    read_bounded_into(&mut response, &mut bytes, limit)
        .await
        .map_err(|error| match error {
            ReadBoundedError::Transport(error) => daemon_request_error(error),
            ReadBoundedError::TooLarge => too_large(),
        })?;
    Ok(bytes)
}

impl JsonRequest {
    fn validate(&self) -> Result<Method, ShellError> {
        let method =
            Method::from_bytes(self.method.as_bytes()).map_err(|_| request_denied("method"))?;
        if self.body.is_some()
            && (!matches!(method, Method::POST | Method::PUT | Method::PATCH)
                || self.path.ends_with("/computer/open"))
        {
            return Err(request_denied("body"));
        }
        if (self.path.ends_with("/computer/control") || self.path.ends_with("/computer/cancel"))
            && self
                .body
                .as_ref()
                .is_none_or(|body| body.is_empty() || body.len() > 64 * 1024)
        {
            return Err(request_denied("path"));
        }
        if is_daemon_update_request(&method, &self.path) {
            return Ok(method);
        }
        let (path, query) = self
            .path
            .split_once('?')
            .map_or((self.path.as_str(), None), |(path, query)| {
                (path, Some(query))
            });
        let segments: Vec<_> = path
            .strip_prefix('/')
            .ok_or_else(|| request_denied("path"))?
            .split('/')
            .collect();
        let valid_path = match segments.as_slice() {
            // Vault Credential handles contain one colon, escaped by encodeURIComponent.
            ["settings", "credential-vault", handle] => handle
                .strip_prefix("vault%3A")
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
            _ => segments.iter().all(|segment| valid_segment(segment)),
        };
        if matches!(segments.as_slice(), ["bots", _, "collaborations", _]) {
            use metheus_protocol::collaboration::CollaborationDecision;
            if !self.body.as_deref().is_some_and(|body| {
                serde_json::from_str::<CollaborationDecision>(body)
                    .is_ok_and(|input| input.version > 0)
            }) {
                return Err(request_denied("body"));
            }
        }
        if !valid_path || !allowed_route(&method, &segments, query) {
            return Err(request_denied("path"));
        }
        Ok(method)
    }
}

fn request_denied(field: &str) -> ShellError {
    ShellError::new(
        ShellProblem::ShellDaemonRequestDenied,
        "This Agent Daemon request is not allowed",
    )
    .field(field)
}

fn request_cancelled() -> ShellError {
    ShellError::new(
        ShellProblem::ShellDaemonRequestCancelled,
        "The Agent Daemon request was cancelled",
    )
}

fn valid_segment(segment: &str) -> bool {
    // Reject delimiters and escapes before URL parsing can reinterpret the route.
    !matches!(segment, "" | "." | "..")
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
}

fn allowed_route(method: &Method, path: &[&str], query: Option<&str>) -> bool {
    match (method.as_str(), path, query) {
        ("POST", ["bots", bot, "collaborations", id], None)
        | ("GET", ["bots", bot, "collaborations", id, "destination"], None) => {
            uuid::Uuid::parse_str(bot).is_ok() && uuid::Uuid::parse_str(id).is_ok()
        }
        ("GET" | "POST", ["bots" | "spaces"], None)
        | ("GET", ["bot-deletions"], None)
        | ("POST", ["bot-deletions", _, "retry"], None)
        | ("POST", ["conversations", "search"], None)
        | ("POST", ["bots", _, "library", "search"], None)
        | ("GET", ["bots", _, "library"], None)
        | ("PATCH" | "DELETE", ["spaces", _], None)
        | ("GET" | "PATCH" | "DELETE", ["bots", _], None)
        | (
            "POST",
            ["bots", _, "messages" | "card-responses" | "card-functions" | "card-errors"],
            None,
        )
        | ("POST", ["bots", _, "work", _, "retry"], None)
        | ("POST", ["bots", _, "approvals" | "credential-requests", _], None)
        | ("GET", ["bots", _, "credential-requests"], Some("status=pending"))
        | ("GET", ["diagnostics"], None)
        | ("POST", ["credential-requests", "host-bindings"], None)
        | ("GET", ["bots", _, "scheduled-tasks" | "capabilities"], None)
        | ("POST", ["bots", _, "computer", "open" | "control" | "cancel"], None)
        | ("GET", ["bots", _, "computer", "thumbnail"], None)
        | ("PATCH" | "DELETE", ["bots", _, "scheduled-tasks", _], None)
        | ("GET", ["bots", _, "scheduled-tasks", _, "webhook"], None)
        | ("DELETE", ["bots", _, "scheduled-tasks", "failures", _], None)
        | ("GET", ["settings"] | ["settings", "providers"], None)
        | ("PUT", ["settings"] | ["settings", "providers", _], None | Some("confirmSwitch=true"))
        | (
            "POST",
            ["settings", "providers"] | ["settings", "providers", _, "activate"],
            None | Some("confirmSwitch=true"),
        )
        | ("POST", ["settings", "providers", "models"], None)
        | ("GET" | "PUT", ["settings", "bot-permissions"], None)
        | ("GET" | "POST", ["settings", "credential-vault" | "mcp"], None)
        | ("PATCH" | "DELETE", ["settings", "credential-vault", _], None)
        | ("GET" | "PUT" | "PATCH" | "DELETE", ["settings", "mcp", _], None)
        | ("DELETE", ["settings", "mcp", _, "connections", _], None)
        | ("POST", ["settings", "mcp", _, "authorization"], None)
        | ("GET" | "DELETE", ["settings", "mcp", "authorization", _], None)
        | ("POST", ["settings", "mcp", "authorization", _, "callback"], None) => true,
        ("GET", ["bots", bot, "messages", message, "sources", link], None) => {
            uuid::Uuid::parse_str(bot).is_ok()
                && uuid::Uuid::parse_str(link).is_ok()
                && !message.starts_with(['+', '0'])
                && message.parse::<i64>().is_ok_and(|id| id > 0)
        }
        ("GET", ["bots", _, "library", document], None) => uuid::Uuid::parse_str(document).is_ok(),
        ("DELETE", ["bots", bot, "library", document, "transcription", request], None) => {
            [bot, document, request]
                .iter()
                .all(|id| uuid::Uuid::parse_str(id).is_ok())
        }
        ("GET" | "POST", ["bots", bot, "library", document, "transcription"], None)
        | ("POST", ["bots", bot, "library", document, "transcription", "plan"], None)
        | ("POST", ["bots", bot, "library", document, "preview"], None)
        | ("DELETE", ["bots", bot, "library", document, "authorization"], None)
        | ("DELETE", ["bots", bot, "library", document], None) => {
            uuid::Uuid::parse_str(bot).is_ok() && uuid::Uuid::parse_str(document).is_ok()
        }
        ("GET", ["bots", _, "library"], Some(query)) => {
            query.split('&').all(|pair| match pair.split_once('=') {
                Some(("filter", "all" | "media" | "files")) => true,
                Some(("limit", limit)) => {
                    !limit.is_empty() && limit.bytes().all(|b| b.is_ascii_digit())
                }
                Some(("cursor", cursor)) => valid_segment(cursor),
                _ => false,
            })
        }
        ("GET", ["bots", _, "timeline"], Some(query)) => {
            let Some((before, limit)) = query
                .strip_prefix("before=")
                .and_then(|query| query.split_once("&limit="))
            else {
                return false;
            };
            [before, limit]
                .iter()
                .all(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        }
        _ => false,
    }
}

/// The HTTP status and typed outcome returned for the requested connection generation.
#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct JsonResponse {
    connection_generation: ConnectionGeneration,
    status: u16,
    outcome: JsonOutcome,
}

#[derive(Debug, Serialize, Type)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum JsonOutcome {
    Json {
        #[specta(type = specta_typescript::Unknown)]
        body: Value,
    },
    Empty,
    Problem {
        problem: ProblemBody,
    },
    UnknownDaemonProblem {
        code: String,
        message: String,
    },
    ProtocolMismatch {
        protocol_version: u32,
    },
}

async fn json_outcome(
    response: Response,
    message_submission: bool,
    path: &str,
) -> Result<JsonOutcome, ShellError> {
    let status = response.status();
    if let Some(outcome) = immediate_outcome(status, message_submission)? {
        return Ok(outcome);
    }
    if path.ends_with("/computer/thumbnail") || path.ends_with("/computer/open") {
        let bytes = read_body(response, MAX_SCREEN_RESPONSE_BYTES, || {
            ShellError::new(
                ShellProblem::ShellDaemonResponseInvalid,
                "Bot Screen response is too large",
            )
        })
        .await?;
        return Ok(decode_json_outcome(status, &bytes));
    }
    if status.is_success() && path == "/diagnostics" {
        let bytes = read_body(response, MAX_DIAGNOSTICS_BYTES, || {
            ShellError::new(
                ShellProblem::ShellDaemonResponseInvalid,
                "The Agent Daemon diagnostics response is too large",
            )
        })
        .await?;
        let body = serde_json::from_slice::<DaemonDiagnostics>(&bytes)
            .ok()
            .and_then(|mut diagnostics| {
                metheus_logging::sanitize_daemon_diagnostics(&mut diagnostics);
                serde_json::to_value(diagnostics).ok()
            });
        return Ok(match body {
            Some(body) => JsonOutcome::Json { body },
            None => invalid_json_outcome(),
        });
    }
    let bytes = response.bytes().await.map_err(daemon_request_error)?;
    Ok(decode_json_outcome(status, &bytes))
}

fn immediate_outcome(
    status: StatusCode,
    message_submission: bool,
) -> Result<Option<JsonOutcome>, ShellError> {
    if status.is_redirection() {
        return Err(ShellError::new(
            ShellProblem::ShellDaemonResponseInvalid,
            "The Agent Daemon returned a redirect",
        ));
    }
    if status.is_success() && (message_submission || status == StatusCode::NO_CONTENT) {
        // The per-Bot event feed carries replies. Drop the submission's SSE body at the headers.
        return Ok(Some(JsonOutcome::Empty));
    }
    if status == StatusCode::UNAUTHORIZED {
        return Ok(Some(JsonOutcome::Problem {
            problem: ProblemBody::new(
                Problem::DevicePairingRequired,
                "This device must pair with the Agent Daemon again".into(),
            ),
        }));
    }
    Ok(None)
}

fn decode_json_outcome(status: StatusCode, bytes: &[u8]) -> JsonOutcome {
    if status.is_success() {
        if bytes.is_empty() {
            return JsonOutcome::Empty;
        }
        if let Ok(body) = serde_json::from_slice(bytes) {
            return JsonOutcome::Json { body };
        }
    } else {
        if status == StatusCode::CONFLICT {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Mismatch {
                code: String,
                protocol_version: u32,
            }
            if let Ok(mismatch) = serde_json::from_slice::<Mismatch>(bytes) {
                if mismatch.code == "protocol_version_mismatch" {
                    return JsonOutcome::ProtocolMismatch {
                        protocol_version: mismatch.protocol_version,
                    };
                }
            }
        }
        match serde_json::from_slice::<ProblemBody>(bytes) {
            Ok(problem) if matches!(problem.problem, ProblemKind::Daemon(_)) => {
                return JsonOutcome::Problem { problem };
            }
            Err(_) => {
                if let Some(outcome) = decode_unknown_daemon_problem(bytes) {
                    return outcome;
                }
            }
            Ok(_) => {}
        }
    }
    invalid_json_outcome()
}

fn decode_unknown_daemon_problem(bytes: &[u8]) -> Option<JsonOutcome> {
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return None;
    }

    #[derive(Deserialize)]
    struct Envelope {
        code: String,
        message: String,
        #[serde(default, rename = "params")]
        _params: serde_json::Map<String, Value>,
        #[serde(rename = "field")]
        _field: Option<String>,
        #[serde(rename = "output")]
        _output: Option<String>,
    }

    let Envelope { code, message, .. } = serde_json::from_slice(bytes).ok()?;
    if !code.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || !code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || code.starts_with("shell_")
        || code.starts_with("desktop_")
        || code == "protocol_version_mismatch"
    {
        return None;
    }

    // Ask the typed reader whether it recognizes the tag, independent of its payload.
    // A recognized code with invalid parameters must still fail validation.
    let tag = serde::de::value::MapDeserializer::new(std::iter::once(("code", code.as_str())));
    matches!(Problem::deserialize(tag), Err(ProblemTagError::Unknown))
        .then_some(JsonOutcome::UnknownDaemonProblem { code, message })
}

#[derive(Debug)]
enum ProblemTagError {
    Unknown,
    Invalid,
}

impl fmt::Display for ProblemTagError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid daemon problem tag")
    }
}

impl std::error::Error for ProblemTagError {}

impl serde::de::Error for ProblemTagError {
    fn custom<T: fmt::Display>(_message: T) -> Self {
        Self::Invalid
    }

    fn unknown_variant(_variant: &str, _expected: &'static [&'static str]) -> Self {
        Self::Unknown
    }
}

fn invalid_json_outcome() -> JsonOutcome {
    JsonOutcome::Problem {
        problem: ProblemBody::shell(
            ShellProblem::ShellDaemonResponseInvalid,
            "The Agent Daemon sent an invalid JSON response".into(),
        ),
    }
}

/// Send a permitted JSON request to the currently paired Agent Daemon.
#[tauri::command]
#[specta::specta]
pub(super) async fn daemon_json_request<R: Runtime>(
    webview: Webview<R>,
    proxy: State<'_, CurrentProxy>,
    scope: ConnectionScope,
    request: JsonRequest,
    cancellation_id: Option<CancellationId>,
) -> Result<JsonResponse, ShellError> {
    require_main(&webview)?;
    let proxy = proxy.get();
    proxy
        .run(&scope, cancellation_id, async {
            let connection = proxy.paired_connection(&scope)?;
            send_json_request(&webview, &proxy, &scope, connection, request).await
        })
        .await
}

async fn send_json_request<R: Runtime>(
    webview: &Webview<R>,
    proxy: &Proxy,
    scope: &ConnectionScope,
    connection: &Connection,
    request: JsonRequest,
) -> Result<JsonResponse, ShellError> {
    let method = request.validate()?;
    let message_submission = method == Method::POST && request.path.ends_with("/messages");
    let update_request = is_daemon_update_request(&method, &request.path);
    let outgoing = match paired_request(webview, proxy, connection, method, &request.path).await? {
        ControlFlow::Continue(outgoing) => outgoing,
        ControlFlow::Break(version) => return Ok(app_protocol_conflict(scope, version)),
    };
    let mut outgoing = outgoing.header(ACCEPT, "application/json");
    if let Some(body) = request.body {
        outgoing = outgoing.header(CONTENT_TYPE, "application/json").body(body);
    }
    let response = outgoing.send().await.map_err(daemon_request_error)?;
    let status = response.status();
    let outcome = json_outcome(response, message_submission, &request.path).await?;
    proxy
        .opened_files
        .observe(&request.method, &request.path, status, &outcome);
    if let (false, JsonOutcome::ProtocolMismatch { protocol_version }) = (update_request, &outcome)
    {
        proxy.remember_protocol_conflict(*protocol_version);
    }
    Ok(JsonResponse {
        connection_generation: scope.connection_generation,
        status: status.as_u16(),
        outcome,
    })
}

fn app_protocol_conflict(scope: &ConnectionScope, protocol_version: u32) -> JsonResponse {
    JsonResponse {
        connection_generation: scope.connection_generation,
        status: StatusCode::CONFLICT.as_u16(),
        outcome: JsonOutcome::ProtocolMismatch { protocol_version },
    }
}

/// A cached App-too-old conflict returns the daemon version in `Break` before HTTP dispatch.
async fn paired_request<R: Runtime>(
    webview: &Webview<R>,
    proxy: &Proxy,
    connection: &Connection,
    method: Method,
    path: &str,
) -> Result<ControlFlow<u32, RequestBuilder>, ShellError> {
    if !is_daemon_update_request(&method, path) {
        let mismatch = *proxy
            .protocol_mismatch
            .lock()
            .expect("proxy protocol lock poisoned");
        match mismatch {
            Some(PeerProtocolMismatch::DaemonTooOld(version)) => {
                return Err(ShellError::protocol_mismatch(
                    version,
                    connection.base_url.clone(),
                ));
            }
            Some(PeerProtocolMismatch::AppTooOld(version)) => {
                return Ok(ControlFlow::Break(version))
            }
            None => {}
        }
    }
    connection
        .daemon_request(
            &webview.state::<LocalDaemon>(),
            method,
            path,
            proxy.remote_client(),
        )
        .await
        .map(ControlFlow::Continue)
}

/// Protocol and Daemon Home identity from a successful scoped health probe.
#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(super) struct DaemonHealthObservation {
    connection_generation: ConnectionGeneration,
    protocol_version: u32,
    #[specta(type = String)]
    instance_id: uuid::Uuid,
}

/// Read verified health, including the identity of an Agent Daemon below the protocol floor.
#[tauri::command]
#[specta::specta]
pub(super) async fn probe_daemon_protocol<R: Runtime>(
    webview: Webview<R>,
    proxy: State<'_, CurrentProxy>,
    scope: ConnectionScope,
    cancellation_id: Option<CancellationId>,
) -> Result<DaemonHealthObservation, ShellError> {
    require_main(&webview)?;
    let proxy = proxy.get();
    proxy
        .run(&scope, cancellation_id, async {
            proxy.probe_origin(&scope)?;
            let local_id = proxy
                .connection
                .as_ref()
                .and_then(|active| active.local_instance_id);
            let health = if let Some(id) = local_id {
                webview
                    .state::<LocalDaemon>()
                    .verified_connection(&scope.expected_origin, id)
                    .await?
                    .1
            } else {
                let health = probe_remote_health(
                    proxy.remote_client().await?,
                    &scope.expected_origin,
                    Duration::from_secs(5),
                )
                .await?;
                if proxy.connection.is_some() {
                    proxy.observe_remote_protocol(health.protocol_version);
                }
                health
            };
            Ok(DaemonHealthObservation {
                connection_generation: scope.connection_generation,
                protocol_version: health.protocol_version,
                instance_id: health.instance_id,
            })
        })
        .await
}

/// Reserve a cancellation handle before starting the request so an early abort cannot race registration.
#[tauri::command]
#[specta::specta]
pub(super) fn register_daemon_request<R: Runtime>(
    webview: Webview<R>,
    proxy: State<'_, CurrentProxy>,
    handle: CancellationHandle,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    let proxy = proxy.get();
    proxy.probe_origin(&handle.scope)?;
    proxy.register(handle)
}

/// Cancel a registered request in its original connection scope.
#[tauri::command]
#[specta::specta]
pub(super) fn cancel_daemon_request<R: Runtime>(
    webview: Webview<R>,
    proxy: State<'_, CurrentProxy>,
    handle: CancellationHandle,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    let proxy = proxy.get();
    proxy.probe_origin(&handle.scope)?;
    proxy.cancel(&handle);
    Ok(())
}

#[cfg(test)]
mod tests;
