use std::io;
use std::net::{IpAddr, SocketAddr};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::net::lookup_host;

use crate::public_ip;

/// Chooses how to handle a DNS answer containing addresses outside the allowed network class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AddressSelection {
    /// Reject the entire answer if any address is disallowed.
    RequireAll,
    /// Keep only addresses allowed by the caller's network policy.
    KeepAllowed,
}

impl AddressSelection {
    /// Returns the addresses safe to pin, or `None` if the answer must be rejected.
    pub fn select(
        self,
        addresses: impl IntoIterator<Item = SocketAddr>,
        mut allows: impl FnMut(IpAddr) -> bool,
    ) -> Option<Vec<SocketAddr>> {
        let mut checked = Vec::new();
        for address in addresses {
            if allows(address.ip()) {
                checked.push(address);
            } else if self == Self::RequireAll {
                return None;
            }
        }
        (!checked.is_empty()).then_some(checked)
    }
}

/// Reports whether a canonical URL host name is eligible for a public DNS lookup.
#[must_use]
pub fn public_name(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    let Some((_, tld)) = host.rsplit_once('.') else {
        return false;
    };
    !matches!(
        tld,
        "localhost" | "local" | "internal" | "lan" | "onion" | "test" | "invalid" | "example"
    ) && host != "home.arpa"
        && !host.ends_with(".home.arpa")
}

/// Resolves absolute DNS names and supplies only checked public addresses to reqwest.
///
/// Callers set request deadlines and validate IP literals, which bypass DNS.
#[derive(Clone, Copy, Debug, Default)]
pub struct PublicDns;

/// Failure to resolve a public host name to a nonempty list of public addresses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PublicDnsError {
    /// The name is ineligible, or its DNS answer is empty or includes a nonpublic address.
    #[error("destination is outside the public Web")]
    OutsidePublicWeb,
    /// The system resolver returned a lookup error.
    #[error("could not resolve the destination")]
    Lookup(#[from] io::Error),
}

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str();
            if !public_name(host) {
                return Err(PublicDnsError::OutsidePublicWeb.into());
            }
            // Avoid the DNS search path. The connector uses this answer directly.
            let absolute = format!("{}.", host.trim_end_matches('.'));
            let addresses = lookup_host((absolute.as_str(), 0))
                .await
                .map_err(PublicDnsError::Lookup)?;
            let checked = AddressSelection::RequireAll
                .select(addresses, public_ip)
                .ok_or(PublicDnsError::OutsidePublicWeb)?;
            Ok(Box::new(checked.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preserves_lookup_errors_for_callers() {
        // A NUL byte makes the system lookup fail before sending a DNS query.
        let name = "invalid\0host.example.org"
            .parse()
            .expect("resolver name accepts the fixture");
        let Err(error) = PublicDns.resolve(name).await else {
            panic!("system lookup accepted a host containing a NUL byte");
        };
        assert!(
            matches!(
                error.downcast_ref::<PublicDnsError>(),
                Some(PublicDnsError::Lookup(_))
            ),
            "expected a typed DNS lookup error, got {error:?}"
        );
    }

    #[test]
    fn checks_public_dns_answers_before_returning_addresses() {
        let public = "93.184.215.14:443".parse().expect("public fixture address");
        let other_public = "8.8.8.8:443"
            .parse()
            .expect("second public fixture address");
        let private = "[::ffff:10.0.0.1]:443"
            .parse()
            .expect("private fixture address");
        let mixed = [public, private, other_public];
        assert_eq!(AddressSelection::RequireAll.select(mixed, public_ip), None);
        assert_eq!(
            AddressSelection::RequireAll.select([public], public_ip),
            Some(vec![public])
        );
        assert_eq!(
            AddressSelection::KeepAllowed.select(mixed, public_ip),
            Some(vec![public, other_public])
        );
        assert_eq!(
            AddressSelection::KeepAllowed.select([private], public_ip),
            None
        );
    }
}
