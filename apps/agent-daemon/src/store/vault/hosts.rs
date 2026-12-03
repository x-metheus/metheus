//! Host binding grammar shared by Vault Credential writes and credential use.

use std::net::IpAddr;

use url::Host;

const BINDING_LIMIT: usize = 1024;

#[derive(Debug)]
pub(crate) struct InvalidHostBinding;

/// Canonicalizes a binding without resolving DNS. The dispatcher must check resolved addresses.
pub(crate) fn normalize_host_binding(binding: &str) -> Result<String, InvalidHostBinding> {
    if binding.len() > BINDING_LIMIT
        || binding
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(InvalidHostBinding);
    }
    let (plaintext, authority) = if let Some(authority) = binding.strip_prefix("http://") {
        (true, authority)
    } else {
        (false, binding.strip_prefix("https://").unwrap_or(binding))
    };
    if authority.contains(['%', '@', '/', '\\', '?', '#']) {
        return Err(InvalidHostBinding);
    }
    let (host, port) = if authority.starts_with('[') {
        let (host, rest) = authority.split_once(']').ok_or(InvalidHostBinding)?;
        let port = if rest.is_empty() {
            None
        } else {
            Some(rest.strip_prefix(':').ok_or(InvalidHostBinding)?)
        };
        (&authority[..host.len() + 1], port)
    } else if let Some((host, port)) = authority.split_once(':') {
        (host, Some(port))
    } else {
        (authority, None)
    };
    let default_port = if plaintext { 80 } else { 443 };
    let port = match port {
        Some(port) if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) => port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or(InvalidHostBinding)?,
        None => default_port,
        Some(_) => return Err(InvalidHostBinding),
    };
    let wildcard = host.starts_with("*.");
    let host = host.strip_prefix("*.").unwrap_or(host);
    let host = match Host::parse(host).map_err(|_| InvalidHostBinding)? {
        Host::Domain(mut name) => {
            if name.ends_with('.') {
                name.pop();
            }
            if name.len() > 253 || !name.split('.').all(valid_label) {
                return Err(InvalidHostBinding);
            }
            if wildcard && (plaintext || port != 443 || !name.contains('.')) {
                return Err(InvalidHostBinding);
            }
            Host::Domain(name)
        }
        Host::Ipv4(ip) if !wildcard && allowed_ip(ip.into(), plaintext) => Host::Ipv4(ip),
        Host::Ipv6(ip) if !wildcard && allowed_ip(ip.into(), plaintext) => Host::Ipv6(ip),
        _ => return Err(InvalidHostBinding),
    };
    let scheme = if plaintext { "http://" } else { "" };
    let label = if wildcard { "*." } else { "" };
    Ok(if port == default_port {
        format!("{scheme}{label}{host}")
    } else {
        format!("{scheme}{label}{host}:{port}")
    })
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Checks the IP classes permitted with an explicit plaintext binding.
pub(crate) fn plaintext_ip(ip: IpAddr) -> bool {
    allowed_ip(ip, true)
}

fn allowed_ip(ip: IpAddr, plaintext: bool) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            !matches!((a, b), (0 | 224..=255, _) | (100, 64..=127) | (169, 254))
                && (!plaintext || ip.is_loopback() || ip.is_private())
        }
        IpAddr::V6(ip) => {
            !ip.is_unspecified()
                && !ip.is_unicast_link_local()
                && !ip.is_multicast()
                && (!plaintext || ip.is_loopback() || ip.is_unique_local())
        }
    }
}
