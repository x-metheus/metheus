//! Outbound HTTP client policies and SSRF-safe address classification.
//!
//! Model inference through `rig_reqwest::shared()` uses Rig's own client. It keeps system
//! proxies and reqwest's default retries. Rig follows redirects itself and only forwards
//! allowlisted headers across origins.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub(crate) use metheus_daemon_instance::{ReadBoundedError, public_ip};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, Response};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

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

/// DNS resolver that pins a single pre-validated address list while preserving hostname TLS checks.
pub(crate) struct PinnedAddresses(pub(crate) Vec<SocketAddr>);

impl Resolve for PinnedAddresses {
    fn resolve(&self, _: Name) -> Resolving {
        let addresses = Box::new(self.0.clone().into_iter()) as Addrs;
        Box::pin(std::future::ready(Ok(addresses)))
    }
}

/// Reads an HTTP response body up to `limit` bytes, rejecting any larger response.
pub(crate) async fn read_bounded(
    response: &mut Response,
    limit: usize,
) -> Result<Vec<u8>, ReadBoundedError> {
    let mut body = Vec::new();
    metheus_daemon_instance::read_bounded_into(response, &mut body, limit).await?;
    Ok(body)
}

/// Reads up to `limit` bytes from an HTTP response body, returning whether bytes were truncated.
pub(crate) async fn read_truncated(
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
