use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::StatusCode;
use metheus_egress::AddressSelection;
use serde_json::json;
use tokio::net::TcpListener;

use super::transport::destination;
use super::{DispatchError, Failure, RequestArgs, RequestContext, execute};
use crate::store::Store;

#[tokio::test]
async fn only_get_and_head_retry_transient_http_statuses() {
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let bot = store.create_bot("HTTP fixture".into()).await.unwrap().id;
    for (method, initial, expected_status, expected_calls) in [
        ("GET", StatusCode::SERVICE_UNAVAILABLE, 200, 3),
        ("HEAD", StatusCode::TOO_MANY_REQUESTS, 200, 3),
        ("GET", StatusCode::UNAUTHORIZED, 401, 1),
        ("POST", StatusCode::SERVICE_UNAVAILABLE, 503, 1),
        ("DELETE", StatusCode::TOO_MANY_REQUESTS, 429, 1),
    ] {
        let requests = Arc::new(AtomicUsize::new(0));
        let router = Router::new().fallback({
            let requests = requests.clone();
            move || {
                let attempt = requests.fetch_add(1, Ordering::Relaxed);
                async move { if attempt < 2 { initial } else { StatusCode::OK } }
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let credential = store.vault().create(serde_json::from_value(json!({
            "kind":"api_token", "name":"Bound fixture", "allowedHosts":[origin],
            "fields":[{"name":"token", "value":"test-token"}, {"name":"header_name", "value":"X-Private-Token"}]
        })).unwrap()).await.unwrap();
        let metadata = serde_json::to_value(credential).unwrap();
        let handle = metadata["handle"].as_str().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let arguments = json!({
            "method":method, "url":format!("{origin}/"), "credentials":[handle],
            "headers":{"X-Private-Token":format!("{{{{secret:{handle}.token}}}}")}
        });
        let invoke = || {
            execute(
                &store,
                RequestContext {
                    bot,
                    unattended: false,
                    card_response: false,
                    scope: None,
                    owner: None,
                },
                serde_json::from_value::<RequestArgs>(arguments.clone()).unwrap(),
                arguments.clone(),
            )
        };
        let result = invoke().await.unwrap();
        assert_eq!(result["status"], expected_status, "{method}");
        if method == "POST" {
            assert!(matches!(
                invoke().await,
                Err(Failure::Effect(DispatchError::OutcomeUnknown))
            ));
        }
        assert_eq!(requests.load(Ordering::Relaxed), expected_calls, "{method}");
        server.abort();
    }
}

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
fn keeps_only_resolved_addresses_in_the_bound_network_class() {
    let https = destination("https://api.example.com/v1").unwrap();
    let http = destination("http://local.internal/v1").unwrap();
    let addr = |address: &str| address.parse::<SocketAddr>().unwrap();
    let public = addr("8.8.8.8:443");
    let loopback = addr("127.0.0.1:80");
    let select = AddressSelection::KeepAllowed;
    assert_eq!(
        select.select([public, loopback], |ip| https.allows_ip(ip)),
        Some(vec![public])
    );
    assert_eq!(select.select([], |ip| https.allows_ip(ip)), None);
    let private = [loopback, addr("10.0.0.1:80"), addr("[fd00::1]:80")];
    assert_eq!(
        select.select(private, |ip| http.allows_ip(ip)),
        Some(private.to_vec())
    );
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
        assert_eq!(
            select.select([loopback, addr(denied)], |ip| http.allows_ip(ip)),
            Some(vec![loopback]),
            "kept disallowed address {denied}"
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
