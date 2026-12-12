//! HTTP adapter for the SDK with the daemon's existing byte limits and response contracts.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Response, StatusCode};
use rmcp::model::{
    ClientJsonRpcMessage, ClientNotification, ClientRequest, CustomResult, DiscoverRequestMethod,
    ErrorCode, ErrorData, GetExtensions, Implementation, InitializeResult, JsonRpcRequest,
    ListToolsResult, ProtocolVersion, RequestId, RequestMetaObject, ResourcesCapability,
    ServerCapabilities, ServerJsonRpcMessage, ServerResult,
};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::common::client_side_sse::{BoxedSseResponse, NeverRetry};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpClientTransportConfig, StreamableHttpError,
    StreamableHttpPostResponse, StreamableHttpResponseLimits,
};
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::timeout;

use super::changes::ToolChanges;
use super::sse::Framer;
use super::{Error, LEGACY_VERSIONS};
use crate::network;
use crate::read_retry::{transient_http, transient_status};

pub(super) const SESSION_ID: &str = "mcp-session-id";
pub(super) const PROTOCOL_VERSION: &str = "mcp-protocol-version";
pub(super) const BODY_LIMIT: usize = 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

type HttpError = StreamableHttpError<Error>;
type PostResponse = StreamableHttpPostResponse;

#[derive(Clone)]
pub(super) struct Http {
    client: Client,
    expired: Arc<AtomicBool>,
    request_timeout: Duration,
    resource_stream: Option<watch::Sender<LegacyStream>>,
    tool_changes: Option<ToolChanges>,
    legacy_tool_stream: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LegacyStream {
    #[default]
    Pending,
    Open,
    Closed(Error),
}

struct StreamClosed(watch::Sender<LegacyStream>);

impl Drop for StreamClosed {
    fn drop(&mut self) {
        self.0
            .send_replace(LegacyStream::Closed(Error::Unavailable));
    }
}

impl Http {
    pub(super) fn new(
        credential: Option<&str>,
        request_timeout: Duration,
        changes: Option<ToolChanges>,
    ) -> Result<Self, Error> {
        let mut http = Self::with_stream(credential, request_timeout, None)?;
        http.tool_changes = changes;
        Ok(http)
    }

    pub(super) fn with_stream(
        credential: Option<&str>,
        request_timeout: Duration,
        resource_stream: Option<watch::Sender<LegacyStream>>,
    ) -> Result<Self, Error> {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(credential) = credential {
            let mut bearer = HeaderValue::from_str(&format!("Bearer {credential}"))
                .map_err(|_| Error::Authorization)?;
            bearer.set_sensitive(true);
            headers.insert(AUTHORIZATION, bearer);
        }
        let client = network::egress_client_builder()
            .default_headers(headers)
            // Hyper can retry unstarted requests on pooled connections independently of reqwest.
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            client,
            expired: Arc::default(),
            request_timeout,
            resource_stream,
            tool_changes: None,
            legacy_tool_stream: Arc::default(),
        })
    }

    pub(super) fn transport(&self, uri: &str) -> StreamableHttpClientTransport<Self> {
        let mut config =
            StreamableHttpClientTransportConfig::with_uri(uri).reinit_on_expired_session(false);
        config.retry_config = Arc::new(NeverRetry::default());
        StreamableHttpClientTransport::with_client(self.clone(), config)
    }

    pub(super) fn expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }
}

impl StreamableHttpClient for Http {
    type Error = Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        mut message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<PostResponse, HttpError> {
        let modern = headers
            .get(&HeaderName::from_static(PROTOCOL_VERSION))
            .is_some_and(|version| {
                version.as_bytes() >= ProtocolVersion::NO_INITIALIZE.as_str().as_bytes()
            });
        if (self.resource_stream.is_some() || self.tool_changes.is_some())
            && matches!(&message, ClientJsonRpcMessage::Request(request)
                if matches!(request.request, ClientRequest::SubscriptionsListenRequest(_)))
        {
            let mut limits = StreamableHttpResponseLimits::default();
            limits.max_sse_event_size = BODY_LIMIT;
            limits.max_json_response_size = BODY_LIMIT;
            limits.max_error_response_size = 0;
            // Bound establishment, while allowing updates on the response stream after acknowledgment.
            return timeout(
                self.request_timeout,
                self.client.post_message_with_response_limits(
                    uri, message, session_id, None, headers, limits,
                ),
            )
            .await
            .map_err(|_| HttpError::Client(Error::Unavailable))?
            .map_err(stream_error);
        }
        let probe = match &mut message {
            ClientJsonRpcMessage::Request(request) => {
                // Older servers were never sent progress metadata by Metheus.
                if !modern {
                    request
                        .request
                        .extensions_mut()
                        .remove::<RequestMetaObject>();
                }
                matches!(request.request, ClientRequest::DiscoverRequest(_))
                    .then(|| request.id.clone())
            }
            ClientJsonRpcMessage::Notification(notification)
                if matches!(
                    notification.notification,
                    ClientNotification::InitializedNotification(_)
                ) =>
            {
                None
            }
            // The SDK can retire timed-out requests locally. This transport only posts
            // requests and the legacy initialization notification.
            _ => return Ok(PostResponse::Accepted),
        };
        if self.expired() {
            return Err(HttpError::Client(Error::Unavailable));
        }
        let mut body = RequestBody(Vec::new());
        serde_json::to_writer(&mut body, &message)
            .map_err(|_| HttpError::Client(Error::Unavailable))?;
        let mut post = self.client.post(uri.as_ref()).body(body.0);
        for (name, value) in headers {
            post = post.header(name, value);
        }
        if let Some(session_id) = &session_id {
            let mut value = HeaderValue::from_str(session_id)
                .map_err(|_| HttpError::Client(Error::Unavailable))?;
            value.set_sensitive(true);
            post = post.header(SESSION_ID, value);
        }
        let request_timeout = if probe.is_some() {
            PROBE_TIMEOUT
        } else {
            self.request_timeout
        };
        let response = match post.timeout(request_timeout).send().await {
            Ok(response) => response,
            Err(error) if error.is_builder() || error.is_connect() => {
                let kind = if transient_http(&error) {
                    Error::TransientUnavailable
                } else {
                    Error::Unavailable
                };
                return Err(HttpError::Client(kind));
            }
            // A legacy endpoint can close the connection when it sees an unknown method.
            Err(error) => {
                return probe
                    .map(legacy_discovery_rejection)
                    .ok_or_else(|| HttpError::Client(lost_response(&error)));
            }
        };
        let status = response.status();
        match status {
            StatusCode::UNAUTHORIZED => return Err(HttpError::Client(Error::TokenRejected)),
            StatusCode::FORBIDDEN => return Err(HttpError::Client(Error::ScopeDenied)),
            StatusCode::NOT_FOUND if session_id.is_some() => {
                self.expired.store(true, Ordering::Relaxed);
                return Err(HttpError::Client(Error::Unavailable));
            }
            StatusCode::NOT_IMPLEMENTED if let Some(id) = probe => {
                return Ok(legacy_discovery_rejection(id));
            }
            status if transient_status(status) => {
                return Err(HttpError::Client(Error::TransientResponseLost));
            }
            status if !(status.is_success() || (probe.is_some() && status.is_client_error())) => {
                return Err(HttpError::Client(Error::ResponseLost));
            }
            _ => {}
        }
        let ClientJsonRpcMessage::Request(request) = message else {
            return if response.status() == StatusCode::ACCEPTED {
                Ok(PostResponse::Accepted)
            } else {
                Err(HttpError::Client(Error::Unavailable))
            };
        };
        let new_session_id = if matches!(request.request, ClientRequest::InitializeRequest(_)) {
            parse_session_id(response.headers()).map_err(HttpError::Client)?
        } else {
            None
        };
        match read_reply(response, &request, modern, self).await {
            Ok(reply) => Ok(PostResponse::Json(reply, new_session_id)),
            // Legacy middleware often returns an empty response or a plain HTTP 4xx.
            Err(_) if let Some(id) = probe => Ok(legacy_discovery_rejection(id)),
            Err(error) => Err(HttpError::Client(error)),
        }
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxedSseResponse, HttpError> {
        let lifecycle = match &self.resource_stream {
            Some(stream) => stream.clone(),
            None if self.legacy_tool_stream.load(Ordering::Acquire) => {
                watch::Sender::new(LegacyStream::Pending)
            }
            None => return Err(HttpError::ServerDoesNotSupportSse),
        };
        if last_event_id.is_some() {
            return Err(HttpError::ServerDoesNotSupportSse);
        }
        let result = timeout(
            self.request_timeout,
            self.client.get_stream_with_max_sse_event_size(
                uri, session_id, None, None, headers, BODY_LIMIT,
            ),
        )
        .await;
        match result {
            Ok(Ok(stream)) => {
                lifecycle.send_replace(LegacyStream::Open);
                let closed = StreamClosed(lifecycle.clone());
                // Signal when the SDK drops the legacy GET stream, including on EOF.
                Ok(stream
                    .map(move |item| {
                        let _keep_until_stream_drops = &closed;
                        item
                    })
                    .boxed())
            }
            result => {
                let error = result.map_or(Error::Unavailable, |result| {
                    result
                        .err()
                        .map_or(Error::Unavailable, stream_connection_error)
                });
                lifecycle.send_replace(LegacyStream::Closed(error));
                // The caller receives a sanitized reason through the lifecycle channel.
                Err(HttpError::ServerDoesNotSupportSse)
            }
        }
    }

    async fn delete_session(
        &self,
        _uri: Arc<str>,
        _session_id: Arc<str>,
        _auth_header: Option<String>,
        _headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), HttpError> {
        // Releasing the local transport has always left remote session expiry up to the server.
        Err(HttpError::ServerDoesNotSupportDeleteSession)
    }
}

fn stream_error(error: StreamableHttpError<reqwest::Error>) -> HttpError {
    HttpError::Client(stream_connection_error(error))
}

fn stream_connection_error(error: StreamableHttpError<reqwest::Error>) -> Error {
    match error {
        StreamableHttpError::AuthRequired(_) => Error::TokenRejected,
        StreamableHttpError::InsufficientScope(_) => Error::ScopeDenied,
        StreamableHttpError::Client(error) if error.status() == Some(StatusCode::UNAUTHORIZED) => {
            Error::TokenRejected
        }
        StreamableHttpError::Client(error) if error.status() == Some(StatusCode::FORBIDDEN) => {
            Error::ScopeDenied
        }
        _ => Error::Unavailable,
    }
}

struct RequestBody(Vec<u8>);

impl io::Write for RequestBody {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > BODY_LIMIT - self.0.len() {
            return Err(io::Error::other("MCP request exceeds body limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn parse_session_id(headers: &HeaderMap) -> Result<Option<String>, Error> {
    let mut values = headers.get_all(SESSION_ID).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let value = value.to_str().map_err(|_| Error::Unavailable)?;
    if values.next().is_some()
        || value.is_empty()
        || !value.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(Error::Unavailable);
    }
    Ok(Some(value.to_owned()))
}

fn legacy_discovery_rejection(id: RequestId) -> PostResponse {
    let reply = ServerJsonRpcMessage::error(
        ErrorData::method_not_found::<DiscoverRequestMethod>(),
        Some(id),
    );
    PostResponse::Json(reply, None)
}

fn lost_response(error: &reqwest::Error) -> Error {
    if transient_http(error) {
        Error::TransientResponseLost
    } else {
        Error::ResponseLost
    }
}

async fn read_reply(
    mut response: Response,
    request: &JsonRpcRequest<ClientRequest>,
    modern: bool,
    http: &Http,
) -> Result<ServerJsonRpcMessage, Error> {
    let media_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|content_type| content_type.to_str().ok())
        .and_then(|content_type| content_type.split(';').next())
        .map(str::trim)
        .ok_or(Error::ResponseLost)?;
    let streaming = media_type.eq_ignore_ascii_case("text/event-stream");
    if !streaming && !media_type.eq_ignore_ascii_case("application/json") {
        return Err(Error::ResponseLost);
    }
    if response
        .content_length()
        .is_some_and(|len| len > BODY_LIMIT as u64)
    {
        return Err(Error::ResponseLost);
    }
    let mut remaining = BODY_LIMIT;
    let mut body = Vec::new();
    let mut sse = Framer::default();
    let id = serde_json::to_value(&request.id).map_err(|_| Error::ResponseLost)?;
    let rejections = matches!(request.request, ClientRequest::DiscoverRequest(_))
        && response.status().is_client_error();
    let decode = async |bytes: &[u8]| {
        let message: Value = serde_json::from_slice(bytes).map_err(|_| Error::ResponseLost)?;
        // A POST event stream may carry an unscoped change before its reply.
        // Process it in wire order, before accepting the page.
        if let Some(changes) = &http.tool_changes {
            if message["jsonrpc"] == "2.0"
                && message.get("id").is_none()
                && message["method"] == "notifications/tools/list_changed"
            {
                changes.invalidate().await;
            }
            if matches!(request.request, ClientRequest::InitializeRequest(_))
                && message["id"] == id
                && message["result"]["capabilities"]["tools"]["listChanged"] == true
            {
                http.legacy_tool_stream.store(true, Ordering::Release);
            }
        }
        decode_reply(message, request, &id, modern, rejections)
    };
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| lost_response(&error))?
    {
        // Count all response bytes before decoding, including ignored events.
        remaining = remaining
            .checked_sub(chunk.len())
            .ok_or(Error::ResponseLost)?;
        if streaming {
            for event in sse.push(&chunk, BODY_LIMIT) {
                let event = event?;
                let data = event.as_bytes();
                if !data.iter().all(u8::is_ascii_whitespace)
                    && let Some(reply) = decode(data).await?
                {
                    return Ok(reply);
                }
            }
        } else {
            body.extend_from_slice(&chunk);
        }
    }
    if streaming {
        return Err(Error::ResponseLost);
    }
    decode(&body).await?.ok_or(Error::ResponseLost)
}

fn decode_reply(
    mut message: Value,
    request: &JsonRpcRequest<ClientRequest>,
    id: &Value,
    modern: bool,
    rejections: bool,
) -> Result<Option<ServerJsonRpcMessage>, Error> {
    let Some(fields) = message.as_object_mut() else {
        return Ok(None);
    };
    if fields.contains_key("method") || fields.get("id") != Some(id) {
        return Ok(None);
    }
    if fields.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(Error::ResponseLost);
    }
    let id = request.id.clone();
    match (fields.remove("result"), fields.remove("error")) {
        (Some(value @ Value::Object(_)), None) if !rejections => {
            let result = decode_result(value, &request.request, modern)?;
            Ok(Some(ServerJsonRpcMessage::response(result, id)))
        }
        (None, Some(mut error)) if error["message"].is_string() => {
            let code = error["code"].as_i64().ok_or(Error::ResponseLost)?;
            let code = ErrorCode(i32::try_from(code).unwrap_or(ErrorCode::INTERNAL_ERROR.0));
            let version_data = (matches!(request.request, ClientRequest::DiscoverRequest(_))
                && code == ErrorCode::UNSUPPORTED_PROTOCOL_VERSION)
                .then(|| error["data"].take());
            let error = ErrorData::new(code, "MCP request rejected", version_data);
            Ok(Some(ServerJsonRpcMessage::error(error, Some(id))))
        }
        _ => Err(Error::ResponseLost),
    }
}

fn decode_result(
    mut value: Value,
    request: &ClientRequest,
    modern: bool,
) -> Result<ServerResult, Error> {
    if modern
        && matches!(
            request,
            ClientRequest::ListToolsRequest(_) | ClientRequest::CallToolRequest(_)
        )
        && value
            .get("resultType")
            .is_some_and(|kind| kind != "complete")
    {
        // A non-final response can require another tool POST. Leave the original outcome unresolved.
        return Err(Error::ResponseLost);
    }
    match request {
        ClientRequest::ListResourcesRequest(_) => serde_json::from_value(value)
            .map(ServerResult::ListResourcesResult)
            .map_err(|_| Error::ResponseLost),
        ClientRequest::SubscribeRequest(_) | ClientRequest::UnsubscribeRequest(_)
            if value.as_object().is_some_and(serde_json::Map::is_empty) =>
        {
            Ok(ServerResult::EmptyResult(().into()))
        }
        ClientRequest::DiscoverRequest(_) => serde_json::from_value(value)
            .map(ServerResult::DiscoverResult)
            .map_err(|_| Error::ResponseLost),
        ClientRequest::InitializeRequest(_) => {
            let version = LEGACY_VERSIONS
                .into_iter()
                .find(|version| value["protocolVersion"] == version.as_str())
                .ok_or(Error::Unavailable)?;
            let capabilities = value["capabilities"]
                .as_object()
                .ok_or(Error::Unavailable)?;
            let resources: Option<ResourcesCapability> = capabilities
                .get("resources")
                .and_then(|resources| serde_json::from_value(resources.clone()).ok());
            let has_tools = capabilities.get("tools").is_some_and(Value::is_object);
            let mut capabilities = ServerCapabilities::default();
            capabilities.resources = resources;
            if has_tools {
                capabilities.tools = Some(Default::default());
            }
            // Some initialization-era endpoints omit serverInfo. Discovery and dispatch
            // only use the version and tool capability.
            let result = InitializeResult::new(capabilities)
                .with_protocol_version(version)
                .with_server_info(Implementation::new("Custom MCP", ""));
            Ok(ServerResult::InitializeResult(result))
        }
        ClientRequest::ListToolsRequest(_) => {
            let rows = value["tools"].as_array_mut().ok_or(Error::ResponseLost)?;
            // Keep the existing metadata contract even if unsupported optional tool fields
            // use shapes unknown to the SDK.
            for row in rows {
                let fields = row.as_object_mut().ok_or(Error::ResponseLost)?;
                fields.retain(|key, _| {
                    matches!(key.as_str(), "name" | "description" | "inputSchema")
                });
            }
            value
                .as_object_mut()
                .ok_or(Error::ResponseLost)?
                .retain(|key, _| {
                    matches!(key.as_str(), "tools" | "nextCursor")
                        || (modern && matches!(key.as_str(), "ttlMs" | "cacheScope"))
                });
            let page: ListToolsResult =
                serde_json::from_value(value).map_err(|_| Error::ResponseLost)?;
            Ok(ServerResult::ListToolsResult(page))
        }
        ClientRequest::CallToolRequest(_) if value["content"].is_array() => {
            match value.get("isError") {
                Some(Value::Bool(true)) => Err(Error::RemoteCallFailed),
                Some(Value::Bool(false)) | None => {
                    Ok(ServerResult::CustomResult(CustomResult::new(value)))
                }
                _ => Err(Error::ResponseLost),
            }
        }
        _ => Err(Error::ResponseLost),
    }
}
