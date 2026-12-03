//! Public-only transport for anonymous Web requests.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, ACCEPT_ENCODING};
use reqwest::{Client, Response};
use tokio::net::lookup_host;
use url::{Host, Url};

use super::Failure;
use crate::network::public_ip;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const URL_LIMIT: usize = 8 * 1024;

pub(super) fn public_url(mut url: Url) -> Result<Url, Failure> {
    url.set_fragment(None);
    let public = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port() != Some(0)
        && url.as_str().len() <= URL_LIMIT
        && match url.host() {
            Some(Host::Ipv4(ip)) => public_ip(ip.into()),
            Some(Host::Ipv6(ip)) => public_ip(ip.into()),
            Some(Host::Domain(host)) => public_name(host),
            None => false,
        };
    if public {
        Ok(url)
    } else {
        Err(Failure::OutsidePublicWeb)
    }
}

pub(in crate::agent) fn client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .retry(reqwest::retry::never())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
}

pub(super) fn client() -> Result<Client, reqwest::Error> {
    client_builder()
        .dns_resolver(PublicDns)
        .build()
}

pub(super) async fn get(client: &Client, url: Url) -> Result<Response, Failure> {
    client
        .get(url)
        .header(ACCEPT, "text/html, application/xhtml+xml, text/*;q=0.9")
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|_| Failure::Unavailable)
}

struct PublicDns;

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str();
            if !public_name(host) {
                return Err(private_address().into());
            }
            // Resolve an absolute name and give the connector only the checked
            // addresses. A second lookup could return a different destination.
            let absolute = format!("{}.", host.trim_end_matches('.'));
            let addresses = lookup_host((absolute.as_str(), 0)).await?;
            Ok(public_addresses(addresses)?)
        })
    }
}

pub(super) fn public_addresses(addresses: impl Iterator<Item = SocketAddr>) -> io::Result<Addrs> {
    let addresses: Vec<_> = addresses.collect();
    if addresses.is_empty() || addresses.iter().any(|address| !public_ip(address.ip())) {
        return Err(private_address());
    }
    Ok(Box::new(addresses.into_iter()))
}

fn private_address() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "destination is outside the public Web",
    )
}

fn public_name(host: &str) -> bool {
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
