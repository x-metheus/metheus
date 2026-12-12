//! On-demand MCP clients scoped to one connection revision.

mod changes;
mod http;
mod resources;
mod sse;
#[cfg(test)]
pub(in crate::mcp) mod tests;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rmcp::ClientHandler;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, ClientConfig, ClientRequest, Implementation,
    ListToolsRequest, PaginatedRequestParams, ProtocolVersion, ServerResult,
};
use rmcp::service::{
    ClientInitializeError, ClientLifecycleMode, ClientServiceExt, PeerRequestOptions, RoleClient,
    RunningService, ServiceError,
};
use rmcp::transport::streamable_http_client::StreamableHttpError;
use serde_json::{Map, Value};
use tokio::sync::OnceCell;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use url::Url;
use uuid::Uuid;

use super::{Binding, Definition};
use crate::store::Store;
use changes::ToolChanges;
use http::Http;

pub(super) use resources::{Resource, ResourceSession, valid_resource_uri};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_TOOL_PAGES: usize = 16;
const LEGACY_VERSIONS: [ProtocolVersion; 3] = [
    ProtocolVersion::LATEST_WITH_INITIALIZE,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_03_26,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Error {
    Authorization,
    TokenRejected,
    ScopeDenied,
    ResponseLost,
    TransientResponseLost,
    TransientUnavailable,
    RemoteCallFailed,
    Unavailable,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Authorization | Self::TokenRejected => "MCP authorization required",
            Self::ScopeDenied => "MCP authorization lacks permission",
            Self::ResponseLost | Self::TransientResponseLost => "MCP call outcome unknown",
            Self::RemoteCallFailed => "MCP tool reported a failure",
            Self::Unavailable | Self::TransientUnavailable => "MCP connection unavailable",
        })
    }
}

impl std::error::Error for Error {}

impl Error {
    pub(super) fn transient(self) -> bool {
        matches!(
            self,
            Self::TransientResponseLost | Self::TransientUnavailable
        )
    }

    pub(super) fn outcome_unknown(self) -> bool {
        matches!(self, Self::ResponseLost | Self::TransientResponseLost)
    }

    fn during_discovery(self) -> Self {
        match self {
            Self::Authorization | Self::TokenRejected | Self::ScopeDenied => self,
            _ => Self::Unavailable,
        }
    }
}

fn transport_error(error: &rmcp::transport::DynamicTransportError) -> Option<Error> {
    match error.error.downcast_ref::<StreamableHttpError<Error>>()? {
        StreamableHttpError::Client(error) => Some(*error),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SessionKey {
    pub(super) binding: Binding,
    pub(super) authorization: Uuid,
}

type Entry = OnceCell<Result<Arc<Session>, Error>>;
type Entries = Mutex<HashMap<SessionKey, Arc<Entry>>>;

pub(super) struct Sessions {
    entries: Arc<Entries>,
    idle_timeout: Duration,
    request_timeout: Duration,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            entries: Arc::default(),
            idle_timeout: IDLE_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
        }
    }
}

impl Sessions {
    #[cfg(test)]
    pub(super) async fn session(
        &self,
        id: Uuid,
        revision: i64,
        endpoint: &str,
        credential: Option<&str>,
    ) -> Result<Arc<Session>, Error> {
        let key = SessionKey {
            binding: Binding {
                connection: id,
                connection_revision: revision,
            },
            authorization: Uuid::nil(),
        };
        self.authorized(key, None, endpoint, credential).await
    }

    pub(super) async fn authorized(
        &self,
        key: SessionKey,
        store: Option<&Store>,
        endpoint: &str,
        credential: Option<&str>,
    ) -> Result<Arc<Session>, Error> {
        let entry = {
            let mut entries = self.entries.lock().expect("MCP session cache poisoned");
            if let Some(entry) = entries.get(&key)
                && !matches!(entry.get(), Some(Err(_)))
                && !matches!(entry.get(), Some(Ok(session)) if session.is_closed())
                && !idle_remaining(entry, self.idle_timeout).is_zero()
            {
                Arc::clone(entry)
            } else {
                let entry = Arc::new(OnceCell::new());
                entries.insert(key, Arc::clone(&entry));
                tokio::spawn(expire_idle(
                    Arc::downgrade(&self.entries),
                    key,
                    Arc::downgrade(&entry),
                    self.idle_timeout,
                ));
                entry
            }
        };
        let session = entry
            .get_or_init(|| async {
                timeout(
                    self.request_timeout,
                    Session::connect(
                        endpoint,
                        credential,
                        self.request_timeout,
                        store.map(|store| ToolChanges::new(store, key)),
                    ),
                )
                .await
                .unwrap_or(Err(Error::Unavailable))
                .map(Arc::new)
                .map_err(Error::during_discovery)
            })
            .await
            .as_ref()
            .map_err(|error| *error)?;
        session.touch();
        Ok(Arc::clone(session))
    }

    pub(super) async fn probe(
        &self,
        endpoint: &str,
        token: &str,
    ) -> Result<Vec<Definition>, Error> {
        let session = timeout(
            self.request_timeout,
            Session::connect(endpoint, Some(token), self.request_timeout, None),
        )
        .await
        .unwrap_or(Err(Error::Unavailable))?;
        session.tools().await
    }

    pub(super) fn discard(&self, binding: Binding) {
        self.entries
            .lock()
            .expect("MCP session cache poisoned")
            .retain(|key, _| key.binding != binding);
    }

    pub(super) fn discard_current(&self, binding: Binding, session: &Arc<Session>) -> Option<Uuid> {
        let mut entries = self.entries.lock().expect("MCP session cache poisoned");
        if let Some(key) = entries.iter().find_map(|(&key, entry)| {
            (key.binding == binding
                && matches!(entry.get(), Some(Ok(current)) if Arc::ptr_eq(current, session)))
            .then_some(key)
        }) {
            let removed = entries.remove(&key);
            drop(entries);
            drop(removed);
            return Some(key.authorization);
        }
        None
    }
}

fn idle_remaining(entry: &Arc<Entry>, idle_timeout: Duration) -> Duration {
    if Arc::strong_count(entry) > 1 {
        return idle_timeout;
    }
    match entry.get() {
        Some(Ok(session)) if Arc::strong_count(session) > 1 => idle_timeout,
        Some(Ok(session)) => idle_timeout.saturating_sub(
            session
                .last_activity
                .lock()
                .expect("MCP session activity lock poisoned")
                .elapsed(),
        ),
        _ => Duration::ZERO,
    }
}

async fn expire_idle(
    entries: Weak<Entries>,
    key: SessionKey,
    expected: Weak<Entry>,
    idle: Duration,
) {
    let mut remaining = idle;
    loop {
        sleep(remaining).await;
        let Some(entries) = entries.upgrade() else {
            return;
        };
        let mut entries = entries.lock().expect("MCP session cache poisoned");
        let Some(entry) = entries.get(&key) else {
            return;
        };
        if Arc::as_ptr(entry) != expected.as_ptr() {
            return;
        }
        remaining = idle_remaining(entry, idle);
        if remaining.is_zero() {
            let removed = entries.remove(&key);
            drop(entries);
            drop(removed);
            return;
        }
    }
}

pub(super) struct Session {
    service: RunningService<RoleClient, changes::Client>,
    _listener: Option<changes::Listener>,
    http: Http,
    has_tools: bool,
    request_timeout: Duration,
    last_activity: Mutex<Instant>,
}

struct Activity<'a>(&'a Session);

impl Drop for Activity<'_> {
    fn drop(&mut self) {
        self.0.touch();
    }
}

impl Session {
    async fn connect(
        url: &str,
        credential: Option<&str>,
        request_timeout: Duration,
        changes: Option<ToolChanges>,
    ) -> Result<Self, Error> {
        let url = endpoint(url).ok_or(Error::Unavailable)?;
        let http = Http::new(credential, request_timeout, changes.clone())?;
        let service = connect_client(changes::Client(changes), &http, &url).await?;
        let listener = changes::listen(&service).await;
        let has_tools = service
            .peer_info()
            .is_some_and(|info| info.capabilities.tools.is_some());
        Ok(Self {
            service,
            _listener: listener,
            http,
            has_tools,
            request_timeout,
            last_activity: Mutex::new(Instant::now()),
        })
    }

    fn is_closed(&self) -> bool {
        self.http.expired() || self.service.is_closed()
    }

    pub(super) async fn tools(&self) -> Result<Vec<Definition>, Error> {
        self.listing().await.map(|listing| listing.0)
    }

    pub(super) async fn listing(&self) -> Result<(Vec<Definition>, Option<Instant>), Error> {
        let _activity = Activity(self);
        self.list_tools().await.map_err(Error::during_discovery)
    }

    async fn list_tools(&self) -> Result<(Vec<Definition>, Option<Instant>), Error> {
        if self.is_closed() {
            return Err(Error::Unavailable);
        }
        if !self.has_tools {
            return Ok((Vec::new(), None));
        }
        let mut expires = None;
        let mut tools = Vec::new();
        let mut names = HashSet::new();
        let mut cursors = HashSet::new();
        let mut request = ListToolsRequest::default();
        let deadline = Instant::now() + self.request_timeout;
        for index in 0..MAX_TOOL_PAGES {
            let result = self
                .request(ClientRequest::ListToolsRequest(request), deadline)
                .await?;
            let ServerResult::ListToolsResult(page) = result else {
                return Err(Error::Unavailable);
            };
            // Never share even public pages across accounts. Missing hints on
            // any page disable reuse, and later pages cannot extend earlier TTLs.
            let expiry = page
                .ttl_ms
                .zip(page.cache_scope)
                .and_then(|(ttl, _)| Instant::now().checked_add(Duration::from_millis(ttl)));
            expires = if index == 0 {
                expiry
            } else {
                expires.zip(expiry).map(|(a, b)| std::cmp::min(a, b))
            };
            for tool in page.tools {
                if tool.name.is_empty() || !names.insert(tool.name.clone()) {
                    return Err(Error::Unavailable);
                }
                tools.push(Definition {
                    name: tool.name.into_owned(),
                    description: tool.description.map(std::borrow::Cow::into_owned),
                    input_schema: Value::Object(Arc::unwrap_or_clone(tool.input_schema)),
                });
            }
            let Some(cursor) = page.next_cursor else {
                return Ok((tools, expires));
            };
            if cursor.trim().is_empty()
                || cursor.chars().any(char::is_control)
                || !cursors.insert(cursor.clone())
            {
                return Err(Error::Unavailable);
            }
            request = ListToolsRequest::with_param(
                PaginatedRequestParams::default().with_cursor(Some(cursor)),
            );
        }
        Err(Error::Unavailable)
    }

    pub(super) async fn call(
        &self,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Result<Value, Error> {
        let _activity = Activity(self);
        if self.is_closed() || !self.has_tools {
            return Err(Error::Unavailable);
        }
        let request = CallToolRequest::new(
            CallToolRequestParams::new(name.to_owned()).with_arguments(arguments),
        );
        // Send one request. MCP follow-up input and task polling need their own product flows.
        let deadline = Instant::now() + self.request_timeout;
        let result = self
            .request(ClientRequest::CallToolRequest(request), deadline)
            .await?;
        match result {
            ServerResult::CustomResult(result) => Ok(result.0),
            _ => Err(Error::ResponseLost),
        }
    }

    async fn request(
        &self,
        request: ClientRequest,
        deadline: Instant,
    ) -> Result<ServerResult, Error> {
        request_peer(self.service.peer(), request, deadline).await
    }

    fn touch(&self) {
        *self
            .last_activity
            .lock()
            .expect("MCP session activity lock poisoned") = Instant::now();
    }
}

fn client_info() -> ClientConfig {
    ClientConfig::new(
        Default::default(),
        Implementation::new("Metheus", env!("CARGO_PKG_VERSION")),
    )
}

async fn connect_client<H: ClientHandler>(
    handler: H,
    http: &Http,
    url: &Url,
) -> Result<RunningService<RoleClient, H>, Error> {
    handler
        .serve_with_lifecycle(
            http.transport(url.as_str()),
            ClientLifecycleMode::Auto {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
            },
        )
        .await
        .map_err(|error| initialization_error(&error))
}

async fn request_peer(
    peer: &rmcp::service::Peer<RoleClient>,
    request: ClientRequest,
    deadline: Instant,
) -> Result<ServerResult, Error> {
    if deadline <= Instant::now() {
        return Err(Error::Unavailable);
    }
    let mut handle = timeout_at(
        deadline,
        peer.send_request_with_option(request, PeerRequestOptions::no_options()),
    )
    .await
    .map_err(|_| Error::TransientUnavailable)?
    .map_err(|_| Error::Unavailable)?;
    // Give queueing and the response one deadline. The SDK retires the request on timeout.
    handle.options.timeout = Some(deadline.saturating_duration_since(Instant::now()));
    handle.await_response().await.map_err(request_error)
}

fn request_error(error: ServiceError) -> Error {
    match error {
        ServiceError::TransportSend(error) => {
            transport_error(&error).unwrap_or(Error::ResponseLost)
        }
        ServiceError::McpError(_) => Error::RemoteCallFailed,
        ServiceError::Timeout { .. } => Error::TransientResponseLost,
        _ => Error::ResponseLost,
    }
}

pub(super) fn endpoint(input: &str) -> Option<Url> {
    let url = Url::parse(input.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn initialization_error(error: &ClientInitializeError) -> Error {
    match error {
        ClientInitializeError::TransportError { error, .. } => transport_error(error)
            .unwrap_or(Error::Unavailable)
            .during_discovery(),
        ClientInitializeError::LegacyFallbackFailed { fallback, .. } => {
            initialization_error(fallback)
        }
        _ => Error::Unavailable,
    }
}
