use std::net::SocketAddr;

use super::transport::{destination, validate_addresses};

#[test]
fn host_bindings_use_the_canonical_scheme_host_and_port() {
    for (url, binding, allowed) in [
        (
            "https://API.BÜCHER.example.:443/v1",
            "api.xn--bcher-kva.example",
            true,
        ),
        (
            "https://api.example.com:8443/v1",
            "api.example.com:8443",
            true,
        ),
        ("https://api.example.com/v1", "api.example.com:8443", false),
        ("https://evilapi.example.com/v1", "api.example.com", false),
        ("https://api.internal.corp/v1", "*.internal.corp", true),
        ("https://internal.corp/v1", "*.internal.corp", false),
        ("https://a.b.internal.corp/v1", "*.internal.corp", false),
        ("https://a.internal.corp:8443/v1", "*.internal.corp", false),
        ("https://api.internal.corp/v1", "*", false),
        ("https://api.internal.corp/v1", "*.corp", false),
        ("http://127.0.0.1:8080/v1", "http://127.0.0.1:8080", true),
        ("http://[::1]:8080/v1", "http://[::1]:8080", true),
        (
            "http://api.internal.corp/v1",
            "http://api.internal.corp",
            true,
        ),
        ("http://api.internal.corp/v1", "api.internal.corp", false),
        ("https://api.example.com/v1", "", false),
    ] {
        assert_eq!(
            destination(url).is_ok_and(|url| url.matches(binding)),
            allowed,
            "{url} with {binding}"
        );
    }

    for url in [
        "https://@api.example.com/v1",
        "https://user@api.example.com/v1",
        "https://api%2eexample.com/v1",
        "https://api.example.com:0/v1",
        "https://api.example.com../v1",
        "https://api.example.com/v1#fragment",
        "https:///api.example.com/v1",
        "http://8.8.8.8/v1",
        "http://169.254.169.254/v1",
        "https://100.64.0.1/v1",
        "https://127.0.0.1/v1",
    ] {
        assert!(destination(url).is_err(), "accepted {url}");
    }
}

#[test]
fn all_resolved_addresses_must_be_in_the_bound_network_class() {
    let https = destination("https://api.example.com/v1").unwrap();
    let http = destination("http://local.internal/v1").unwrap();
    let addr = |address: &str| address.parse::<SocketAddr>().unwrap();
    let public = addr("8.8.8.8:443");
    let loopback = addr("127.0.0.1:80");
    assert_eq!(validate_addresses(&https, vec![public]).unwrap(), [public]);
    assert!(validate_addresses(&https, vec![public, loopback]).is_err());
    assert!(validate_addresses(&https, vec![]).is_err());
    let private = vec![loopback, addr("10.0.0.1:80"), addr("[fd00::1]:80")];
    assert_eq!(validate_addresses(&http, private.clone()).unwrap(), private);
    for denied in [
        "8.8.8.8:80",
        "169.254.169.254:80",
        "100.64.0.1:80",
        "0.0.0.0:80",
        "224.0.0.1:80",
        "[fe80::1]:80",
        "[ff00::1]:80",
        "[::]:80",
        "[::ffff:169.254.1.2]:80",
    ] {
        assert!(
            validate_addresses(&http, vec![loopback, addr(denied)]).is_err(),
            "accepted mixed answer containing {denied}"
        );
    }
}

#[test]
fn redirects_keep_the_canonical_origin() {
    let origin = destination("https://API.example.com.:443/one").unwrap();
    assert!(origin.redirect("/two").unwrap().same_origin(&origin));
    for target in [
        "https://other.example.com/two",
        "https://api.example.com:8443/two",
        "http://api.example.com:443/two",
    ] {
        let target = origin.redirect(target).unwrap();
        assert!(!target.same_origin(&origin));
    }
}
