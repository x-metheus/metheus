use std::net::IpAddr;

/// Loopback, RFC 1918 IPv4, or RFC 4193 IPv6 ULA. Vault HTTP bindings use this narrower set.
#[must_use]
pub fn private_or_loopback_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    }
}

/// Addresses permitted on either end of a plain Agent Daemon connection (ADR 0037).
#[must_use]
pub fn private_ip(ip: IpAddr) -> bool {
    private_or_loopback_ip(ip)
        || match ip.to_canonical() {
            IpAddr::V4(ip) => ip.is_link_local() || matches!(ip.octets(), [100, 64..=127, ..]),
            IpAddr::V6(ip) => ip.is_unicast_link_local(),
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_daemon_http_only_accepts_private_ranges() {
        for allowed in [
            "127.0.0.2",
            "10.0.0.1",
            "172.31.0.1",
            "192.168.1.1",
            "100.64.0.0",
            "100.127.255.255",
            "169.254.1.1",
            "::1",
            "fc00::1",
            "fdff::1",
            "fe80::1",
            "febf::1",
            "::ffff:10.1.2.3",
        ] {
            assert!(private_ip(allowed.parse::<IpAddr>().unwrap()), "{allowed}");
        }
        for denied in [
            "0.0.0.0",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.0",
            "172.32.0.1",
            "192.0.2.1",
            "224.0.0.1",
            "::",
            "fec0::1",
            "ff02::1",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            assert!(!private_ip(denied.parse::<IpAddr>().unwrap()), "{denied}");
        }
    }
}
