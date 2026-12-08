//! SSRF-safe address classification and hardened outbound HTTP transport.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

pub(crate) use metheus_daemon_instance::public_ip;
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

/// Base hardened outbound HTTP client builder with proxies, redirects, and retries disabled.
pub(crate) fn egress_client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(CONNECT_TIMEOUT)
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

/// Failure returned while reading a hard-bounded HTTP response body.
pub(crate) enum ReadBoundedError {
    Transport(reqwest::Error),
    TooLarge,
}

/// Reads an HTTP response body up to `limit` bytes, rejecting any larger response.
pub(crate) async fn read_bounded(
    response: &mut Response,
    limit: usize,
) -> Result<Vec<u8>, ReadBoundedError> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(ReadBoundedError::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(ReadBoundedError::Transport)? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(ReadBoundedError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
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
