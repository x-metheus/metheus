//! SSRF-safe address classification and hardened outbound HTTP transport.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use reqwest::Client;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Allows global destinations while excluding special-purpose and metadata ranges.
pub(crate) fn public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !ip.is_private()
                && !matches!(
                    (a, b, c),
                    (0 | 127 | 224..=255, _, _)
                        | (100, 64..=127, _)
                        | (169, 254, _)
                        | (192, 0, 0 | 2)
                        | (192, 88, 99)
                        | (198, 18 | 19, _)
                        | (198, 51, 100)
                        | (203, 0, 113)
                )
                && ip.octets() != [168, 63, 129, 16]
        }
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            first & 0xe000 == 0x2000
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x01ff | 0x0db8) | (0x2002 | 0x3fff, _)
                )
        }
    }
}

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
