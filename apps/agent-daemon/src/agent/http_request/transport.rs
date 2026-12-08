//! Canonical destination validation, per-hop DNS pinning, and bounded responses.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use encoding_rs::{Encoding, UTF_8};
use metheus_credential_redaction::Scrubber;
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName};
use reqwest::{Client, Response};
use serde_json::{Value, json};
use url::{Host, Url};

use super::Failure;
use crate::agent::read_retry::{transient_io, transient_status};
use crate::agent::web_fetch::{BODY_LIMIT, TEXT_LIMIT};
use crate::network;
use crate::store::vault::{AddressPolicy, normalize_host_binding};

const DNS_TIMEOUT: Duration = Duration::from_secs(5);
const URL_LIMIT: usize = 8 * 1024;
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
        let mut client = network::uncompressed_egress_client_builder();
        if let Some(domain) = self.0.domain() {
            let absolute;
            let name = if domain == "localhost" {
                // The system hosts file can provide the special-use loopback name.
                domain
            } else {
                absolute = format!("{domain}.");
                &absolute
            };
            let port = self.0.port_or_known_default().ok_or(Failure::InvalidUrl)?;
            let addresses =
                tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((name, port)))
                    .await
                    .map_err(|_| Failure::TransientTransport)?
                    .map_err(|error| {
                        if transient_io(&error) {
                            Failure::TransientTransport
                        } else {
                            Failure::Transport
                        }
                    })?;
            let checked = validate_addresses(self, addresses.collect())?;
            client = client.resolve_to_addrs(domain, &checked);
        } else if !self.ip().is_some_and(|ip| self.allows_ip(ip)) {
            return Err(Failure::NetworkClass);
        }
        client.build().map_err(|_| Failure::Transport)
    }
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

pub(super) fn validate_addresses(
    destination: &Destination,
    addresses: Vec<SocketAddr>,
) -> Result<Vec<SocketAddr>, Failure> {
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| !destination.allows_ip(address.ip()))
    {
        return Err(Failure::NetworkClass);
    }
    Ok(addresses)
}

pub(super) async fn read_response(
    method: reqwest::Method,
    mut response: Response,
    request: Value,
    scrubber: &Scrubber,
    sensitive: impl Fn(&HeaderName) -> bool,
) -> Result<Value, Failure> {
    let status = response.status().as_u16();
    let (headers, mut truncated) = response_headers(response.headers(), scrubber, sensitive);
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok());
    let text = mime.as_ref().is_some_and(|mime| {
        mime.type_() == mime::TEXT
            || [mime::JSON, mime::XML].contains(&mime.subtype())
            || mime
                .suffix()
                .is_some_and(|suffix| [mime::JSON, mime::XML].contains(&suffix))
    }) && response
        .headers()
        .get_all(CONTENT_ENCODING)
        .iter()
        .all(|value| value.as_bytes().eq_ignore_ascii_case(b"identity"));
    let empty = method == reqwest::Method::HEAD
        || matches!(status, 204 | 205 | 304)
        || response.content_length() == Some(0);
    let mut omitted = None;
    let content = if empty {
        String::new()
    } else if text {
        let encoding = mime
            .as_ref()
            .and_then(|mime| mime.get_param(mime::CHARSET))
            .and_then(|charset| Encoding::for_label(charset.as_str().as_bytes()))
            .unwrap_or(UTF_8);
        let (body, body_truncated) = crate::network::read_truncated(&mut response, BODY_LIMIT)
            .await
            .map_err(|error| {
                let status = response.status();
                if status.is_success() {
                    Failure::transport(&error)
                } else if transient_status(status) {
                    Failure::TransientTransport
                } else {
                    Failure::Transport
                }
            })?;
        truncated |= body_truncated;
        let mut content = scrubber.redact(&encoding.decode(&body).0);
        truncated |= content.len() > TEXT_LIMIT;
        content.truncate(content.floor_char_boundary(TEXT_LIMIT));
        content
    } else {
        truncated = true;
        omitted = Some("Response content type or encoding is not supported as text.");
        String::new()
    };
    Ok(
        json!({"status": status, "request": request, "untrusted_content": {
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
