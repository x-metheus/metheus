//! Rig transports and model connections for configured providers.

mod bounded;
mod messages;
mod responses;
pub(super) use bounded::bounded_text;
mod transcription;
pub use transcription::VisualTranscription;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use futures::StreamExt;
use reqwest::StatusCode;
use rig_core::catalog::{Catalog, ModelSpec};
use rig_core::completion::{Accepts, ReplayTarget, UnsupportedOption};
use rig_core::driver::{DynModel, Model};
use rig_core::effect::{Answered, EffectKind, HandlerDescriptor};
use rig_core::error::{ErrorKind, ErrorReport, ProviderError};
use rig_core::http_client::{
    self, Bytes, HttpClientExt, LazyBody, Method, MultipartForm, Request, Response,
    StreamingResponse,
};
use rig_core::model::ModelList;
use rig_core::operation::Completion;
use rig_core::providers::anthropic::AnthropicConfig;
use rig_core::providers::openai::{OpenAI, OpenAIConfig, wire::Auth};
use rig_core::providers::registry::ProviderId;
use rig_core::serve::{
    Dispatch, ErasedHandler, Reply, Serve, adapters::ModelAdapter, stream_truncated,
};
use rig_core::streaming::{Item, Relayed, StreamEvent};
use rig_ecs::{effects::Handler, model::Connection as RigConnection};
#[cfg(not(any(windows, target_os = "macos")))]
use rig_reqwest::ReqwestClient;
#[cfg(any(windows, target_os = "macos"))]
use rig_reqwest::ReqwestMiddlewareClient as ReqwestClient;
use serde_json::{Map, Value};
use tokio::time::Instant as TokioInstant;
use uuid::Uuid;

use self::responses::ResponsesHandler;
use metheus_daemon_core::ephemeral_credentials::SecretValue;
use metheus_daemon_core::network;
use metheus_daemon_core::settings::providers::{
    DiscoveryTarget, Error, PreparedSave, ValidatedSave,
};
use metheus_daemon_core::settings::{
    AdmittedModel, ModelAdmissionSnapshot, ModelTokenLimits, ModelTransport, Provider, valid_model,
};

#[cfg(test)]
pub(super) use tests::override_model;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum response size for model discovery in MiB, matching ChatGPT account discovery.
pub const MODEL_LIST_LIMIT_MIB: u32 = 8;
const MODEL_LIST_LIMIT: usize = MODEL_LIST_LIMIT_MIB as usize * 1024 * 1024;

static HTTP: LazyLock<Result<ProviderHttp, reqwest::Error>> = LazyLock::new(|| {
    let client = network::public_service_client(network::Redirects::None, |builder| {
        builder.connect_timeout(DISCOVERY_TIMEOUT)
    })?;
    Ok(ProviderHttp {
        client: ReqwestClient::from(client),
        discovery: None,
    })
});

#[derive(Clone)]
struct ProviderHttp {
    client: ReqwestClient,
    discovery: Option<Arc<ModelLimitDiscovery>>,
}

struct ModelLimitDiscovery {
    model: String,
    limits: OnceLock<ModelTokenLimits>,
}

impl HttpClientExt for ProviderHttp {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        let Self { client, discovery } = self.clone();
        async move {
            if request.method() != Method::GET {
                return client.send(request).await;
            }
            let (parts, mut stream) = client.send_streaming(request).await?.into_parts();
            let success = parts.status.is_success();
            let body: LazyBody = Box::pin(async move {
                let mut body = Vec::new();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk?;
                    if chunk.len() > MODEL_LIST_LIMIT - body.len() {
                        return Err(http_client::Error::permanent(ModelListTooLarge));
                    }
                    body.extend_from_slice(&chunk);
                }
                if success
                    && let Some(normalized) = normalize_model_list(&body, discovery.as_deref())
                {
                    return Ok(Bytes::from(normalized));
                }
                Ok(Bytes::from(body))
            });
            Ok(Response::from_parts(parts, body))
        }
    }

    fn send_multipart(
        &self,
        request: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        self.client.send_multipart(request)
    }

    async fn send_streaming(
        &self,
        request: Request<Bytes>,
    ) -> http_client::Result<StreamingResponse> {
        self.client.send_streaming(request).await
    }
}

// Remove the ProviderHttp model-list normalization once Rig ignores malformed token
// fields per entry and selects the first positive u32 in each precedence list.
// For context, use context_window, context_length, max_context_length, then
// max_model_len. For input, use max_input_tokens. For output, use max_output_tokens,
// max_completion_tokens, then top_provider.max_completion_tokens.
// Keep the MODEL_LIST_LIMIT byte cap enforced when removing the workaround.
fn normalize_model_list(body: &[u8], discovery: Option<&ModelLimitDiscovery>) -> Option<Vec<u8>> {
    let mut reply: Value = serde_json::from_slice(body).ok()?;
    let entries = reply.get_mut("data")?.as_array_mut()?;
    if let Some(discovery) = discovery
        && let Some(entry) = entries
            .iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(discovery.model.as_str()))
    {
        let read = |field| entry.get(field).and_then(positive_tokens);
        let limits = ModelTokenLimits {
            context_window: read("context_window")
                .or_else(|| read("context_length"))
                .or_else(|| read("max_context_length"))
                .or_else(|| read("max_model_len")),
            max_input_tokens: read("max_input_tokens"),
            max_output_tokens: read("max_output_tokens")
                .or_else(|| read("max_completion_tokens"))
                .or_else(|| {
                    entry
                        .pointer("/top_provider/max_completion_tokens")
                        .and_then(positive_tokens)
                }),
        };
        let _ = discovery.limits.set(limits);
    }

    let mut changed = false;
    for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
        changed |= remove_invalid_counts(
            entry,
            &[
                "context_window",
                "context_length",
                "max_context_length",
                "max_completion_tokens",
            ],
        );
        if let Some(provider) = entry.get_mut("top_provider") {
            if let Some(provider) = provider.as_object_mut() {
                changed |= remove_invalid_counts(provider, &["max_completion_tokens"]);
            } else if !provider.is_null() {
                entry.remove("top_provider");
                changed = true;
            }
        }
    }
    changed.then(|| serde_json::to_vec(&reply).ok()).flatten()
}

fn positive_tokens(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?)
        .ok()
        .filter(|&tokens| tokens > 0)
}

fn remove_invalid_counts(entry: &mut Map<String, Value>, fields: &[&str]) -> bool {
    let mut changed = false;
    for field in fields {
        if entry
            .get(*field)
            .is_some_and(|value| !value.is_null() && positive_tokens(value).is_none())
        {
            entry.remove(*field);
            changed = true;
        }
    }
    changed
}

#[derive(Debug)]
struct ModelListTooLarge;

impl fmt::Display for ModelListTooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "model list exceeds the {MODEL_LIST_LIMIT}-byte limit")
    }
}

impl std::error::Error for ModelListTooLarge {}

fn provider_http() -> anyhow::Result<ProviderHttp> {
    HTTP.as_ref()
        .cloned()
        .map_err(|_| anyhow::anyhow!("could not initialize custom provider transport"))
}

fn client(target: &DiscoveryTarget, http: impl HttpClientExt + 'static) -> OpenAI {
    let config = match target.api_key() {
        Some(key) => OpenAIConfig::new(key.expose()),
        None => OpenAIConfig::new("").with_auth(Auth::OptionalBearer),
    };
    config.with_base_url(target.base_url()).connect(http)
}

/// Verify the selected model and capture its advertised limits before the writer commits.
pub async fn validate_save(save: PreparedSave) -> Result<ValidatedSave, Error> {
    let discovery = Arc::new(ModelLimitDiscovery {
        model: save.model().to_owned(),
        limits: OnceLock::new(),
    });
    let http = ProviderHttp {
        discovery: Some(Arc::clone(&discovery)),
        ..provider_http()?
    };
    let client = client(save.target(), http);
    if !list_models(&client)
        .await?
        .iter()
        .any(|model| model.id == save.model())
    {
        return Err(Error::ModelUnavailable);
    }
    Ok(save.validated(discovery.limits.get().copied().unwrap_or_default()))
}

async fn list_models(client: &OpenAI) -> Result<ModelList, Error> {
    let started = Instant::now();
    let result = tokio::time::timeout(DISCOVERY_TIMEOUT, client.list_models()).await;
    let duration_ms = started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
    match result {
        Ok(Ok(models)) => {
            tracing::info!(
                duration_ms,
                model_count = models.len(),
                "Provider models listed"
            );
            Ok(models)
        }
        Ok(Err(error)) => Err(discovery_error(
            &error,
            !client.config().api_key.is_empty(),
            duration_ms,
        )),
        Err(_) => {
            tracing::warn!(
                duration_ms,
                code = "provider_discovery_timeout",
                "Provider model discovery timed out"
            );
            Err(Error::DiscoveryTimeout)
        }
    }
}

/// Return the selectable model IDs from a bounded request to the configured endpoint.
pub async fn discover(target: &DiscoveryTarget) -> Result<Vec<String>, Error> {
    let client = client(target, provider_http()?);
    let mut models: Vec<_> = list_models(&client)
        .await?
        .into_iter()
        .map(|model| model.id)
        .filter(|id| valid_model(id))
        .collect();
    models.sort_unstable();
    models.dedup();
    Ok(models)
}

fn discovery_error(error: &ProviderError, supplied_key: bool, duration_ms: u64) -> Error {
    let status = error.provider_response_status();
    let (failure, code) = if matches!(error, ProviderError::InvalidAuthentication(_))
        || matches!(
            status,
            Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        ) {
        let failure = if supplied_key {
            Error::AuthenticationFailed
        } else {
            Error::AuthenticationRequired
        };
        (failure, "provider_authentication_failed")
    } else if matches!(error, ProviderError::Http(error)
        if matches!(&**error, http_client::Error::Permanent(cause) if cause.is::<ModelListTooLarge>()))
    {
        (Error::ModelListTooLarge, "provider_model_list_too_large")
    } else {
        (Error::DiscoveryFailed, "provider_discovery_failed")
    };
    tracing::warn!(
        duration_ms,
        upstream_status = ?status.map(|status| status.as_u16()),
        code,
        "Provider model discovery failed"
    );
    failure
}

struct CachedConnection {
    model: Weak<AdmittedModel>,
    connection: RigConnection,
}

const MAX_CACHED_CONNECTIONS: usize = 8;
static CONNECTIONS: Mutex<VecDeque<CachedConnection>> = Mutex::new(VecDeque::new());

/// Resolve using the admitted metadata and credential, including on a cache miss.
pub(super) fn resolve(snapshot: &ModelAdmissionSnapshot) -> anyhow::Result<RigConnection> {
    let model = snapshot.model();
    let identity = Arc::downgrade(model);
    #[cfg(test)]
    if let Some(connection) = tests::overridden_connection(&identity) {
        return Ok(connection);
    }

    let mut cache = CONNECTIONS
        .lock()
        .expect("model connection cache lock poisoned");
    // Weak keys keep the cache from extending the lifetime of admission credentials.
    cache.retain(|entry| entry.model.strong_count() != 0);
    let entry = if let Some(index) = cache.iter().position(|entry| entry.model.ptr_eq(&identity)) {
        cache
            .remove(index)
            .expect("cached connection at matching index")
    } else {
        let connection = match &model.transport {
            ModelTransport::Builtin {
                provider,
                endpoint,
                key,
            } => connect_builtin(
                *provider,
                model.id(),
                endpoint.as_deref(),
                key,
                model.limits,
            )?,
            ModelTransport::Responses {
                configuration,
                revision,
                target,
            } => connect_responses(target, model.id(), *configuration, *revision, model.limits)?,
        };
        if cache.len() == MAX_CACHED_CONNECTIONS {
            cache.pop_front();
        }
        CachedConnection {
            model: identity,
            connection,
        }
    };
    let connection = entry.connection.clone();
    cache.push_back(entry);
    Ok(connection)
}

/// Construct a local Responses handler scoped to the saved configuration and revision.
fn connect_responses(
    target: &DiscoveryTarget,
    model_id: &str,
    id: Uuid,
    revision: i64,
    limits: ModelTokenLimits,
) -> anyhow::Result<RigConnection> {
    Ok(responses_with_http(
        client(target, provider_http()?),
        model_id,
        id,
        revision,
        limits,
    ))
}

fn responses_with_http(
    client: OpenAI,
    model_id: &str,
    id: Uuid,
    revision: i64,
    limits: ModelTokenLimits,
) -> RigConnection {
    let model = client.responses(model_id);
    let accepts = model.wire.accepts(model_id);
    model_connection(Provider::OpenAi, model_id, accepts, limits, |label| {
        ResponsesHandler::new(ModelAdapter::new(label, model), id, revision)
    })
}

#[cfg(any(target_os = "macos", windows))]
fn builtin_http() -> anyhow::Result<http_client::DynHttpClient> {
    static HTTP: LazyLock<reqwest::Result<http_client::DynHttpClient>> = LazyLock::new(|| {
        let client =
            network::public_service_client(network::Redirects::Provider, |builder| builder)?;
        Ok(http_client::DynHttpClient::new(ReqwestClient::from(client)))
    });
    HTTP.as_ref()
        .cloned()
        .map_err(|_| anyhow::anyhow!("could not initialize built-in provider transport"))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn builtin_http() -> anyhow::Result<http_client::DynHttpClient> {
    Ok(rig_reqwest::shared())
}

fn connect_builtin(
    provider: Provider,
    model_id: &str,
    endpoint: Option<&str>,
    key: &SecretValue,
    limits: ModelTokenLimits,
) -> anyhow::Result<RigConnection> {
    builtin_with_http(provider, model_id, endpoint, key, limits, builtin_http()?)
}

fn builtin_with_http(
    provider: Provider,
    model_id: &str,
    endpoint: Option<&str>,
    key: &SecretValue,
    limits: ModelTokenLimits,
    http: http_client::DynHttpClient,
) -> anyhow::Result<RigConnection> {
    let (model, accepts): (DynModel<Completion>, Accepts) = match provider {
        Provider::OpenAi => {
            let mut config = OpenAIConfig::new(key.expose());
            if let Some(url) = endpoint {
                config = config.with_base_url(url);
            }
            let model = config.connect(http).chat(model_id);
            let accepts = model.wire.accepts(model_id);
            (model.into(), accepts)
        }
        Provider::Anthropic => {
            let mut config = AnthropicConfig::new(key.expose());
            if let Some(url) = endpoint {
                config = config.with_base_url(url);
            }
            let mut wire = config.completion(model_id);
            // Rig supplies catalog limits. Messages requires a limit for gateway aliases too.
            wire.default_max_tokens.get_or_insert(1024);
            let accepts = wire.accepts(model_id);
            (
                Model::new(wire, messages::CheckedInputs(http)).into(),
                accepts,
            )
        }
    };
    Ok(model_connection(
        provider,
        model_id,
        accepts,
        limits,
        |label| WholeCompletions::new(ModelAdapter::<Completion>::new(label, model)),
    ))
}

fn model_connection<H: Serve + 'static>(
    provider: Provider,
    model_id: &str,
    accepts: Accepts,
    limits: ModelTokenLimits,
    handler: impl FnOnce(String) -> H,
) -> RigConnection {
    let provider = ProviderId::catalog(provider.name()).expect("built-in Rig provider");
    let known = Catalog::builtin().get(provider, model_id);
    // Rig's bare spec disables tools. Use the provider wire capabilities for gateway aliases.
    let mut spec = ModelSpec::new(provider, model_id)
        .with_tools(accepts.tools && known.as_ref().is_none_or(|known| known.spec.tools));
    spec.input.image = known
        .as_ref()
        .map_or(accepts.user_images, |known| known.spec.input.image);
    if let Some(known) = known {
        spec.context_window = known.spec.context_window;
        spec.max_input_tokens = known.spec.max_input_tokens;
        spec.max_output_tokens = known.spec.max_output_tokens;
    }
    // An advertised input capacity describes this connection, even if an alias matches the catalog.
    if limits.context_window.is_some() || limits.max_input_tokens.is_some() {
        spec.context_window = limits.context_window;
        spec.max_input_tokens = limits.max_input_tokens;
    }
    spec.max_output_tokens = limits.max_output_tokens.or(spec.max_output_tokens);
    let handler = handler(spec.reference());
    RigConnection {
        spec: spec.into(),
        handler: Handler(ErasedHandler::new(handler)),
    }
}

// Rig folds native history, usage and stop reasons into Done. Keep all earlier frames
// inside this call so cancellation or a retry can never publish a draft or run a tool.
struct WholeCompletions<H> {
    inner: H,
    first_content: Duration,
    idle: Duration,
    hard_cap: Duration,
}

impl<H> WholeCompletions<H> {
    fn new(inner: H) -> Self {
        Self {
            inner,
            first_content: Duration::from_secs(300),
            idle: Duration::from_secs(120),
            hard_cap: Duration::from_secs(60 * 60),
        }
    }
}

// ECS polls on Bevy's I/O pool, outside Tokio. Use the caller's clock when
// available (including paused time), otherwise Rig's executor-independent timer.
async fn sleep_until(deadline: TokioInstant) {
    if deadline <= TokioInstant::now() {
        return;
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::time::sleep_until(deadline).await;
    } else {
        rig_core::wasm_compat::sleep(deadline.saturating_duration_since(TokioInstant::now())).await;
    }
}

fn content_progress(event: &StreamEvent) -> bool {
    match event {
        StreamEvent::Text { text, .. }
        | StreamEvent::Reasoning { text, .. }
        | StreamEvent::Arguments { json: text, .. } => !text.is_empty(),
        StreamEvent::Start { .. } | StreamEvent::End { .. } => false,
    }
}

fn transport_timeout() -> Reply {
    Reply::Outcome(Err(ErrorReport::new(
        ErrorKind::Timeout,
        "model stream deadline exceeded",
    )
    .with_retryable(true)))
}

impl<H: Serve> Serve for WholeCompletions<H> {
    type Family = H::Family;

    fn descriptor(&self) -> HandlerDescriptor {
        self.inner.descriptor()
    }

    fn check(&self, kind: &EffectKind) -> Vec<UnsupportedOption> {
        self.inner.check(kind)
    }

    async fn serve(&self, mut kind: EffectKind, dispatch: Dispatch) -> Reply {
        let EffectKind::Completion { stream, .. } = &mut kind else {
            return self.inner.serve(kind, dispatch).await;
        };
        *stream = true;
        let start = TokioInstant::now();
        let hard_stop = start + self.hard_cap;
        let mut deadline = hard_stop.min(start + self.first_content);
        let mut events = tokio::select! {
            biased;
            _ = sleep_until(deadline) => return transport_timeout(),
            reply = self.inner.serve(kind, dispatch) => match reply {
                Reply::Outcome(_) => return reply,
                Reply::Stream(events) => events,
            },
        };
        let mut asks = super::collaboration::AskArguments::default();
        loop {
            let frame = tokio::select! {
                biased;
                _ = sleep_until(deadline) => return transport_timeout(),
                frame = events.next() => frame,
            };
            match frame {
                None => return Reply::Outcome(Err(stream_truncated())),
                Some(Err(error)) => return Reply::Outcome(Err(error)),
                Some(Ok(Relayed::Done(mut response))) => {
                    asks.validate(&mut response);
                    return Reply::Outcome(Ok(Answered::Completion(response)));
                }
                Some(Ok(Relayed::Item(Item::Event(event)))) => {
                    asks.observe(&event);
                    if content_progress(&event) {
                        deadline = hard_stop.min(TokioInstant::now() + self.idle);
                        #[cfg(test)]
                        let _ = tests::CONTENT_PROGRESS.try_with(|progress| progress.send(()));
                    }
                }
                _ => {}
            }
        }
    }
}
