//! Daemon Home and Managed Agent Daemon session contracts shared with the desktop.

use std::net::{IpAddr, Ipv4Addr};

mod home;
mod http;
mod managed_session;

pub use home::{
    DEFAULT_LISTEN_PORT, DaemonHome, DaemonHomeError, DaemonIdentity, LockedDaemonHome,
};
pub use http::{ReadBoundedError, read_bounded_into};
pub use managed_session::{
    MANAGED_SESSION_PATH_ENV, MANAGED_SHUTDOWN_TOKEN_ENV, MANAGED_SHUTDOWN_TOKEN_HEADER,
    ManagedProcess, ManagedSessionIdentity, SessionFile, generate_token, valid_token,
};

/// Provider credential variables excluded from Shell processes on the daemon and desktop.
pub const PROVIDER_CREDENTIAL_ENV: [&str; 4] = [
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "BRAVE_API_KEY",
    "TAVILY_API_KEY",
];

/// Returns whether `ip` is a globally routable public address, rejecting private, special-purpose,
/// cloud metadata, and private DNS64-embedded destinations.
pub fn public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, c, d] = ip.octets();
            !ip.is_private()
                && !matches!(
                    (a, b, c, d),
                    (0 | 127 | 224..=255, _, _, _)
                        | (100, 64..=127, _, _)
                        | (168, 63, 129, 16)
                        | (169, 254, _, _)
                        | (192, 0, 0 | 2, _)
                        | (192, 88, 99, _)
                        | (198, 18 | 19, _, _)
                        | (198, 51, 100, _)
                        | (203, 0, 113, _)
                )
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            // DNS64's well-known prefix (64:ff9b::/96) embeds an IPv4 destination.
            if let [0x64, 0xff9b, 0, 0, 0, 0, high, low] = segments {
                let ipv4 = Ipv4Addr::from_bits((u32::from(high) << 16) | u32::from(low));
                return public_ip(ipv4.into());
            }
            let [first, second, ..] = segments;
            // Global unicast, excluding special-purpose, tunnel, and documentation ranges.
            first & 0xe000 == 0x2000
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x01ff | 0x0db8) | (0x2002 | 0x3fff, _)
                )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_ip_allows_global_and_public_dns64_while_rejecting_special_ranges() {
        for allowed in ["8.8.8.8", "2606:4700:4700::1111", "64:ff9b::808:808"] {
            assert!(public_ip(allowed.parse::<IpAddr>().unwrap()), "{allowed}");
        }
        for rejected in [
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "168.63.129.16",
            "169.254.169.254",
            "::ffff:192.168.1.2",
            "64:ff9b::c0a8:102",
            "2001:db8::1",
        ] {
            assert!(
                !public_ip(rejected.parse::<IpAddr>().unwrap()),
                "{rejected}"
            );
        }
    }
}
