//! Built-in public Web search using operator-configured providers.

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::HeaderValue;
use reqwest::{Request, Url};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::approvals::{self, Authorization, Check, Proposal, ReviewArguments};
use crate::network::{self, Redirects, ServiceClient as Client};
use crate::read_retry::{ReadRetry, transient_http, transient_status};
use crate::store::Store;
use crate::store::web_search::Provider as WebSearchProvider;

pub const NAME: &str = "web_search";
// Keep queries within Brave's documented limits for either provider.
const MAX_QUERY_CHARS: usize = 600;
const MAX_QUERY_WORDS: usize = 75;
const MAX_RESULTS: usize = 5;
const MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_TITLE_CHARS: usize = 200;
const MAX_SNIPPET_CHARS: usize = 1_000;
const MAX_URL_BYTES: usize = 4_096;

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub query: String,
    /// Defaults to the active provider.
    pub provider: Option<WebSearchProvider>,
}

pub async fn execute<F: Future<Output = Result<Vec<u8>, AttemptFailure>>>(
    store: &Store,
    client: &Client,
    bot: Uuid,
    source: Option<approvals::Source>,
    args: Args,
    authorize: impl AsyncFnOnce(&Store, Proposal, Check) -> Result<Option<Authorization>>,
    mut send: impl FnMut(Request) -> F,
) -> Result<SearchReply, Failure> {
    let config = store
        .web_search_configuration()
        .await
        .map_err(|_| Failure::SettingsUnavailable)?;
    let kind = args
        .provider
        .or(config.default_provider)
        .ok_or(Failure::ProviderRequired)?;
    if config.key(kind).is_none() {
        return Err(Failure::ProviderUnconfigured);
    }
    let query = args.query.trim();
    if query.is_empty()
        || query.chars().count() > MAX_QUERY_CHARS
        || query.split_whitespace().count() > MAX_QUERY_WORDS
    {
        return Err(Failure::InvalidQuery);
    }
    let proposal = Proposal {
        display: None,
        bot,
        source,
        target: format!("Public Web · {}", kind.id()).into(),
        tool: NAME.into(),
        operation: query.into(),
        arguments: ReviewArguments::PublicWeb(json!({"query":query, "provider":kind})),
    };
    let check = Check::bot_exists(bot);
    let authorization = authorize(store, proposal, check.clone())
        .await
        .map_err(|_| Failure::ApprovalUnavailable)?
        .ok_or(Failure::ApprovalDenied)?;
    let revision = Some(authorization.revision());
    if !store
        .approval_is_current(revision, check.clone())
        .await
        .map_err(|_| Failure::ApprovalUnavailable)?
    {
        return Err(Failure::ApprovalDenied);
    }
    // Re-read the reviewed provider's effective credential after approval so a removed or rotated key takes effect immediately.
    let current = store
        .web_search_configuration()
        .await
        .map_err(|_| Failure::SettingsUnavailable)?;
    let key = current.key(kind).ok_or(Failure::ProviderUnconfigured)?;
    let provider = Provider { kind, key, client };
    let mut retries = ReadRetry::default();
    let body = loop {
        let request = provider.request(query)?;
        match send(request).await {
            Ok(body) => break body,
            Err(failure) => {
                if !failure.transient
                    || !matches!(authorization, Authorization::Automatic(_))
                    || !retries.wait().await
                {
                    return Err(failure.error);
                }
            }
        }
        let settings = store
            .web_search_configuration()
            .await
            .map_err(|_| Failure::SettingsUnavailable)?;
        if settings.key(kind) != Some(key)
            || (args.provider.is_none() && settings.default_provider != Some(kind))
            || !store
                .approval_is_current(revision, check.clone())
                .await
                .map_err(|_| Failure::ApprovalUnavailable)?
        {
            return Err(Failure::ApprovalDenied);
        }
    };
    provider.reply(&body)
}

pub fn search_client() -> Result<Client> {
    network::public_service_client(Redirects::None, |builder| {
        builder.https_only(true).retry(reqwest::retry::never())
    })
    .context("build the Web search HTTP client")
}

pub struct AttemptFailure {
    pub error: Failure,
    pub transient: bool,
}

pub async fn send(client: &Client, request: Request) -> Result<Vec<u8>, AttemptFailure> {
    // A search attempt includes proxy selection, dispatch and the bounded body read.
    tokio::time::timeout(Duration::from_secs(15), send_and_read(client, request))
        .await
        .map_err(|_| AttemptFailure {
            error: Failure::TimedOut,
            transient: true,
        })?
}

async fn send_and_read(client: &Client, request: Request) -> Result<Vec<u8>, AttemptFailure> {
    let mut reply = client.execute(request).await.map_err(|error| {
        #[cfg(any(windows, target_os = "macos"))]
        let reqwest_middleware::Error::Reqwest(error) = error else {
            return AttemptFailure {
                error: Failure::NetworkUnavailable,
                transient: false,
            };
        };
        network_error(error)
    })?;
    if !reply.status().is_success() {
        let error = match reply.status() {
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
                Failure::ProviderKeyRejected
            }
            reqwest::StatusCode::TOO_MANY_REQUESTS => Failure::RateLimited,
            _ => Failure::ProviderRejected,
        };
        return Err(AttemptFailure {
            error,
            transient: transient_status(reply.status()),
        });
    }
    crate::network::read_bounded(&mut reply, MAX_BODY_BYTES)
        .await
        .map_err(|error| match error {
            crate::network::ReadBoundedError::Transport(error) => network_error(error),
            crate::network::ReadBoundedError::TooLarge => AttemptFailure {
                error: Failure::ResponseTooLarge,
                transient: false,
            },
        })
}

fn network_error(error: reqwest::Error) -> AttemptFailure {
    // Reqwest errors can contain the full URL, including the search query.
    AttemptFailure {
        transient: transient_http(&error),
        error: if error.is_timeout() {
            Failure::TimedOut
        } else {
            Failure::NetworkUnavailable
        },
    }
}

struct Provider<'config> {
    kind: WebSearchProvider,
    key: &'config str,
    client: &'config Client,
}

impl Provider<'_> {
    fn request(&self, query: &str) -> Result<Request, Failure> {
        let request = match self.kind {
            WebSearchProvider::Brave => {
                // Both saved and environment keys are validated before use.
                let mut token = HeaderValue::from_str(self.key).expect("validated Brave API key");
                token.set_sensitive(true);
                let mut url = Url::parse("https://api.search.brave.com/res/v1/web/search")
                    .expect("valid Brave Search API URL");
                url.query_pairs_mut()
                    .append_pair("q", query)
                    .append_pair("count", &MAX_RESULTS.to_string())
                    .append_pair("result_filter", "web")
                    .append_pair("text_decorations", "false");
                self.client.get(url).header("X-Subscription-Token", token)
            }
            WebSearchProvider::Tavily => self
                .client
                .post("https://api.tavily.com/search")
                .bearer_auth(self.key)
                .json(
                    &json!({"query": query, "max_results": MAX_RESULTS, "search_depth": "basic"}),
                ),
        };
        request
            .header(reqwest::header::ACCEPT, "application/json")
            .build()
            .map_err(|_| Failure::RequestBuild)
    }

    #[cfg(test)]
    async fn search(
        self,
        query: &str,
        send: impl AsyncFnOnce(Request) -> Result<Vec<u8>, Failure>,
    ) -> Result<SearchReply, Failure> {
        let body = send(self.request(query)?).await?;
        self.reply(&body)
    }

    fn reply(&self, body: &[u8]) -> Result<SearchReply, Failure> {
        let entries = match self.kind {
            WebSearchProvider::Brave => serde_json::from_slice::<BraveReply>(body)
                .map(|reply| reply.web.map_or_else(Vec::new, |web| web.results)),
            WebSearchProvider::Tavily => {
                serde_json::from_slice::<TavilyReply>(body).map(|reply| reply.results)
            }
        }
        .map_err(|_| Failure::InvalidResponse)?;

        let mut seen = HashSet::new();
        let results = entries
            .into_iter()
            .filter_map(|entry| self.source(entry))
            .filter(|entry| seen.insert(entry.url.clone()))
            .take(MAX_RESULTS)
            .collect();
        Ok(SearchReply {
            provider: self.kind,
            results,
        })
    }

    fn source(&self, entry: ProviderResult) -> Option<SearchResult> {
        let url = Url::parse(&entry.url).ok()?;
        let snippet = entry.snippet.as_deref().unwrap_or_default();
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.as_str().len() > MAX_URL_BYTES
            || [entry.title.as_str(), &entry.url, snippet]
                .iter()
                .any(|text| text.contains(self.key))
            || url
                .query_pairs()
                .any(|(name, value)| name.contains(self.key) || value.contains(self.key))
        {
            return None;
        }
        Some(SearchResult {
            title: entry.title.trim().chars().take(MAX_TITLE_CHARS).collect(),
            url: url.into(),
            snippet: snippet.trim().chars().take(MAX_SNIPPET_CHARS).collect(),
        })
    }
}

#[derive(Deserialize)]
struct BraveReply {
    #[serde(rename = "type")]
    _kind: BraveReplyKind,
    web: Option<BraveWeb>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BraveReplyKind {
    Search,
}

#[derive(Deserialize)]
struct BraveWeb {
    results: Vec<ProviderResult>,
}

#[derive(Deserialize)]
struct TavilyReply {
    results: Vec<ProviderResult>,
}

#[derive(Deserialize)]
struct ProviderResult {
    title: String,
    url: String,
    #[serde(alias = "description", alias = "content")]
    snippet: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SearchReply {
    provider: WebSearchProvider,
    results: Vec<SearchResult>,
}

#[derive(Debug, Serialize)]
struct SearchResult {
    title: String,
    url: String,
    snippet: String,
}

#[derive(Debug)]
pub enum Failure {
    SettingsUnavailable,
    ProviderRequired,
    ProviderUnconfigured,
    InvalidQuery,
    ApprovalUnavailable,
    ApprovalDenied,
    ProviderKeyRejected,
    RateLimited,
    ProviderRejected,
    ResponseTooLarge,
    TimedOut,
    NetworkUnavailable,
    RequestBuild,
    InvalidResponse,
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::SettingsUnavailable => "The daemon could not read Web search settings.",
            Self::ProviderRequired => {
                "No Web search provider is configured. Configure one in daemon Settings."
            }
            Self::ProviderUnconfigured => "The chosen Web search provider is not configured.",
            Self::InvalidQuery => {
                return write!(
                    formatter,
                    "Provide a nonempty Web search query of at most {MAX_QUERY_CHARS} characters and {MAX_QUERY_WORDS} words.",
                );
            }
            Self::ApprovalUnavailable => "The daemon could not authorize the Web search.",
            Self::ApprovalDenied => "The Web search was denied or its approval expired.",
            Self::ProviderKeyRejected => {
                "The Web search provider rejected the request. Check the daemon's provider key."
            }
            Self::RateLimited => "The Web search provider rate limited this request.",
            Self::ProviderRejected => "The Web search provider rejected the request.",
            Self::ResponseTooLarge => "The Web search provider returned too much data.",
            Self::TimedOut => "The Web search provider timed out.",
            Self::NetworkUnavailable => "The Web search provider could not be reached.",
            Self::RequestBuild => "The daemon could not build the Web search request.",
            Self::InvalidResponse => "The Web search provider returned an invalid response.",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for Failure {}
