//! Canonical destination validation, per-hop DNS pinning, and bounded responses.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use metheus_credential_redaction::Scrubber;
use metheus_egress::AddressSelection;
use reqwest::header::{HeaderMap, HeaderName};
use reqwest::{Client, Response};
use serde_json::{Value, json};
use url::{Host, Url};

use super::Failure;
use metheus_daemon_core::network::{self, PinError, URL_LIMIT};
use metheus_daemon_core::read_retry::{transient_io, transient_status};
use metheus_daemon_core::store::vault::{AddressPolicy, normalize_host_binding};

const DNS_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_LIMIT: usize = 8 * 1024;

pub(super) struct Destination(pub(super) Url);

pub(super) fn destination(raw: &str) -> Result<Destination, Failure> {
    let destination = Destination::parse(raw)?;
    if destination
        .ip()
        .is_some_and(|ip| !destination.allows_ip(ip))
    {
        return Err(Failure::NetworkClass);
    }
    Ok(destination)
}

impl Destination {
    fn parse(raw: &str) -> Result<Self, Failure> {
        check_url_text(raw)?;
        let (_, rest) = raw.split_once("://").ok_or(Failure::InvalidUrl)?;
        check_authority(rest)?;
        let mut url = Url::parse(raw).map_err(|_| Failure::InvalidUrl)?;
        if !matches!(url.scheme(), "http" | "https") || url.port() == Some(0) {
            return Err(Failure::InvalidUrl);
        }
        if let Some(domain) = url.domain() {
            let canonical = normalize_host_binding(domain).map_err(|_| Failure::InvalidUrl)?;
            if canonical != domain {
                url.set_host(Some(&canonical))
                    .map_err(|_| Failure::InvalidUrl)?;
            }
        }
        if url.host().is_none() || url.as_str().len() > URL_LIMIT {
            return Err(Failure::InvalidUrl);
        }
        Ok(Self(url))
    }

    pub(super) fn matches(&self, binding: &str) -> bool {
        let Ok(binding) = normalize_host_binding(binding) else {
            return false;
        };
        let (scheme, authority, default_port) = match binding.strip_prefix("http://") {
            Some(authority) => ("http", authority, 80),
            None => ("https", binding.as_str(), 443),
        };
        if self.0.scheme() != scheme {
            return false;
        }
        if let Some(suffix) = authority.strip_prefix("*.") {
            return self.0.port().is_none()
                && self.0.domain().is_some_and(|domain| {
                    domain
                        .split_once('.')
                        .is_some_and(|(_, tail)| tail == suffix)
                });
        }
        let Some(host) = self.0.host_str() else {
            return false;
        };
        match authority.strip_prefix(host) {
            Some("") => self.0.port_or_known_default() == Some(default_port),
            Some(tail) => {
                tail.strip_prefix(':').and_then(|port| port.parse().ok()) == self.0.port()
                    && self.0.port().is_some()
            }
            None => false,
        }
    }

    fn ip(&self) -> Option<IpAddr> {
        match self.0.host()? {
            Host::Ipv4(ip) => Some(ip.into()),
            Host::Ipv6(ip) => Some(ip.into()),
            Host::Domain(_) => None,
        }
    }

    fn allows_ip(&self, ip: IpAddr) -> bool {
        let policy = if self.0.scheme() == "http" {
            AddressPolicy::PrivateHttp
        } else {
            AddressPolicy::PublicHttps
        };
        policy.allows(ip)
    }

    pub(super) fn same_origin(&self, other: &Self) -> bool {
        self.0.origin() == other.0.origin()
    }

    pub(super) fn redirect(&self, location: &str) -> Result<Self, Failure> {
        check_url_text(location)?;
        if let Some(rest) = location.strip_prefix("//") {
            check_authority(rest)?;
        } else if Url::parse(location).is_ok() {
            return Self::parse(location);
        }
        let url = self.0.join(location).map_err(|_| Failure::InvalidUrl)?;
        Self::parse(url.as_str())
    }

    pub(super) fn origin(&self, scrubber: &Scrubber) -> Value {
        json!({
            "scheme": self.0.scheme(),
            "host": scrubber.redact(self.0.host_str().unwrap_or_default()),
            "port": self.0.port_or_known_default(),
        })
    }

    pub(super) async fn client(&self) -> Result<Client, Failure> {
        self.client_with_lookup(lookup_bound_host).await
    }

    async fn client_with_lookup(
        &self,
        lookup: impl AsyncFnOnce(&str, u16) -> io::Result<Vec<SocketAddr>>,
    ) -> Result<Client, Failure> {
        network::pinned_client(
            network::uncompressed_egress_client_builder(),
            &self.0,
            AddressSelection::RequireAll,
            lookup,
            |ip| self.allows_ip(ip),
        )
        .await
        .map_err(|error| match error {
            PinError::InvalidUrl => Failure::InvalidUrl,
            PinError::DisallowedAddress => Failure::NetworkClass,
            PinError::Lookup(error) if transient_io(&error) => Failure::TransientTransport,
            PinError::Lookup(_) | PinError::Build => Failure::Transport,
        })
    }
}

async fn lookup_bound_host(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let absolute;
    let name = if host == "localhost" {
        // The system hosts file can provide the special-use loopback name.
        host
    } else {
        absolute = format!("{host}.");
        &absolute
    };
    tokio::time::timeout(DNS_TIMEOUT, network::system_lookup(name, port))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DNS lookup timed out"))?
}

fn check_url_text(raw: &str) -> Result<(), Failure> {
    if raw.len() > URL_LIMIT
        || raw.contains(['\\', '#'])
        || raw.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(Failure::InvalidUrl);
    }
    Ok(())
}

fn check_authority(rest: &str) -> Result<(), Failure> {
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains(['%', '@', '{', '}']) || authority.ends_with(':')
    {
        return Err(Failure::InvalidUrl);
    }
    Ok(())
}

pub(super) async fn read_response(
    method: reqwest::Method,
    response: Response,
    request: Value,
    scrubber: &Scrubber,
    sensitive: impl Fn(&HeaderName) -> bool,
) -> Result<Value, Failure> {
    let status = response.status();
    let (headers, mut truncated) = response_headers(response.headers(), scrubber, sensitive);
    let empty = method == reqwest::Method::HEAD
        || matches!(status.as_u16(), 204 | 205 | 304)
        || response.content_length() == Some(0);
    let (content, omitted) = if empty {
        (String::new(), None)
    } else {
        let body = network::read_text(response, |mime| {
            mime.type_() == mime::TEXT
                || [mime::JSON, mime::XML].contains(&mime.subtype())
                || mime
                    .suffix()
                    .is_some_and(|suffix| [mime::JSON, mime::XML].contains(&suffix))
        })
        .await
        .map_err(|error| {
            if status.is_success() {
                Failure::transport(&error)
            } else if transient_status(status) {
                Failure::TransientTransport
            } else {
                Failure::Transport
            }
        })?;
        if let Some(body) = body {
            let (content, body_truncated) = body.finish(|text| scrubber.redact(&text));
            truncated |= body_truncated;
            (content, None)
        } else {
            truncated = true;
            (
                String::new(),
                Some("Response content type or encoding is not supported as text."),
            )
        }
    };
    Ok(
        json!({"status": status.as_u16(), "request": request, "untrusted_content": {
        "headers": headers, "text": content, "omitted": omitted,
    }, "truncated": truncated}),
    )
}

fn response_headers(
    source: &HeaderMap,
    scrubber: &Scrubber,
    sensitive: impl Fn(&HeaderName) -> bool,
) -> (Vec<[String; 2]>, bool) {
    let mut headers = Vec::new();
    let mut budget = HEADER_LIMIT;
    for (name, value) in source {
        let header = if sensitive(name) {
            ["[redacted]".to_owned(), "[redacted]".to_owned()]
        } else {
            [
                scrubber.redact(name.as_str()),
                scrubber.redact(&String::from_utf8_lossy(value.as_bytes())),
            ]
        };
        let size = name.as_str().len() + value.as_bytes().len();
        let serialized = serde_json::to_string(&header)
            .expect("header strings serialize")
            .len()
            + 1;
        let Some(left) = budget.checked_sub(size.max(serialized)) else {
            return (headers, true);
        };
        budget = left;
        headers.push(header);
    }
    (headers, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_mixed_or_empty_dns_answers() {
        let destination = destination("https://api.example.org").expect("valid fixture URL");
        let public = "8.8.8.8:443".parse().expect("public fixture address");
        let private = "10.0.0.1:443".parse().expect("private fixture address");
        for addresses in [vec![public, private], vec![]] {
            let result = destination
                .client_with_lookup(async |host, port| {
                    assert_eq!((host, port), ("api.example.org", 443));
                    Ok(addresses)
                })
                .await;
            assert!(matches!(result, Err(Failure::NetworkClass)));
        }
    }

    #[tokio::test]
    async fn private_http_rejects_any_disallowed_dns_address() {
        let destination = destination("http://local.internal/v1").expect("valid fixture URL");
        let addr = |address: &str| {
            address
                .parse::<SocketAddr>()
                .expect("valid fixture address")
        };
        let loopback = addr("127.0.0.1:80");
        destination
            .client_with_lookup(async |host, port| {
                assert_eq!((host, port), ("local.internal", 80));
                Ok(vec![loopback, addr("10.0.0.1:80"), addr("[fd00::1]:80")])
            })
            .await
            .expect("pin a client using private and loopback addresses");
        for denied in [
            "8.8.8.8:80",
            "169.254.169.254:80",
            "100.64.0.1:80",
            "0.0.0.0:80",
            "224.0.0.1:80",
            "[fe80::1]:80",
            "[ff00::1]:80",
            "[::]:80",
            "[::ffff:169.254.1.2]:80",
        ] {
            let result = destination
                .client_with_lookup(async |_, _| Ok(vec![loopback, addr(denied)]))
                .await;
            assert!(
                matches!(result, Err(Failure::NetworkClass)),
                "expected a network class failure for a DNS answer containing {denied}"
            );
        }
    }
}
