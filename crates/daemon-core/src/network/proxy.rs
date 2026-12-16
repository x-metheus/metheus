//! Decide once per outgoing request, before reqwest checks its connection pool.
//! The middleware's inner client is direct. Keep at most one other pool, scoped
//! to the most recent proxy and credentials for this service.

#[cfg(feature = "test-util")]
pub(super) mod fixture;
#[cfg(test)]
mod tests;

use std::{env, sync::Mutex};

use anyhow::{Context, Result};
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use proxy_watch::{ProxyConfig, ProxyEntry, ProxyStep, Scheme};
use reqwest::{Client, ClientBuilder, Proxy, Request, Response, Url};
use reqwest_middleware::{Middleware, Next};

use super::{Redirects, ServiceClient};

/// Builds a client for configured services. Direct and proxied pools use
/// the same transport settings and share the redirect policy.
pub fn public_service_client(
    redirects: Redirects,
    configure: impl Fn(ClientBuilder) -> ClientBuilder + Send + Sync + 'static,
) -> reqwest::Result<ServiceClient> {
    let proxies = Proxies::from_env();
    routed_client(redirects, configure, move |url| {
        proxies.select(url, || {
            #[cfg(feature = "test-util")]
            if let Some(config) = fixture::model_settings() {
                return Ok(config);
            }
            proxy_watch::read().context("read system proxy settings")
        })
    })
}

#[derive(Default)]
struct Proxies {
    http: String,
    https: String,
    all: String,
    no: String,
    cgi: bool,
}

impl Proxies {
    fn from_env() -> Self {
        let read = |key: &str| {
            env::var(key)
                .or_else(|_| env::var(key.to_ascii_lowercase()))
                .unwrap_or_default()
        };
        Self {
            http: read("HTTP_PROXY"),
            https: read("HTTPS_PROXY"),
            all: read("ALL_PROXY"),
            no: read("NO_PROXY"),
            cgi: env::var_os("REQUEST_METHOD").is_some(),
        }
    }

    fn select(
        &self,
        url: &Url,
        system: impl FnOnce() -> Result<ProxyConfig>,
    ) -> Result<Option<Intercept>> {
        if self.cgi {
            return Ok(None);
        }
        let (scheme, explicit) = match url.scheme() {
            "http" => (Scheme::Http, &self.http),
            "https" => (Scheme::Https, &self.https),
            _ => anyhow::bail!("unsupported service URL scheme"),
        };
        let uri = url.as_str().parse().context("invalid service URI")?;
        let matcher = Matcher::builder().no(&self.no);
        // A non-empty scheme variable masks the system proxy, even if it
        // ultimately falls back to ALL_PROXY. Keep hyper-util's parsing.
        // Use the active store's manual rules even when auto-detection is
        // enabled. Only a missing entry may fall through to ALL_PROXY.
        if explicit.is_empty()
            && let Some(source) = system()?.primary()
            && let Some(manual) = &source.settings.manual
            && let Some(entry) = manual.entry_for(scheme)
        {
            if entry.is_disabled() || manual.bypass.matches_url(url) {
                return Ok(None);
            }
            let ProxyEntry::Use(endpoint) = entry else {
                anyhow::bail!("unusable system proxy setting");
            };
            let address = ProxyStep::Proxy(endpoint.clone())
                .to_url()
                .context("invalid system proxy address")?;
            return Ok(matcher.all(address.as_str()).build().intercept(&uri));
        }
        Ok(matcher
            .http(&self.http)
            .https(&self.https)
            .all(&self.all)
            .build()
            .intercept(&uri))
    }
}

fn routed_client(
    redirects: Redirects,
    configure: impl Fn(ClientBuilder) -> ClientBuilder + Send + Sync + 'static,
    select: impl Fn(&Url) -> Result<Option<Intercept>> + Send + Sync + 'static,
) -> reqwest::Result<ServiceClient> {
    let builder = move || {
        configure(Client::builder())
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
    };
    let mut client = reqwest_middleware::ClientBuilder::new(builder().build()?);
    // Redirects must re-enter routing for every hop, even within an origin.
    if !matches!(redirects, Redirects::None) {
        client = client.with(redirects);
    }
    Ok(client
        .with(Routes {
            builder,
            select,
            cached: Mutex::new(None),
        })
        .build())
}

struct Routes<B, S> {
    builder: B,
    select: S,
    cached: Mutex<Option<(Intercept, Client)>>,
}

impl<B: Fn() -> ClientBuilder, S> Routes<B, S> {
    fn proxied(&self, route: Intercept) -> reqwest_middleware::Result<Client> {
        // This build has no SOCKS transport. Never send a direct request or
        // silently discard the credentials of an unsupported proxy.
        if !matches!(route.uri().scheme_str(), Some("http" | "https")) {
            return Err(reqwest_middleware::Error::Middleware(anyhow::anyhow!(
                "unsupported proxy scheme"
            )));
        }
        let mut cached = self.cached.lock().expect("proxy client lock poisoned");
        if let Some((previous, client)) = &*cached
            && previous.uri() == route.uri()
            && previous.basic_auth() == route.basic_auth()
        {
            return Ok(client.clone());
        }
        // reqwest applies this header to HTTP proxy requests and HTTPS CONNECT.
        let mut proxy = Proxy::all(route.uri().to_string())?;
        if let Some(auth) = route.basic_auth() {
            proxy = proxy.custom_http_auth(auth.clone());
        }
        let client = (self.builder)().proxy(proxy).build()?;
        *cached = Some((route, client.clone()));
        Ok(client)
    }
}

#[async_trait::async_trait]
impl<B, S> Middleware for Routes<B, S>
where
    B: Fn() -> ClientBuilder + Sync + Send + 'static,
    S: Fn(&Url) -> Result<Option<Intercept>> + Sync + Send + 'static,
{
    async fn handle(
        &self,
        request: Request,
        extensions: &mut http::Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<Response> {
        match (self.select)(request.url()).map_err(reqwest_middleware::Error::Middleware)? {
            None => next.run(request, extensions).await,
            Some(route) => Ok(self.proxied(route)?.execute(request).await?),
        }
    }
}
