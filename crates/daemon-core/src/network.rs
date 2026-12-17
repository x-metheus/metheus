//! Outbound HTTP client policies and SSRF-safe address classification.
//!
//! Configured services use system proxies. User-directed egress stays proxy-free so
//! its checked and pinned addresses cannot be replaced by a proxy's DNS answers.

#[cfg(all(any(windows, target_os = "macos"), feature = "test-util"))]
pub use proxy::fixture::install_model_proxy;
#[cfg(any(windows, target_os = "macos"))]
mod proxy;
#[cfg(any(windows, target_os = "macos"))]
pub use proxy::public_service_client;
#[cfg(any(windows, target_os = "macos"))]
mod redirects;

#[cfg(not(any(windows, target_os = "macos")))]
pub use reqwest::Client as ServiceClient;
#[cfg(any(windows, target_os = "macos"))]
pub use reqwest_middleware::ClientWithMiddleware as ServiceClient;

use std::borrow::Cow;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use encoding_rs::{Encoding, UTF_8};
pub use metheus_egress::private_ip;
use metheus_egress::{AddressSelection, read_bounded_into};
pub(crate) use metheus_egress::{ReadBoundedError, private_or_loopback_ip, public_ip};
use mime::Mime;
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE};
use reqwest::{Client, ClientBuilder, Response};
use url::{Host, Url};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub const URL_LIMIT: usize = 8 * 1024;
const BODY_LIMIT: usize = 512 * 1024;
const TEXT_LIMIT: usize = 24 * 1024;

/// Local, private, or CGNAT addresses permitted for explicitly trusted origins, excluding cloud
/// metadata endpoints.
pub(crate) fn trusted_local_ip(ip: IpAddr) -> bool {
    private_ip(ip)
        && match ip.to_canonical() {
            IpAddr::V4(ip) => !ip.is_link_local() && ip.octets() != [100, 100, 100, 200],
            IpAddr::V6(ip) => !ip.is_unicast_link_local(),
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

#[derive(Clone, Copy)]
pub enum Redirects {
    None,
    /// Built-in providers keep Rig's cross-origin header allowlist.
    #[cfg(any(windows, target_os = "macos"))]
    Provider,
    /// GET downloads share one timeout across the entire redirect chain.
    Download(Duration),
}

/// Builds a client for configured providers and fixed service endpoints.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn public_service_client(
    redirects: Redirects,
    configure: impl FnOnce(ClientBuilder) -> ClientBuilder,
) -> reqwest::Result<ServiceClient> {
    match redirects {
        Redirects::None => configure(Client::builder())
            .redirect(reqwest::redirect::Policy::none())
            .build(),
        Redirects::Download(timeout) => configure(Client::builder()).timeout(timeout).build(),
    }
}

/// Hardened outbound HTTP client builder that also disables automatic decompression and referers.
pub fn uncompressed_egress_client_builder() -> reqwest::ClientBuilder {
    egress_client_builder()
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .referer(false)
        .timeout(REQUEST_TIMEOUT)
}

#[derive(Debug)]
pub enum PinError {
    InvalidUrl,
    DisallowedAddress,
    Lookup(io::Error),
    Build,
}

/// Builds a per-destination client by checking literals or pinning one checked DNS answer.
/// The URL keeps its host name for HTTP routing and TLS verification.
pub async fn pinned_client(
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
pub async fn system_lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok(tokio::net::lookup_host((host, port)).await?.collect())
}

/// Reads an HTTP response body up to `limit` bytes, rejecting any larger response.
pub async fn read_bounded(
    response: &mut Response,
    limit: usize,
) -> Result<Vec<u8>, ReadBoundedError> {
    let mut body = Vec::new();
    read_bounded_into(response, &mut body, limit).await?;
    Ok(body)
}

/// A bounded response body pending decoding and call-site text processing.
pub struct TextBody {
    mime: Mime,
    encoding: &'static Encoding,
    bytes: Vec<u8>,
    truncated: bool,
}

impl TextBody {
    pub fn mime(&self) -> &Mime {
        &self.mime
    }

    /// Decode a complete bounded body for archival. Never publish a truncated response.
    pub fn complete(&self) -> Option<Cow<'_, str>> {
        (!self.truncated).then(|| self.encoding.decode(&self.bytes).0)
    }

    /// Caps the output after processing so HTML parsing and redaction see the full decoded input.
    pub fn finish(self, transform: impl FnOnce(Cow<'_, str>) -> String) -> (String, bool) {
        let mut text = transform(self.encoding.decode(&self.bytes).0);
        let truncated = self.truncated || text.len() > TEXT_LIMIT;
        text.truncate(text.floor_char_boundary(TEXT_LIMIT));
        (text, truncated)
    }
}

/// Reads a text response body up to the byte limit. Unsupported types or encodings return `None`.
pub async fn read_text(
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
