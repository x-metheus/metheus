use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use oauth2::http::header::{AUTHORIZATION, CONTENT_TYPE};
use oauth2::http::{Method, Response, StatusCode};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, Url};
use rmcp::transport::auth::{OAuthHttpClient, OAuthHttpClientFuture, OAuthHttpRequest};
use serde::Deserialize;
use serde::de::IgnoredAny;
use tokio::net::lookup_host;
use tokio::time::timeout;
use url::{Host, Origin, form_urlencoded};

use super::Error;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const BODY_LIMIT: usize = 1024 * 1024;

/// Public HTTPS by default, with explicit operator/test exceptions per origin.
#[derive(Clone, Debug, Default)]
pub(crate) struct Network {
    trusted_origins: HashSet<Origin>,
}

impl Network {
    /// Allow loopback/private addresses for the supplied origin. Plain HTTP is
    /// accepted for loopback fixtures. Configure this from daemon-owned input.
    pub(crate) fn trust_origin(&mut self, url: &Url) -> Result<(), Error> {
        if !web_url(url) || (url.scheme() != "https" && !loopback_host(url)) {
            return Err(Error::InvalidSetup);
        }
        self.trusted_origins.insert(url.origin());
        Ok(())
    }

    pub(super) fn validate_url(&self, url: &Url) -> Result<(), Error> {
        let trusted = self.trusted_origins.contains(&url.origin());
        if !web_url(url) || (url.scheme() != "https" && !(trusted && loopback_host(url))) {
            return Err(Error::InvalidSetup);
        }
        let allowed = match url.host() {
            Some(Host::Ipv4(ip)) => allows_ip(ip.into(), trusted),
            Some(Host::Ipv6(ip)) => allows_ip(ip.into(), trusted),
            Some(Host::Domain(host)) => {
                let host = host.trim_end_matches('.');
                !matches!(
                    host,
                    "metadata" | "metadata.google.internal" | "metadata.azure.internal"
                ) && (trusted || !loopback_host(url))
            }
            None => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(Error::InvalidSetup)
        }
    }

    pub(super) async fn challenge(&self, url: &Url) -> Option<String> {
        let response = timeout(CONNECT_TIMEOUT, async {
            self.client(url)
                .await?
                .get(url.clone())
                .header(
                    reqwest::header::ACCEPT,
                    "application/json, text/event-stream",
                )
                .send()
                .await
                .map_err(|_| Error::DiscoveryFailed)
        })
        .await
        .ok()?
        .ok()?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return None;
        }
        response
            .headers()
            .get_all(reqwest::header::WWW_AUTHENTICATE)
            .iter()
            .find_map(|value| {
                let value = value.to_str().ok()?;
                let scheme = value.split_ascii_whitespace().next()?;
                (value.len() <= 8 * 1024 && scheme.eq_ignore_ascii_case("bearer"))
                    .then(|| value.to_owned())
            })
    }

    async fn client(&self, url: &Url) -> Result<Client, Error> {
        self.validate_url(url)?;
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(CONNECT_TIMEOUT);
        if let Some(Host::Domain(host)) = url.host() {
            let port = url.port_or_known_default().ok_or(Error::InvalidSetup)?;
            let trusted = self.trusted_origins.contains(&url.origin());
            let addresses: Vec<_> = lookup_host((host, port))
                .await
                .map_err(|_| Error::DiscoveryFailed)?
                .filter(|address| {
                    if url.scheme() == "http" {
                        address.ip().is_loopback()
                    } else {
                        allows_ip(address.ip(), trusted)
                    }
                })
                .collect();
            if addresses.is_empty() {
                return Err(Error::DiscoveryFailed);
            }
            // Pin the checked lookup for the actual connection. Keep the URL's
            // hostname for HTTP routing and TLS certificate verification.
            builder = builder.dns_resolver(Arc::new(PinnedAddresses(addresses)));
        }
        builder.build().map_err(|_| Error::DiscoveryFailed)
    }
}

struct PinnedAddresses(Vec<SocketAddr>);

impl Resolve for PinnedAddresses {
    fn resolve(&self, _: Name) -> Resolving {
        let addresses = Box::new(self.0.clone().into_iter()) as Addrs;
        Box::pin(std::future::ready(Ok(addresses)))
    }
}

pub(super) fn web_url(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "http")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

fn loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            host == "localhost" || host.ends_with(".localhost")
        }
        None => false,
    }
}

fn allows_ip(ip: IpAddr, trusted: bool) -> bool {
    match ip {
        IpAddr::V4(ip) => allows_ipv4(ip, trusted),
        IpAddr::V6(ip) => allows_ipv6(ip, trusted),
    }
}

fn allows_ipv4(ip: Ipv4Addr, trusted: bool) -> bool {
    let [a, b, c, _] = ip.octets();
    if matches!(ip.octets(), [100, 100, 100, 200] | [168, 63, 129, 16]) {
        return false;
    }
    if ip.is_loopback() || ip.is_private() || (a == 100 && (64..=127).contains(&b)) {
        return trusted;
    }
    !matches!(
        (a, b, c),
        (0 | 240..=255, _, _)
            | (169, 254, _)
            | (192, 0, 0 | 2)
            | (192, 88, 99)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
    ) && !ip.is_multicast()
}

fn allows_ipv6(ip: Ipv6Addr, trusted: bool) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return allows_ipv4(v4, trusted);
    }
    let [first, second, ..] = ip.segments();
    if ip.is_loopback() || first & 0xfe00 == 0xfc00 {
        return trusted;
    }
    // Restrict to global unicast, excluding tunneling, special-purpose and
    // documentation ranges. Other embedded IPv4 forms fall outside this set.
    first & 0xe000 == 0x2000
        && !matches!(
            (first, second),
            (0x2001, 0..=0x01ff | 0x0db8) | (0x2002 | 0x3fff, _)
        )
}

pub(super) struct Http {
    network: Network,
    refresh_resource: Option<String>,
}

impl Http {
    pub(super) fn new(network: Network, refresh_resource: Option<String>) -> Self {
        Self {
            network,
            refresh_resource,
        }
    }

    async fn execute_inner(&self, request: OAuthHttpRequest) -> Result<Response<Vec<u8>>, Error> {
        let url =
            Url::parse(&request.request.uri().to_string()).map_err(|_| Error::InvalidSetup)?;
        let client = self.network.client(&url).await?;
        let (mut parts, mut body) = request.request.into_parts();
        let is_get = parts.method == Method::GET;
        let registration = parts.method == Method::POST
            && parts
                .headers
                .get(CONTENT_TYPE)
                .is_some_and(|value| value == "application/json");
        let registered_redirects = if registration {
            Some(
                serde_json::from_slice::<Redirects>(&body)
                    .map_err(|_| Error::RegistrationFailed)?,
            )
        } else {
            None
        };
        if let Some(authorization) = parts.headers.get_mut(AUTHORIZATION) {
            authorization.set_sensitive(true);
        }
        if let Some(resource) = &self.refresh_resource {
            // rmcp uses its parsed base URL on refresh. Keep the exact resource
            // identifier from discovery if URL parsing changed its spelling.
            let mut form = form_urlencoded::Serializer::new(String::new());
            for (key, value) in form_urlencoded::parse(&body) {
                form.append_pair(&key, if key == "resource" { resource } else { &value });
            }
            body = form.finish().into_bytes();
        }
        let mut response = client
            .request(parts.method, url.clone())
            .headers(parts.headers)
            .body(body)
            .send()
            .await
            .map_err(|_| Error::DiscoveryFailed)?;
        let status = response.status();
        // rmcp follows same-origin discovery redirects itself. Do not redirect
        // registration, exchange or refresh POSTs, even if the SDK asks to follow.
        if !is_get && status.is_redirection() {
            return Err(Error::DiscoveryFailed);
        }
        let headers = std::mem::take(response.headers_mut());
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::DiscoveryFailed)? {
            if chunk.len() > BODY_LIMIT - body.len() {
                return Err(Error::DiscoveryFailed);
            }
            body.extend_from_slice(&chunk);
        }
        if is_get && status == StatusCode::OK {
            validate_issuer_origin(&url, &body)?;
        } else if let Some(registered) = registered_redirects {
            if status.is_success() {
                let returned = serde_json::from_slice::<Redirects>(&body)
                    .map_err(|_| Error::RegistrationFailed)?;
                if returned.redirect_uris != registered.redirect_uris {
                    return Err(Error::RegistrationFailed);
                }
            }
        } else if !is_get && status != StatusCode::OK {
            // Preserve definitive refresh rejection. rmcp's exchange parser can
            // otherwise accept a token-shaped body even on an unsuccessful POST.
            let rejected = status == StatusCode::BAD_REQUEST
                && serde_json::from_slice::<OAuthErrorResponse>(&body)
                    .is_ok_and(|error| error.error == "invalid_grant");
            body.clear();
            if rejected {
                body.extend_from_slice(br#"{"error":"invalid_grant"}"#);
            }
        }
        let mut result = Response::new(body);
        *result.status_mut() = status;
        *result.headers_mut() = headers;
        *result.version_mut() = response.version();
        Ok(result)
    }
}

impl OAuthHttpClient for Http {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            let limit = request
                .timeout
                .map_or(REQUEST_TIMEOUT, |requested| requested.min(REQUEST_TIMEOUT));
            Ok(timeout(limit, self.execute_inner(request))
                .await
                .map_err(|_| Error::DiscoveryFailed)??)
        })
    }
}

#[derive(Deserialize)]
struct IssuerDocument {
    issuer: String,
    #[serde(rename = "authorization_endpoint")]
    _authorization_endpoint: IgnoredAny,
    #[serde(rename = "token_endpoint")]
    _token_endpoint: IgnoredAny,
}

fn validate_issuer_origin(url: &Url, body: &[u8]) -> Result<(), Error> {
    if let Ok(document) = serde_json::from_slice::<IssuerDocument>(body) {
        let issuer = Url::parse(&document.issuer).map_err(|_| Error::DiscoveryFailed)?;
        if issuer.origin() != url.origin() {
            return Err(Error::DiscoveryFailed);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Redirects {
    redirect_uris: Vec<String>,
}

#[derive(Deserialize)]
struct OAuthErrorResponse {
    error: String,
}
