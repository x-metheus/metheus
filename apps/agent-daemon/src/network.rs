//! Outbound HTTP client policies and SSRF-safe address classification.
//!
//! Model inference through `rig_reqwest::shared()` uses Rig's own client. It keeps system
//! proxies and reqwest's default retries. Rig follows redirects itself and only forwards
//! allowlisted headers across origins.

use std::borrow::Cow;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use encoding_rs::{Encoding, UTF_8};
use metheus_egress::{AddressSelection, read_bounded_into};
pub(crate) use metheus_egress::{ReadBoundedError, public_ip};
use mime::Mime;
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE};
use reqwest::{Client, ClientBuilder, Response};
use url::{Host, Url};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const URL_LIMIT: usize = 8 * 1024;
const BODY_LIMIT: usize = 512 * 1024;
const TEXT_LIMIT: usize = 24 * 1024;

/// Loopback, RFC 1918 IPv4, or RFC 4193 IPv6 ULA addresses permitted for private HTTP bindings.
pub(crate) fn private_or_loopback_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    }
}

/// Local, private, or CGNAT addresses permitted for explicitly trusted origins, excluding cloud
/// metadata endpoints.
pub(crate) fn trusted_local_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            if matches!(ip.octets(), [100, 100, 100, 200] | [168, 63, 129, 16]) {
                return false;
            }
            let [a, b, ..] = ip.octets();
            ip.is_loopback() || ip.is_private() || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    }
}

/// Builds clients for user-directed egress with proxies, redirects, and retries disabled.
///
/// The builder does not validate destinations; each caller checks its target addresses.
pub(crate) fn egress_client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(CONNECT_TIMEOUT)
}

/// Builds clients for configured providers and fixed service endpoints.
///
/// Keeps reqwest's defaults for system proxies, redirects (up to 10), and retries
/// (protocol failures known to be safe to retry). Callers can disable redirects.
pub(crate) fn public_service_client_builder() -> reqwest::ClientBuilder {
    Client::builder()
}

/// Hardened outbound HTTP client builder that also disables automatic decompression and referers.
pub(crate) fn uncompressed_egress_client_builder() -> reqwest::ClientBuilder {
    egress_client_builder()
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .referer(false)
        .timeout(REQUEST_TIMEOUT)
}

#[derive(Debug)]
pub(crate) enum PinError {
    InvalidUrl,
    DisallowedAddress,
    Lookup(io::Error),
    Build,
}

/// Builds a per-destination client by checking literals or pinning one checked DNS answer.
/// The URL keeps its host name for HTTP routing and TLS verification.
pub(crate) async fn pinned_client(
    builder: ClientBuilder,
    url: &Url,
    selection: AddressSelection,
    lookup: impl AsyncFnOnce(&str, u16) -> io::Result<Vec<SocketAddr>>,
    allows: impl Fn(IpAddr) -> bool,
) -> Result<Client, PinError> {
    let builder = match url.host().ok_or(PinError::InvalidUrl)? {
        Host::Domain(host) => {
            let port = url.port_or_known_default().ok_or(PinError::InvalidUrl)?;
            let addresses = lookup(host, port).await.map_err(PinError::Lookup)?;
            let checked = selection
                .select(addresses, allows)
                .ok_or(PinError::DisallowedAddress)?;
            builder.resolve_to_addrs(host, &checked)
        }
        Host::Ipv4(ip) if allows(ip.into()) => builder,
        Host::Ipv6(ip) if allows(ip.into()) => builder,
        _ => return Err(PinError::DisallowedAddress),
    };
    builder.build().map_err(|_| PinError::Build)
}

/// Resolves a name using the operating system's hosts file and DNS configuration.
pub(crate) async fn system_lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok(tokio::net::lookup_host((host, port)).await?.collect())
}

/// Reads an HTTP response body up to `limit` bytes, rejecting any larger response.
pub(crate) async fn read_bounded(
    response: &mut Response,
    limit: usize,
) -> Result<Vec<u8>, ReadBoundedError> {
    let mut body = Vec::new();
    read_bounded_into(response, &mut body, limit).await?;
    Ok(body)
}

/// A bounded response body pending decoding and call-site text processing.
pub(crate) struct TextBody {
    mime: Mime,
    encoding: &'static Encoding,
    bytes: Vec<u8>,
    truncated: bool,
}

impl TextBody {
    pub(crate) fn mime(&self) -> &Mime {
        &self.mime
    }

    /// Caps the output after processing so HTML parsing and redaction see the full decoded input.
    pub(crate) fn finish(self, transform: impl FnOnce(Cow<'_, str>) -> String) -> (String, bool) {
        let mut text = transform(self.encoding.decode(&self.bytes).0);
        let truncated = self.truncated || text.len() > TEXT_LIMIT;
        text.truncate(text.floor_char_boundary(TEXT_LIMIT));
        (text, truncated)
    }
}

/// Reads a text response body up to the byte limit. Unsupported types or encodings return `None`.
pub(crate) async fn read_text(
    mut response: Response,
    accept: impl FnOnce(&Mime) -> bool,
) -> Result<Option<TextBody>, reqwest::Error> {
    let mime = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Mime>().ok());
    let Some(mime) = mime.filter(accept) else {
        return Ok(None);
    };
    if response
        .headers()
        .get_all(CONTENT_ENCODING)
        .iter()
        .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Ok(None);
    }
    let encoding = mime
        .get_param(mime::CHARSET)
        .and_then(|charset| Encoding::for_label(charset.as_str().as_bytes()))
        .unwrap_or(UTF_8);
    let (bytes, truncated) = read_truncated(&mut response, BODY_LIMIT).await?;
    Ok(Some(TextBody {
        mime,
        encoding,
        bytes,
        truncated,
    }))
}

/// Reads up to `limit` bytes from an HTTP response body, returning whether bytes were truncated.
async fn read_truncated(
    response: &mut Response,
    limit: usize,
) -> Result<(Vec<u8>, bool), reqwest::Error> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let remaining = limit.saturating_sub(body.len());
        if chunk.len() > remaining {
            body.extend_from_slice(&chunk[..remaining]);
            return Ok((body, true));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((body, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pinned_client_rejects_private_dns_answers_and_can_keep_public_addresses() {
        let url = Url::parse("https://api.example.org/resource").expect("fixture URL");
        let private = "10.0.0.1:443".parse().expect("private fixture address");
        let public = "8.8.8.8:443".parse().expect("public fixture address");
        for (addresses, selection, accepted) in [
            (vec![private], AddressSelection::RequireAll, false),
            (vec![private], AddressSelection::KeepAllowed, false),
            (vec![private, public], AddressSelection::RequireAll, false),
            (vec![private, public], AddressSelection::KeepAllowed, true),
        ] {
            let result = pinned_client(
                egress_client_builder(),
                &url,
                selection,
                async |host, port| {
                    assert_eq!((host, port), ("api.example.org", 443));
                    Ok(addresses)
                },
                public_ip,
            )
            .await;
            if accepted {
                result.expect("pin a client using the remaining public address");
            } else {
                assert!(matches!(result, Err(PinError::DisallowedAddress)));
            }
        }
    }
}
