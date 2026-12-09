use std::path::Path;

use futures::FutureExt;
use reqwest::{RequestBuilder, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::*;

const IDLE: &str = include_str!("../../../tests/fixtures/update-idle.json");
const READY: &str = include_str!("../../../tests/fixtures/update-ready.json");
const DOWNLOADING: &str = include_str!("../../../tests/fixtures/update-downloading.json");
const UNAVAILABLE_STATES: &str = include_str!("../../../tests/fixtures/update-unavailable.json");
const UNAUTHORIZED: &str = include_str!("../../../tests/fixtures/update-unauthorized.json");

pub(super) fn startup() -> Startup<'static> {
    Startup {
        version: "1.0.0",
        enabled: false,
        managed: false,
        install_dir: None,
        target: None,
        feed: "",
        public_key: "",
    }
}

fn request(fixture: &Fixture) -> RequestBuilder {
    fixture.client.get(format!("{}/update", fixture.url))
}

async fn assert_response(response: Response, status: StatusCode, fixture: &str) {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    if status == StatusCode::UNAUTHORIZED {
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
    }
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        serde_json::from_str::<Value>(fixture).unwrap()
    );
}

#[tokio::test]
async fn update_requires_a_current_paired_bearer_but_accepts_any_protocol_version() {
    let feed = Feed::bind().await;
    let install_dir = tempfile::tempdir().unwrap();
    let (fixture, _) = Fixture::start_with_updates(feed.startup(install_dir.path())).await;
    for unpaired in [
        request(&fixture),
        request(&fixture).bearer_auth(&fixture.operator),
        request(&fixture).bearer_auth("unknown-device-bearer"),
    ] {
        assert_response(
            unpaired.send().await.unwrap(),
            StatusCode::UNAUTHORIZED,
            UNAUTHORIZED,
        )
        .await;
    }

    let device = fixture.pair("Update desktop").await;
    let token = device["token"].as_str().unwrap();
    let authenticated = || request(&fixture).bearer_auth(token);
    for request in [
        authenticated(),
        authenticated().header(PROTOCOL_VERSION_HEADER, "1"),
    ] {
        assert_response(request.send().await.unwrap(), StatusCode::OK, IDLE).await;
    }

    let id = device["device"]["id"].as_str().unwrap();
    let revoked = fixture
        .client
        .post(format!("{}/api/devices/paired/{id}/revoke", fixture.url))
        .bearer_auth(&fixture.operator)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    assert_response(
        authenticated().send().await.unwrap(),
        StatusCode::UNAUTHORIZED,
        UNAUTHORIZED,
    )
    .await;
}

#[tokio::test]
async fn unavailable_update_reasons_never_schedule_a_feed_request() {
    let feed = Feed::bind().await;
    let install_dir = tempfile::tempdir().unwrap();
    let valid = || feed.startup(install_dir.path());
    let missing_dir = install_dir.path().join("missing");
    let cases = [
        (
            "self_update_disabled",
            Startup {
                enabled: false,
                ..valid()
            },
        ),
        (
            "self_update_unsupported_platform",
            Startup {
                target: None,
                ..valid()
            },
        ),
        (
            "self_update_managed",
            Startup {
                managed: true,
                ..valid()
            },
        ),
        ("self_update_not_writable", feed.startup(&missing_dir)),
        (
            "self_update_unconfigured",
            Startup {
                public_key: "UNCONFIGURED-DEVELOPMENT-BUILD",
                ..valid()
            },
        ),
    ];
    let expected: Value = serde_json::from_str(UNAVAILABLE_STATES).unwrap();
    for (reason, startup) in cases {
        let (fixture, checker) = Fixture::start_with_updates(startup).await;
        tokio::select! {
            biased;
            result = feed.listener.accept() => panic!("{reason} contacted the feed: {result:?}"),
            () = async {
                if let Some(mut checker) = checker {
                    checker.check_once(fixture.home.clone(), &fixture.client).await;
                }
            } => {}
        }
        let device = fixture.pair("Update desktop").await;
        let response = request(&fixture)
            .bearer_auth(device["token"].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_response(response, StatusCode::OK, &expected[reason].to_string()).await;
    }
}

#[tokio::test]
async fn signed_newer_release_is_downloaded_verified_and_published_together() {
    let feed = Feed::bind().await;
    let install_dir = tempfile::tempdir().unwrap();
    let (fixture, checker) = Fixture::start_with_updates(feed.startup(install_dir.path())).await;
    let mut checker = checker.unwrap();
    let device = fixture.pair("Update desktop").await;
    let status = || request(&fixture).bearer_auth(device["token"].as_str().unwrap());

    tokio::join!(
        checker.check_once(fixture.home.clone(), &fixture.client),
        async {
            feed.announce("2.0.0").await;
            let archive = feed.request(ARCHIVE_V2_PATH).await;
            assert_response(status().send().await.unwrap(), StatusCode::OK, DOWNLOADING).await;
            reply(archive, ARCHIVE_V2).await;
            feed.signature(ARCHIVE_V2_PATH, SIGNATURE_V2).await;
        }
    );
    assert_response(status().send().await.unwrap(), StatusCode::OK, READY).await;

    let cache = fixture.home.cache_dir().unwrap().join("daemon-update");
    let path = cache.join("2.0.0");
    assert_eq!(fs::read(path.join("archive.tar.gz")).unwrap(), ARCHIVE_V2);
    assert_eq!(
        fs::read_to_string(path.join("archive.tar.gz.sig")).unwrap(),
        SIGNATURE_V2
    );

    // Both a corrupt payload and a relabelled signed payload leave the verified cache intact.
    for (payload, signature) in [
        (b"tampered".as_slice(), SIGNATURE_V3),
        (ARCHIVE_V2, SIGNATURE_V2),
    ] {
        tokio::join!(
            checker
                .check_once(fixture.home.clone(), &fixture.client)
                .with_subscriber(
                    tracing_subscriber::registry().with(fixture.diagnostics.error_layer())
                ),
            async {
                feed.announce("3.0.0").await;
                reply(feed.request(ARCHIVE_V3_PATH).await, payload).await;
                feed.signature(ARCHIVE_V3_PATH, signature).await;
            }
        );
        assert_response(status().send().await.unwrap(), StatusCode::OK, READY).await;
        assert!(!cache.join("3.0.0").exists());
        assert_eq!(fs::read(path.join("archive.tar.gz")).unwrap(), ARCHIVE_V2);
    }

    let diagnostics: Value = fixture
        .client
        .get(format!("{}/diagnostics", fixture.url))
        .bearer_auth(device["token"].as_str().unwrap())
        .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        diagnostics["recentErrors"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|error| error["errorCode"] == "self_update_check_failed")
            .count(),
        2
    );

    tokio::join!(
        checker.check_once(fixture.home.clone(), &fixture.client),
        async {
            feed.announce("3.0.0").await;
            reply(feed.request(ARCHIVE_V3_PATH).await, ARCHIVE_V3).await;
            feed.signature(ARCHIVE_V3_PATH, SIGNATURE_V3).await;
        }
    );
    let response = status().send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({
            "version": "1.0.0", "state": { "kind": "ready", "version": "3.0.0" }
        })
    );
    assert!(!path.exists());
    assert_eq!(
        fs::read(cache.join("3.0.0/archive.tar.gz")).unwrap(),
        ARCHIVE_V3
    );

    for version in ["1.0.0", "0.9.9"] {
        tokio::join!(
            checker.check_once(fixture.home.clone(), &fixture.client),
            feed.announce(version)
        );
        assert_response(status().send().await.unwrap(), StatusCode::OK, IDLE).await;
        assert!(feed.listener.accept().now_or_never().is_none());
    }
}

const TARGET: &str = "x86_64-unknown-linux-gnu";
const ARCHIVE_V2_PATH: &str =
    "/app-v2.0.0/metheus-agent-daemon_2.0.0_x86_64-unknown-linux-gnu.tar.gz";
const ARCHIVE_V3_PATH: &str =
    "/app-v3.0.0/metheus-agent-daemon_3.0.0_x86_64-unknown-linux-gnu.tar.gz";
const ARCHIVE_V2: &[u8] = b"Agent Daemon 2.0.0 fixture";
const ARCHIVE_V3: &[u8] = b"Agent Daemon 3.0.0 fixture";
const SIGNATURE_V2: &str = concat!(
    "dW50cnVzdGVkIGNvbW1lbnQ6IGRhZW1vbiB1cGRhdGUgdGVzdCBzaWduYXR1cmUKUlVReU9EZ3RkR1Z6ZEhQL2t5YWszblNZYWdXNHkveE1HRlRaWlNXS3V2Yys1R0ZHWkpVbGpLVzRETlZIeEZYSklzeGNJYXRFU1pkczJvWXkvVU5kTHFxK3kyRzl3eVQ0a3d3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxCWZpbGU6bWV0aGV1cy1hZ2VudC1kYWVtb25fMi4wLjBfeDg2XzY0LXVua25vd24tbGludXgtZ251LnRhci5negl2ZXJzaW9uOjIuMC4wCkh4Z1cyNzVXSVE3QXhFV0JiODR3eWZKVUtrU0xJMmdRTklSVElvRklpVmVBN3RQNStYNEVxS3VCdzA0YmYxSGRYWFEwYTVjVUR4ZmZGM2hPWUxsdkRBPT0K"
);
const SIGNATURE_V3: &str = concat!(
    "dW50cnVzdGVkIGNvbW1lbnQ6IGRhZW1vbiB1cGRhdGUgdGVzdCBzaWduYXR1cmUKUlVReU9EZ3RkR1Z6ZEg1MGE5VElJSTU0M244RzdQNXNvR1RIcTE2amdQQUlha01pbXNXbXBXSjFIcmlFQjltMUovVHQ3WHE2UG5KRldGelYwRFZxdkxxRnMzc1hSU0lNL1FNPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxCWZpbGU6bWV0aGV1cy1hZ2VudC1kYWVtb25fMy4wLjBfeDg2XzY0LXVua25vd24tbGludXgtZ251LnRhci5negl2ZXJzaW9uOjMuMC4wCnlXSG4wdUxUc0ZISnQ5M0tMUDY1STRDNlpxejlDZGRJYUMwNVBablVkY3Zpa3VoR1JpNlIrbFpIdVE3U21mVmFzUUxSY0d0ZHRSVmptd3J2a2xhc0RBPT0K"
);
// Throwaway Minisign public key and prehashed signature in the Tauri envelope format.
const PUBLIC_KEY: &str = concat!(
    "dW50cnVzdGVkIGNvbW1lbnQ6IGRhZW1vbiB1cGRhdGUgdGVzdCBrZXkKUldReU9EZ3RkR1Z6",
    "ZEJsL2F5UGhiSVV5eHF2SU9Qck5YcWVKdmd4MnNwSUROQU9iK29zOU5vMWgK"
);

struct Feed {
    listener: TcpListener,
    url: String,
}

impl Feed {
    async fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/app-latest/latest.json",
            listener.local_addr().unwrap()
        );
        Self { listener, url }
    }

    fn startup<'a>(&'a self, install_dir: &'a Path) -> Startup<'a> {
        Startup {
            enabled: true,
            install_dir: Some(install_dir),
            target: Some(TARGET),
            feed: &self.url,
            public_key: PUBLIC_KEY,
            ..startup()
        }
    }

    async fn announce(&self, version: &str) {
        let manifest = json!({"version": version, "platforms": {}, "protocolVersion": 8});
        reply(
            self.request("/app-latest/latest.json").await,
            manifest.to_string().as_bytes(),
        )
        .await;
    }

    async fn signature(&self, archive: &str, signature: &str) {
        reply(
            self.request(&format!("{archive}.sig")).await,
            signature.as_bytes(),
        )
        .await;
    }

    async fn request(&self, path: &str) -> TcpStream {
        timeout(DEADLINE, async {
            let (mut socket, _) = self.listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            socket
        })
        .await
        .expect("scripted release request")
    }
}

async fn reply(mut socket: TcpStream, payload: &[u8]) {
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    socket.write_all(payload).await.unwrap();
}
