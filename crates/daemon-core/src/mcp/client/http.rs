//! HTTP adapter for the SDK with the daemon's existing byte limits and response contracts.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Response, StatusCode};
use rmcp::model::{
    ClientJsonRpcMessage, ClientRequest, CustomResult, ErrorCode, ErrorData, JsonRpcRequest,
    ListToolsResult, ServerJsonRpcMessage, ServerResult,
};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::common::client_side_sse::{BoxedSseResponse, NeverRetry};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpClientTransportConfig, StreamableHttpError,
    StreamableHttpPostResponse, StreamableHttpResponseLimits,
};
use serde_json::Value;
use tokio::time::timeout;

use super::Error;
use super::changes::ToolChanges;
use super::sse::Framer;
use crate::network;
use crate::read_retry::{transient_http, transient_status};

pub(super) const BODY_LIMIT: usize = 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

type HttpError = StreamableHttpError<Error>;
type PostResponse = StreamableHttpPostResponse;

#[derive(Clone)]
pub(super) struct Http {
    client: Client,
    request_timeout: Duration,
    tool_changes: Option<ToolChanges>,
}

impl Http {
    pub(super) fn new(
        credential: Option<&str>,
        request_timeout: Duration,
        tool_changes: Option<ToolChanges>,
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
            request_timeout,
            tool_changes,
        })
    }

    pub(super) fn transport(self, uri: &str) -> StreamableHttpClientTransport<Self> {
        let mut config =
            StreamableHttpClientTransportConfig::with_uri(uri).reinit_on_expired_session(false);
        config.retry_config = Arc::new(NeverRetry::default());
        StreamableHttpClientTransport::with_client(self, config)
    }
}

impl StreamableHttpClient for Http {
    type Error = Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        _session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<PostResponse, HttpError> {
        let ClientJsonRpcMessage::Request(request) = &message else {
            // The SDK can retire timed-out requests locally.
            return Ok(PostResponse::Accepted);
        };
        if matches!(
            request.request,
            ClientRequest::SubscriptionsListenRequest(_)
        ) {
            let mut limits = StreamableHttpResponseLimits::default();
            limits.max_sse_event_size = BODY_LIMIT;
            limits.max_json_response_size = BODY_LIMIT;
            limits.max_error_response_size = 0;
            // Bound establishment, while allowing updates on the response stream after acknowledgment.
            return timeout(
                self.request_timeout,
                self.client
                    .post_message_with_response_limits(uri, message, None, None, headers, limits),
            )
            .await
            .map_err(|_| HttpError::Client(Error::Unavailable))?
            .map_err(stream_error);
        }
        let mut body = RequestBody(Vec::new());
        serde_json::to_writer(&mut body, &message)
            .map_err(|_| HttpError::Client(Error::Unavailable))?;
        let mut post = self.client.post(uri.as_ref()).body(body.0);
        for (name, value) in headers {
            post = post.header(name, value);
        }
        let discovery = matches!(request.request, ClientRequest::DiscoverRequest(_));
        let request_timeout = if discovery {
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
            Err(error) => return Err(HttpError::Client(lost_response(&error))),
        };
        match response.status() {
            StatusCode::UNAUTHORIZED => return Err(HttpError::Client(Error::TokenRejected)),
            StatusCode::FORBIDDEN => return Err(HttpError::Client(Error::ScopeDenied)),
            status if transient_status(status) => {
                return Err(HttpError::Client(Error::TransientResponseLost));
            }
            // Discovery may carry a correlated version negotiation error on HTTP 4xx.
            status if !(status.is_success() || (discovery && status.is_client_error())) => {
                return Err(HttpError::Client(Error::ResponseLost));
            }
            _ => {}
        }
        let reply = read_reply(response, request, self.tool_changes.as_ref())
            .await
            .map_err(HttpError::Client)?;
        Ok(PostResponse::Json(reply, None))
    }

    async fn get_stream(
        &self,
        _uri: Arc<str>,
        _session_id: Option<Arc<str>>,
        _last_event_id: Option<String>,
        _auth_header: Option<String>,
        _headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxedSseResponse, HttpError> {
        // Subscriptions stream on the listen POST. Never reconnect or resume via GET.
        Err(HttpError::ServerDoesNotSupportSse)
    }

    async fn delete_session(
        &self,
        _uri: Arc<str>,
        _session_id: Arc<str>,
        _auth_header: Option<String>,
        _headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), HttpError> {
        Err(HttpError::ServerDoesNotSupportDeleteSession)
    }
}

fn stream_error(error: StreamableHttpError<reqwest::Error>) -> HttpError {
    HttpError::Client(match error {
        StreamableHttpError::AuthRequired(_) => Error::TokenRejected,
        StreamableHttpError::InsufficientScope(_) => Error::ScopeDenied,
        StreamableHttpError::Client(error) if error.status() == Some(StatusCode::UNAUTHORIZED) => {
            Error::TokenRejected
        }
        StreamableHttpError::Client(error) if error.status() == Some(StatusCode::FORBIDDEN) => {
            Error::ScopeDenied
        }
        _ => Error::Unavailable,
    })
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
    tool_changes: Option<&ToolChanges>,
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
    let rejections = response.status().is_client_error();
    let decode = async |bytes: &[u8]| {
        let message: Value = serde_json::from_slice(bytes).map_err(|_| Error::ResponseLost)?;
        // A POST event stream may carry an unscoped change before its reply.
        // Process it in wire order, before accepting the page.
        if let Some(changes) = tool_changes
            && message["jsonrpc"] == "2.0"
            && message.get("id").is_none()
            && message["method"] == "notifications/tools/list_changed"
        {
            changes.invalidate().await;
        }
        decode_reply(message, request, &id, rejections)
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
            let result = decode_result(value, &request.request)?;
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

fn decode_result(mut value: Value, request: &ClientRequest) -> Result<ServerResult, Error> {
    if value["resultType"] != "complete" {
        // A non-final response can require another tool POST. Leave the original outcome unresolved.
        return Err(Error::ResponseLost);
    }
    match request {
        ClientRequest::ListResourcesRequest(_) => serde_json::from_value(value)
            .map(ServerResult::ListResourcesResult)
            .map_err(|_| Error::ResponseLost),
        ClientRequest::DiscoverRequest(_) => serde_json::from_value(value)
            .map(ServerResult::DiscoverResult)
            .map_err(|_| Error::ResponseLost),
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
                    matches!(
                        key.as_str(),
                        "tools" | "nextCursor" | "ttlMs" | "cacheScope"
                    )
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
