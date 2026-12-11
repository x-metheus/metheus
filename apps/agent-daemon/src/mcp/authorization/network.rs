use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, SocketAddr};

use metheus_egress::AddressSelection;
use oauth2::http::header::{AUTHORIZATION, CONTENT_TYPE};
use oauth2::http::{Method, Response, StatusCode};
use reqwest::{Client, Url};
use rmcp::transport::auth::{OAuthHttpClient, OAuthHttpClientFuture, OAuthHttpRequest};
use serde::Deserialize;
use serde::de::IgnoredAny;
use tokio::time::timeout;
use url::{Host, Origin, form_urlencoded};

use super::Error;
use crate::network::{
    CONNECT_TIMEOUT, PinError, REQUEST_TIMEOUT, egress_client_builder, pinned_client, public_ip,
    system_lookup, trusted_local_ip,
};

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
        self.client_with_lookup(url, system_lookup).await
    }

    async fn client_with_lookup(
        &self,
        url: &Url,
        lookup: impl AsyncFnOnce(&str, u16) -> io::Result<Vec<SocketAddr>>,
    ) -> Result<Client, Error> {
        self.validate_url(url)?;
        let trusted = self.trusted_origins.contains(&url.origin());
        pinned_client(
            egress_client_builder(),
            url,
            AddressSelection::KeepAllowed,
            lookup,
            |ip| {
                if url.scheme() == "http" {
                    ip.is_loopback()
                } else {
                    allows_ip(ip, trusted)
                }
            },
        )
        .await
        .map_err(|error| match error {
            PinError::InvalidUrl => Error::InvalidSetup,
            _ => Error::DiscoveryFailed,
        })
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
    public_ip(ip) || (trusted && trusted_local_ip(ip))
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
        let mut body = crate::network::read_bounded(&mut response, BODY_LIMIT)
            .await
            .map_err(|_| Error::DiscoveryFailed)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_oauth_endpoint_with_a_long_query() {
        let url = Url::parse(&format!(
            "https://auth.example.org/token?resource={}",
            "a".repeat(9 * 1024),
        ))
        .expect("valid fixture URL");
        Network::default()
            .validate_url(&url)
            .expect("accept a valid token endpoint with a long query");
    }

    #[tokio::test]
    async fn keeps_public_dns_addresses_for_untrusted_https_origins() {
        let network = Network::default();
        let url = Url::parse("https://api.example.org").expect("valid fixture URL");
        let public = "8.8.8.8:443".parse().expect("public fixture address");
        let private = "10.0.0.1:443".parse().expect("private fixture address");
        network
            .client_with_lookup(&url, async |host, port| {
                assert_eq!((host, port), ("api.example.org", 443));
                Ok(vec![private, public])
            })
            .await
            .expect("pin a client using the public address");
        let result = network
            .client_with_lookup(&url, async |_, _| Ok(vec![private]))
            .await;
        assert!(matches!(result, Err(Error::DiscoveryFailed)));
    }

    #[tokio::test]
    async fn keeps_only_loopback_dns_addresses_for_http_origins() {
        let mut network = Network::default();
        let url = Url::parse("http://localhost").expect("valid fixture URL");
        network.trust_origin(&url).expect("trust loopback origin");
        let loopback = "127.0.0.1:80".parse().expect("loopback fixture address");
        let private = "10.0.0.1:80".parse().expect("private fixture address");
        let public = "8.8.8.8:80".parse().expect("public fixture address");
        network
            .client_with_lookup(&url, async |host, port| {
                assert_eq!((host, port), ("localhost", 80));
                Ok(vec![private, loopback, public])
            })
            .await
            .expect("pin a client using the loopback address");
        let result = network
            .client_with_lookup(&url, async |_, _| Ok(vec![private, public]))
            .await;
        assert!(matches!(result, Err(Error::DiscoveryFailed)));
    }
}
