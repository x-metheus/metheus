//! Public-only transport for anonymous Web requests.

use std::sync::LazyLock;

use metheus_egress::{PublicDns, public_ip, public_name};
use reqwest::header::{ACCEPT, ACCEPT_ENCODING};
use reqwest::{Client, Response};
use url::{Host, Url};

use super::Failure;
use metheus_daemon_core::network::{URL_LIMIT, uncompressed_egress_client_builder};

pub(super) fn parse(raw_url: &str) -> Result<Url, Failure> {
    public_url(Url::parse(raw_url).map_err(|_| Failure::InvalidUrl)?)
}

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

fn client() -> Result<Client, reqwest::Error> {
    // Resolve inside the pooled client so DNS shares the connection deadline.
    uncompressed_egress_client_builder()
        .dns_resolver(PublicDns)
        .build()
}

pub(super) async fn get(url: Url) -> Result<Response, Failure> {
    static HTTP: LazyLock<Result<Client, reqwest::Error>> = LazyLock::new(client);
    HTTP.as_ref()
        .map_err(|_| Failure::Unavailable)?
        .get(url)
        .header(ACCEPT, "text/html, application/xhtml+xml, text/*;q=0.9")
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|error| Failure::transport(&error))
}
