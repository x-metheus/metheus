use std::net::SocketAddr;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{
    Router,
    extract::ConnectInfo,
    http::{HeaderMap, Uri, header::PROXY_AUTHORIZATION},
};
use proxy_watch::{ManualProxy, ProxyConfigSource, SourceRecord, parse};
use tokio::net::TcpListener;

use super::*;

fn manual(server: &str, exclusions: &str) -> ProxyConfig {
    let manual = ManualProxy::new(parse::proxy_server(server), parse::no_proxy(exclusions));
    ProxyConfig::from_records(vec![SourceRecord::manual(
        ProxyConfigSource::Caller,
        manual,
    )])
}

#[test]
fn simple_names_follow_the_shared_proxy_watch_rules() {
    let url = Url::parse("http://printer/models").unwrap();
    let select = |rules| {
        Proxies::default()
            .select(&url, || Ok(manual("proxy.test:8080", rules)))
            .unwrap()
    };
    assert!(select("<local>").is_none());
    assert!(select("printer.*").is_some());
}

#[test]
fn system_exclusions_only_cover_the_selected_network_and_domains() {
    let proxies = Proxies {
        all: "http://fallback.test".into(),
        ..Default::default()
    };
    for scheme in ["http", "https"] {
        for (host, direct) in [
            ("192.168.31.255", true),
            ("192.168.32.0", false),
            ("100.64.0.0", true),
            ("100.127.255.255", true),
            ("100.128.0.0", false),
            ("10.1.2.3", false),
            ("[2001:db8::3]", true),
            ("[2001:db8::4]", false),
            ("printer", false),
            ("a.example.org", true),
            ("example.org", false),
            ("notexample.org", false),
        ] {
            let url = Url::parse(&format!("{scheme}://{host}/models")).unwrap();
            let route = proxies
                .select(&url, || {
                    Ok(manual(
                        "proxy.test:8080",
                        "192.168.16.0/20,100.64.0.0/10,2001:db8::3,*.example.org",
                    ))
                })
                .unwrap();
            assert_eq!(route.is_none(), direct, "{url}");
        }
    }
}

#[test]
fn windows_uses_the_destination_scheme_and_native_bypass_rules() {
    let select = |url: &str, server: &str, exceptions: &str| {
        let settings = ProxyConfig::from_records(vec![parse::windows_manual(
            ProxyConfigSource::Caller,
            server,
            exceptions,
        )]);
        let url = Url::parse(url).unwrap();
        Proxies::default()
            .select(&url, || Ok(settings))
            .map(|route| route.map(|p| p.uri().to_string()))
    };
    let split = "http=proxy-a:8080;https=proxy-b:8443";
    assert_eq!(
        select("http://model.test", split, "").unwrap().as_deref(),
        Some("http://proxy-a:8080/")
    );
    assert_eq!(
        select("https://model.test", split, "").unwrap().as_deref(),
        Some("http://proxy-b:8443/")
    );
    assert_eq!(select("https://printer", split, "<local>").unwrap(), None);
    assert_eq!(
        select("https://model.test", split, "<local>;*.test").unwrap(),
        None
    );
    assert!(select("http://printer", split, "").unwrap().is_some());
    assert!(select("https://model.test", "http=a:8080;https=b:65536", "").is_err());
}

#[test]
fn invalid_scheme_proxy_still_uses_all_proxy() {
    for http in [
        "http://[invalid",
        "ftp://proxy.test",
        "invalid proxy address",
    ] {
        let proxies = Proxies {
            http: http.into(),
            all: "http://user:pass@fallback.test:8080".into(),
            ..Default::default()
        };
        let url = Url::parse("http://model.test").unwrap();
        let route = proxies
            .select(&url, || panic!("explicit proxy masks system settings"))
            .unwrap()
            .unwrap();
        assert_eq!(route.uri(), "http://fallback.test:8080/");
        assert!(route.basic_auth().is_some());
    }
}

#[test]
fn no_proxy_precedes_an_unavailable_system_store() {
    let proxies = Proxies {
        no: ".example.org,192.168.0.0/16,::1".into(),
        ..Default::default()
    };
    for host in ["model.example.org", "192.168.1.1", "[::1]", "other.test"] {
        let url = Url::parse(&format!("https://{host}/models")).unwrap();
        let route = proxies.select(&url, || anyhow::bail!("settings unavailable"));
        if host == "other.test" {
            assert!(route.is_err());
        } else {
            assert!(matches!(route, Ok(None)), "{host}");
        }
    }
}

#[test]
fn explicit_environment_proxies_win_and_no_proxy_applies_to_all_sources() {
    let proxies = Proxies {
        http: "http://user:pass@http.test:3128".into(),
        all: "http://all.test:8081".into(),
        no: "bypass.test, 192.168.0.0/16".into(),
        ..Default::default()
    };
    let select = |url: &str, system| {
        proxies
            .select(&Url::parse(url).unwrap(), || Ok(system))
            .unwrap()
            .map(|proxy| proxy.uri().to_string())
    };
    let system = || manual("127.0.0.1:8443", "model.test");
    assert_eq!(
        select("http://model.test", system()).as_deref(),
        Some("http://http.test:3128/")
    );
    assert_eq!(select("https://model.test", system()), None);
    assert_eq!(
        select("https://other.test", system()).as_deref(),
        Some("http://127.0.0.1:8443/")
    );
    assert_eq!(
        select("https://other.test", ProxyConfig::direct()).as_deref(),
        Some("http://all.test:8081/")
    );
    assert_eq!(select("http://a.bypass.test", system()), None);
    assert_eq!(select("https://192.168.1.1", system()), None);
    assert_eq!(select("https://a.bypass.test", ProxyConfig::direct()), None);
}

#[tokio::test]
async fn one_route_decision_per_send_reuses_only_matching_connections() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let wait = release.clone();
    let app = Router::new().fallback(
        move |ConnectInfo(peer): ConnectInfo<SocketAddr>, uri: Uri, headers: HeaderMap| {
            let tx = tx.clone();
            let wait = wait.clone();
            async move {
                tx.send((
                    peer,
                    uri.authority().is_some(),
                    headers.get(PROXY_AUTHORIZATION).cloned(),
                ))
                .unwrap();
                if uri.path() == "/pending" {
                    wait.notified().await;
                }
                "ok"
            }
        },
    );
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let routes = Arc::new([
        Matcher::builder().build(),
        Matcher::builder()
            .all(format!("http://a%40b:pa%2520ss%3Aword@{address}"))
            .build(),
        Matcher::builder()
            .all(format!("http://second:key@{address}"))
            .build(),
        Matcher::builder()
            .all(format!("socks5://user:secret@{address}"))
            .build(),
    ]);
    let index = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let select = {
        let index = index.clone();
        let calls = calls.clone();
        let routes = routes.clone();
        move |url: &Url| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(routes[index.load(Ordering::SeqCst)].intercept(&url.as_str().parse()?))
        }
    };
    let client = routed_client(
        Redirects::None,
        |builder| builder.timeout(Duration::from_secs(3)),
        select,
    )
    .unwrap();
    let mut peers = Vec::new();
    let target = format!("http://{address}/models");
    for route in [0, 1, 0, 1, 2, 2] {
        index.store(route, Ordering::SeqCst);
        let response = client.get(&target).send().await.unwrap();
        assert_eq!(response.text().await.unwrap(), "ok");
        let (peer, proxied, auth) = seen.try_recv().unwrap();
        assert_eq!(proxied, route != 0);
        let expected = routes[route].intercept(&target.parse().unwrap());
        assert!(auth.as_ref() == expected.as_ref().and_then(Intercept::basic_auth));
        peers.push(peer);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 6);
    assert_eq!(peers[0], peers[2]);
    assert_eq!(peers[1], peers[3]);
    assert_ne!(peers[0], peers[1]);
    assert_ne!(peers[3], peers[4]);
    assert_eq!(peers[4], peers[5]);

    // Replacing the cached pool must not interrupt an in-flight request.
    let pending = client.get(format!("http://{address}/pending"));
    let first = tokio::spawn(pending.send());
    let (_, _, old_auth) = tokio::time::timeout(Duration::from_secs(3), seen.recv())
        .await
        .unwrap()
        .unwrap();
    index.store(1, Ordering::SeqCst);
    let response = client.get(&target).send().await.unwrap();
    assert_eq!(response.text().await.unwrap(), "ok");
    let (_, _, new_auth) = seen.try_recv().unwrap();
    assert!(old_auth.is_some() && new_auth.is_some() && old_auth != new_auth);
    release.notify_one();
    assert_eq!(first.await.unwrap().unwrap().text().await.unwrap(), "ok");

    index.store(3, Ordering::SeqCst);
    assert!(
        client
            .get(&target)
            .send()
            .await
            .unwrap_err()
            .is_middleware()
    );
    assert!(seen.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn slow_system_settings_do_not_block_the_executor_or_extend_a_download() {
    let (started, mut lookups) = tokio::sync::mpsc::unbounded_channel();
    fn dispatch<'a>(
        request: Request,
        _: &'a mut http::Extensions,
        _: Next<'a>,
    ) -> futures::future::BoxFuture<'a, reqwest_middleware::Result<Response>> {
        Box::pin(async move {
            assert_eq!(request.timeout(), Some(&Duration::from_secs(3)));
            Ok(http::Response::new("").into())
        })
    }
    let routes = Routes {
        builder: Client::builder,
        cached: Mutex::new(None),
        select: Arc::new(move |_: &Url| -> Result<Option<Intercept>> {
            let (release, wait) = std::sync::mpsc::channel();
            started
                .send((std::thread::current().id(), release))
                .unwrap();
            wait.recv_timeout(Duration::from_secs(2))?;
            Ok(None)
        }),
    };
    let client = reqwest_middleware::ClientBuilder::new(Client::new())
        .with(Redirects::Download(Duration::from_secs(10)))
        .with(routes)
        .with(dispatch)
        .build();
    let url = "http://download.test/";
    let pending = tokio::spawn(client.get(url).send());
    let (reader, release) = lookups.recv().await.unwrap();
    assert_ne!(reader, std::thread::current().id());
    tokio::time::advance(Duration::from_secs(11)).await;
    assert!(pending.await.unwrap().unwrap_err().is_middleware());
    drop(release);

    // Seven seconds in routing must leave only three seconds for the body.
    let pending = tokio::spawn(client.get(url).send());
    let (_, release) = lookups.recv().await.unwrap();
    tokio::time::advance(Duration::from_secs(7)).await;
    release.send(()).unwrap();
    pending.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn search_timeout_includes_a_stalled_proxy_lookup() {
    use crate::web_search::{Failure, send};

    let (started, mut lookup) = tokio::sync::mpsc::unbounded_channel();
    let client = routed_client(
        Redirects::None,
        |builder| builder,
        move |_| {
            let (release, wait) = std::sync::mpsc::channel::<()>();
            started.send(release).unwrap();
            wait.recv_timeout(Duration::from_secs(2))?;
            anyhow::bail!("lookup failed")
        },
    )
    .unwrap();
    let request = client.get("https://search.test").build().unwrap();
    let pending = tokio::spawn(async move { send(&client, request).await });
    let release = lookup.recv().await.unwrap();
    tokio::time::advance(Duration::from_secs(15)).await;
    let failure = pending.await.unwrap().unwrap_err();
    assert!(matches!(failure.error, Failure::TimedOut));
    assert!(failure.transient);
    drop(release);
}

#[tokio::test]
async fn system_read_and_connection_failures_never_retry_direct() {
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = origin.local_addr().unwrap();
    let broken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = broken.local_addr().unwrap();
    let reset = tokio::spawn(async move { drop(broken.accept().await.unwrap()) });
    let client = routed_client(
        Redirects::None,
        move |builder| {
            builder
                .resolve("model.test", address)
                .timeout(Duration::from_secs(3))
        },
        move |url| {
            Proxies::default().select(url, || {
                let server = match url.path() {
                    "/unreadable" => anyhow::bail!("system settings unavailable"),
                    "/invalid" => "http=proxy.test:65536",
                    // Accepted by proxy-watch, rejected by http::Uri.
                    "/unrepresentable" => "http=proxy{region}.test:8080",
                    _ => return Ok(manual(&proxy.to_string(), "")),
                };
                Ok(ProxyConfig::from_records(vec![parse::windows_manual(
                    ProxyConfigSource::Caller,
                    server,
                    "",
                )]))
            })
        },
    )
    .unwrap();
    let requests = async {
        for path in ["unreadable", "invalid", "unrepresentable", "broken"] {
            let error = client
                .get(format!("http://model.test:{}/{path}", address.port()))
                .send()
                .await
                .unwrap_err();
            assert_eq!(error.is_middleware(), path != "broken");
        }
        tokio::time::timeout(Duration::from_secs(3), reset)
            .await
            .unwrap()
            .unwrap();
    };
    tokio::select! {
        _ = origin.accept() => panic!("a failed proxy was bypassed"),
        () = requests => {}
    }
}

#[tokio::test]
async fn authenticated_https_proxy_receives_the_original_header_on_connect() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!(
        "http=other.invalid:8080;https=http://a%40b:p%2520%3Aword@{}",
        proxy.local_addr().unwrap()
    );
    let target = "https://model.test/models";
    let client = routed_client(
        Redirects::None,
        |builder| builder.timeout(Duration::from_secs(3)),
        move |url| Proxies::default().select(url, || Ok(manual(&server, ""))),
    )
    .unwrap();
    let tunnel = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut lines = BufReader::new(&mut stream).lines();
        assert_eq!(
            lines.next_line().await.unwrap().unwrap(),
            "CONNECT model.test:443 HTTP/1.1"
        );
        let mut authenticated = false;
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("proxy-authorization")
            {
                // Basic credentials for a@b with the literal password p%20:word.
                authenticated = value.trim() == "Basic YUBiOnAlMjA6d29yZA==";
            }
        }
        stream
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        assert!(authenticated);
    });
    assert!(client.get(target).send().await.is_err());
    tokio::time::timeout(Duration::from_secs(3), tunnel)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn downloads_reselect_the_route_and_never_forward_proxy_authentication() {
    use axum::response::{IntoResponse, Redirect};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap| async move {
        match uri.path() {
            "/feed" => {
                assert!(uri.authority().is_some() && headers.contains_key(PROXY_AUTHORIZATION));
                Redirect::temporary(&format!("http://{address}/archive")).into_response()
            }
            "/archive" => {
                assert!(uri.authority().is_none() && !headers.contains_key(PROXY_AUTHORIZATION));
                "archive".into_response()
            }
            _ => Redirect::temporary("/loop").into_response(),
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let proxy = Matcher::builder()
        .all(format!("http://user:fixture@{address}"))
        .no("127.0.0.1")
        .build();
    let client = routed_client(
        Redirects::Download(Duration::from_secs(3)),
        |builder| builder,
        move |url| Ok(proxy.intercept(&url.as_str().parse()?)),
    )
    .unwrap();
    let response = client.get("http://feed.test/feed").send().await.unwrap();
    assert_eq!(response.text().await.unwrap(), "archive");
    assert!(
        client
            .get("http://feed.test/loop")
            .send()
            .await
            .unwrap_err()
            .is_middleware()
    );
}
