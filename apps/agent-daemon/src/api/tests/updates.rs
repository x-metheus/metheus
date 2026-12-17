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
const INSTALL_REQUEST: &str = include_str!("../../../tests/fixtures/update-install-request.json");
const INSTALL_NOT_READY: &str =
    include_str!("../../../tests/fixtures/update-install-not-ready.json");
const INVALID_INSTALL_REQUEST: &str =
    include_str!("../../../tests/fixtures/update-install-invalid-request.json");
const INSTALL_MALFORMED_JSON: &str =
    include_str!("../../../tests/fixtures/update-install-malformed-json.json");
const INSTALL_BODY_TOO_LARGE: &str =
    include_str!("../../../tests/fixtures/update-install-body-too-large.json");
const INSTALL_CONTENT_TYPE_REQUIRED: &str =
    include_str!("../../../tests/fixtures/update-install-content-type-required.json");
#[cfg(unix)]
const INSTALL_ACCEPTED: &str = include_str!("../../../tests/fixtures/update-install-accepted.json");
#[cfg(unix)]
const INSTALL_IN_PROGRESS: &str =
    include_str!("../../../tests/fixtures/update-install-in-progress.json");
#[cfg(unix)]
const INSTALL_PREFLIGHT_FAILED: &str =
    include_str!("../../../tests/fixtures/update-install-preflight-failed.json");
#[cfg(unix)]
const INSTALL_FAILED: &str = include_str!("../../../tests/fixtures/update-install-failed.json");

pub(super) fn startup() -> Startup<'static> {
    Startup {
        version: "1.0.0",
        enabled: false,
        managed: false,
        executable: None,
        update_bundled_model: true,
        target: None,
        feed: "",
        public_key: "",
    }
}

fn request(fixture: &Fixture) -> RequestBuilder {
    fixture.client.get(format!("{}/update", fixture.url))
}

fn install_request(fixture: &Fixture, body: &str) -> RequestBuilder {
    fixture
        .client
        .post(format!("{}/update/install", fixture.url))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_owned())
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
    let executable = install_dir.path().join("renamed-daemon");
    let (fixture, _) = Fixture::start_with_updates(feed.startup(&executable)).await;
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
async fn install_requires_a_paired_bearer_and_the_confirmed_ready_version() {
    let feed = Feed::bind().await;
    let install_dir = tempfile::tempdir().unwrap();
    let executable = install_dir.path().join("renamed-daemon");
    let (fixture, _) = Fixture::start_with_updates(feed.startup(&executable)).await;
    let remote = fixture
        .client
        .post(format!("{}/update/install", fixture.remote))
        .send()
        .await
        .unwrap();
    assert_eq!(remote.status(), StatusCode::NOT_FOUND);
    let install = || install_request(&fixture, INSTALL_REQUEST);
    for unpaired in [
        install(),
        install().bearer_auth(&fixture.operator),
        install().bearer_auth("unknown-device-bearer"),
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
    for request in [
        install().bearer_auth(token),
        install()
            .bearer_auth(token)
            .header(PROTOCOL_VERSION_HEADER, "1"),
    ] {
        assert_response(
            request.send().await.unwrap(),
            StatusCode::CONFLICT,
            INSTALL_NOT_READY,
        )
        .await;
    }
    assert_response(
        install_request(&fixture, "{}")
            .bearer_auth(token)
            .send()
            .await
            .unwrap(),
        StatusCode::UNPROCESSABLE_ENTITY,
        INVALID_INSTALL_REQUEST,
    )
    .await;

    for (request, status, expected) in [
        (
            install_request(&fixture, "{"),
            StatusCode::BAD_REQUEST,
            INSTALL_MALFORMED_JSON,
        ),
        (
            install_request(&fixture, &" ".repeat(2 * 1024 * 1024 + 1)),
            StatusCode::PAYLOAD_TOO_LARGE,
            INSTALL_BODY_TOO_LARGE,
        ),
        (
            fixture
                .client
                .post(format!("{}/update/install", fixture.url))
                .body(INSTALL_REQUEST),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            INSTALL_CONTENT_TYPE_REQUIRED,
        ),
    ] {
        assert_response(
            request.bearer_auth(token).send().await.unwrap(),
            status,
            expected,
        )
        .await;
    }
}

#[tokio::test]
async fn unavailable_update_reasons_never_schedule_a_feed_request() {
    let feed = Feed::bind().await;
    let install_dir = tempfile::tempdir().unwrap();
    let executable = install_dir.path().join("renamed-daemon");
    let valid = || feed.startup(&executable);
    let missing_executable = install_dir.path().join("missing/renamed-daemon");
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
                target: None,
                ..valid()
            },
        ),
        (
            "self_update_not_writable",
            feed.startup(&missing_executable),
        ),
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
                    checker.check_once(fixture.home.clone(), &fixture.update_client).await;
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
        if reason == "self_update_disabled" {
            let install = install_request(&fixture, INSTALL_REQUEST)
                .bearer_auth(device["token"].as_str().unwrap())
                .send()
                .await
                .unwrap();
            assert_eq!(install.status(), StatusCode::NOT_FOUND);
        }
    }
}

#[tokio::test]
async fn signed_newer_release_is_downloaded_verified_and_published_together() {
    let feed = Feed::bind().await;
    let install_dir = tempfile::tempdir().unwrap();
    let executable = install_dir.path().join("renamed-daemon");
    let (fixture, checker) = Fixture::start_with_updates(feed.startup(&executable)).await;
    let mut checker = checker.unwrap();
    let device = fixture.pair("Update desktop").await;
    let status = || request(&fixture).bearer_auth(device["token"].as_str().unwrap());

    tokio::join!(
        checker.check_once(fixture.home.clone(), &fixture.update_client),
        async {
            feed.announce("2.0.0").await;
            let archive = feed.request(ARCHIVE_V2_PATH).await;
            assert_response(status().send().await.unwrap(), StatusCode::OK, DOWNLOADING).await;
            reply(archive, ARCHIVE_V2).await;
            feed.signature(ARCHIVE_V2_PATH, SIGNATURE_V2).await;
        }
    );
    assert_response(status().send().await.unwrap(), StatusCode::OK, READY).await;

    let remote = fixture
        .client
        .get(format!("{}/update", fixture.remote))
        .bearer_auth(device["token"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        remote,
        json!({"version":"1.0.0", "state":{"kind":"unavailable", "reason":"self_update_disabled"}})
    );

    let cache = fixture.home.cache_dir().unwrap().join("daemon-update");
    let path = cache.join("2.0.0");
    assert_eq!(fs::read(path.join("archive.tar.gz")).unwrap(), ARCHIVE_V2);
    assert_eq!(
        fs::read_to_string(path.join("archive.tar.gz.sig")).unwrap(),
        SIGNATURE_V2
    );

    // Keep a second dispatcher registered so tracing-core doesn't cache the interest of
    // whichever test thread first reaches the shared logging::failure callsite.
    let _silent_dispatch = tracing::Dispatch::new(
        tracing_subscriber::registry().with(tracing::level_filters::LevelFilter::OFF),
    );

    // Both a corrupt payload and a relabelled signed payload leave the verified cache intact.
    for (payload, signature) in [
        (b"tampered".as_slice(), SIGNATURE_V3),
        (ARCHIVE_V2, SIGNATURE_V2),
    ] {
        tokio::join!(
            checker
                .check_once(fixture.home.clone(), &fixture.update_client)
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
        checker.check_once(fixture.home.clone(), &fixture.update_client),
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

    tokio::join!(
        checker.check_once(fixture.home.clone(), &fixture.update_client),
        async {
            feed.announce("2.0.0").await;
            reply(feed.request(ARCHIVE_V2_PATH).await, ARCHIVE_V2).await;
            feed.signature(ARCHIVE_V2_PATH, SIGNATURE_V2).await;
        }
    );
    assert_response(status().send().await.unwrap(), StatusCode::OK, READY).await;

    for version in ["1.0.0", "0.9.9"] {
        tokio::join!(
            checker.check_once(fixture.home.clone(), &fixture.update_client),
            feed.announce(version)
        );
        assert_response(status().send().await.unwrap(), StatusCode::OK, IDLE).await;
        assert!(feed.listener.accept().now_or_never().is_none());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn installs_replace_the_executable_and_adjacent_model_over_an_existing_backup() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory.path().join("renamed-daemon");
    let model = directory.path().join("recall-model");
    fs::write(&executable, b"old executable").unwrap();
    fs::create_dir(&model).unwrap();
    fs::write(model.join("version"), b"1.0.0").unwrap();
    let mut previous_executable = fs::read(&executable).unwrap();
    let feed = Feed::bind().await;

    for (running, target, expected) in [
        ("1.0.0", "2.0.0", INSTALL_ACCEPTED),
        ("2.0.0", "3.0.0", r#"{"version":"3.0.0"}"#),
    ] {
        let (fixture, _) =
            ready_to_install(&feed, feed.install_startup(&executable, running), target).await;
        let device = fixture.pair("Update desktop").await;
        let token = device["token"].as_str().unwrap();
        let install = |body| install_request(&fixture, body).bearer_auth(token);
        assert_response(
            install(r#"{"version":"9.0.0"}"#).send().await.unwrap(),
            StatusCode::CONFLICT,
            INSTALL_NOT_READY,
        )
        .await;
        assert_eq!(fs::read(&executable).unwrap(), previous_executable);
        let request = install(&format!(r#"{{"version":"{target}"}}"#));
        let response = request
            .header(PROTOCOL_VERSION_HEADER, "1")
            .send()
            .await
            .unwrap();
        assert_response(response, StatusCode::ACCEPTED, expected).await;
        assert_eq!(
            fs::read(directory.path().join("renamed-daemon.old")).unwrap(),
            previous_executable
        );
        assert_eq!(fs::read_to_string(model.join("version")).unwrap(), target);
        assert_eq!(
            fs::read_to_string(directory.path().join("recall-model.old/version")).unwrap(),
            running
        );
        let version = std::process::Command::new(&executable)
            .arg("--version")
            .output()
            .unwrap();
        assert!(version.status.success());
        assert_eq!(String::from_utf8(version.stdout).unwrap().trim(), target);
        previous_executable = fs::read(&executable).unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn failed_verification_preflight_and_partial_swap_leave_the_running_install_intact() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    fs::write(path.join("renamed-daemon"), b"old executable").unwrap();
    fs::create_dir(path.join("recall-model")).unwrap();
    fs::write(path.join("recall-model/version"), b"old model").unwrap();
    fs::write(path.join("renamed-daemon.old"), b"previous backup").unwrap();
    fs::create_dir(path.join("recall-model.old")).unwrap();
    fs::write(path.join("recall-model.old/version"), b"previous model").unwrap();
    let feed = Feed::bind().await;
    let (fixture, mut checker) = ready_to_install(
        &feed,
        feed.install_startup(&path.join("renamed-daemon"), "1.0.0"),
        "2.0.0",
    )
    .await;
    let device = fixture.pair("Update desktop").await;
    let token = device["token"].as_str().unwrap();
    let install = || install_request(&fixture, INSTALL_REQUEST).bearer_auth(token);
    let assert_original = || {
        assert_eq!(
            fs::read(path.join("renamed-daemon")).unwrap(),
            b"old executable"
        );
        assert_eq!(
            fs::read(path.join("recall-model/version")).unwrap(),
            b"old model"
        );
        assert_eq!(
            fs::read(path.join("renamed-daemon.old")).unwrap(),
            b"previous backup"
        );
        assert_eq!(
            fs::read(path.join("recall-model.old/version")).unwrap(),
            b"previous model"
        );
        assert!(!fixture.store.shutdown().requested());
    };

    let archive = fixture
        .home
        .cache_dir()
        .unwrap()
        .join("daemon-update/2.0.0/archive.tar.gz");
    let signed = fs::read(&archive).unwrap();
    let signature = fs::read_to_string(archive.with_extension("gz.sig")).unwrap();
    fs::write(&archive, b"tampered archive").unwrap();
    assert_response(
        install().send().await.unwrap(),
        StatusCode::INTERNAL_SERVER_ERROR,
        INSTALL_FAILED,
    )
    .await;
    assert_original();
    let status = || request(&fixture).bearer_auth(token);
    assert_response(status().send().await.unwrap(), StatusCode::OK, IDLE).await;
    tokio::join!(
        checker.check_once(fixture.home.clone(), &fixture.update_client),
        async {
            feed.announce("2.0.0").await;
            reply(feed.request(ARCHIVE_V2_PATH).await, &signed).await;
            feed.signature(ARCHIVE_V2_PATH, &signature).await;
        }
    );
    assert_response(status().send().await.unwrap(), StatusCode::OK, READY).await;

    for (flag, status, expected) in [
        (
            "wrong-version",
            StatusCode::UNPROCESSABLE_ENTITY,
            INSTALL_PREFLIGHT_FAILED,
        ),
        (
            "fail-rename",
            StatusCode::INTERNAL_SERVER_ERROR,
            INSTALL_FAILED,
        ),
    ] {
        fs::write(path.join(flag), []).unwrap();
        assert_response(install().send().await.unwrap(), status, expected).await;
        assert_original();
        fs::remove_file(path.join(flag)).unwrap();
    }

    assert_response(
        install().send().await.unwrap(),
        StatusCode::ACCEPTED,
        INSTALL_ACCEPTED,
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_claim_survives_disconnect_and_revocation_and_blocks_other_installs_through_drain() {
    for revoke in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        // A binary-only install can name its executable like a model backup.
        let executable = path.join("recall-model.old");
        fs::write(&executable, b"old executable").unwrap();
        fs::write(path.join("pause-preflight"), []).unwrap();
        let feed = Feed::bind().await;
        let (fixture, mut checker) =
            ready_to_install(&feed, feed.install_startup(&executable, "1.0.0"), "2.0.0").await;
        let model_cache = fixture.home.cache_dir().unwrap().join("recall-model");
        fs::create_dir(&model_cache).unwrap();
        fs::write(model_cache.join("version"), b"cached model").unwrap();
        let checking = tokio::spawn({
            let (home, client) = (fixture.home.clone(), fixture.update_client.clone());
            async move { checker.check_once(home, &client).await }
        });
        let manifest = feed.request("/app-latest/latest.json").await;
        let requester = fixture.pair("Requesting desktop").await;
        let other = fixture.pair("Other desktop").await;
        let token = other["token"].as_str().unwrap();
        let mut socket = TcpStream::connect(fixture.url.strip_prefix("http://").unwrap())
            .await
            .unwrap();
        socket.write_all(format!(
            "POST /update/install HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{INSTALL_REQUEST}",
            requester["token"].as_str().unwrap(), INSTALL_REQUEST.len(),
        ).as_bytes()).await.unwrap();
        timeout(DEADLINE, async {
            while !path.join("preflight-started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        use std::os::unix::fs::PermissionsExt;
        let staging = fs::read_dir(path)
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".metheus-update-")
            })
            .unwrap();
        assert_eq!(staging.metadata().unwrap().permissions().mode() & 0o077, 0);

        let install = || install_request(&fixture, INSTALL_REQUEST).bearer_auth(token);
        assert_response(
            install().send().await.unwrap(),
            StatusCode::CONFLICT,
            INSTALL_IN_PROGRESS,
        )
        .await;
        // A check that began before the install claim cannot publish a newer release.
        reply_manifest(manifest, "3.0.0").await;
        tokio::select! {
            biased;
            request = feed.listener.accept() => panic!("checker attempted to replace a claimed cache: {request:?}"),
            result = timeout(DEADLINE, checking) => result.unwrap().unwrap(),
        }
        assert_response(
            request(&fixture).bearer_auth(token).send().await.unwrap(),
            StatusCode::OK,
            READY,
        )
        .await;

        if revoke {
            let id = requester["device"]["id"].as_str().unwrap();
            assert_eq!(
                fixture
                    .client
                    .post(format!("{}/api/devices/paired/{id}/revoke", fixture.url))
                    .bearer_auth(&fixture.operator)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NO_CONTENT
            );
            let mut status = String::new();
            timeout(DEADLINE, BufReader::new(&mut socket).read_line(&mut status))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(status, "HTTP/1.1 401 Unauthorized\r\n");
        }
        drop(socket);
        fs::write(path.join("resume-preflight"), []).unwrap();
        timeout(DEADLINE, async {
            while !fixture.store.shutdown().restart_requested() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        fixture.store.drain().await;

        assert_response(
            install().send().await.unwrap(),
            StatusCode::CONFLICT,
            INSTALL_IN_PROGRESS,
        )
        .await;
        assert_response(
            install_request(&fixture, INSTALL_REQUEST)
                .send()
                .await
                .unwrap(),
            StatusCode::UNAUTHORIZED,
            UNAUTHORIZED,
        )
        .await;
        if revoke {
            assert_response(
                install_request(&fixture, INSTALL_REQUEST)
                    .bearer_auth(requester["token"].as_str().unwrap())
                    .send()
                    .await
                    .unwrap(),
                StatusCode::UNAUTHORIZED,
                UNAUTHORIZED,
            )
            .await;
        }
        assert_response(
            request(&fixture).bearer_auth(token).send().await.unwrap(),
            StatusCode::OK,
            READY,
        )
        .await;
        assert_eq!(
            fixture
                .client
                .get(format!("{}/health", fixture.url))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            fs::read(path.join("recall-model.old.old")).unwrap(),
            b"old executable"
        );
        assert!(executable.exists());
        assert!(!path.join("recall-model").exists());
        assert_eq!(
            fs::read(model_cache.join("version")).unwrap(),
            b"cached model"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_explicit_recall_model_override_preserves_the_adjacent_models() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let executable = path.join("renamed-daemon");
    fs::write(&executable, b"old executable").unwrap();
    for name in ["recall-model", "recall-model.old"] {
        fs::create_dir(path.join(name)).unwrap();
        fs::write(path.join(name).join("version"), name).unwrap();
    }
    let feed = Feed::bind().await;
    let (fixture, _) = ready_to_install(
        &feed,
        Startup {
            update_bundled_model: false,
            ..feed.install_startup(&executable, "1.0.0")
        },
        "2.0.0",
    )
    .await;
    let device = fixture.pair("Update desktop").await;
    assert_response(
        install_request(&fixture, INSTALL_REQUEST)
            .bearer_auth(device["token"].as_str().unwrap())
            .send()
            .await
            .unwrap(),
        StatusCode::ACCEPTED,
        INSTALL_ACCEPTED,
    )
    .await;
    for name in ["recall-model", "recall-model.old"] {
        assert_eq!(
            fs::read_to_string(path.join(name).join("version")).unwrap(),
            name
        );
    }
    assert_eq!(
        fs::read(path.join("renamed-daemon.old")).unwrap(),
        b"old executable"
    );
}

#[cfg(unix)]
async fn ready_to_install(feed: &Feed, startup: Startup<'_>, target: &str) -> (Fixture, Checker) {
    // These signed archives contain an executable shell fixture for --version and a model marker.
    let (archive_path, archive, signature) = match target {
        "2.0.0" => (
            ARCHIVE_V2_PATH,
            include_bytes!("../../../tests/fixtures/update-install-2.0.0.tar.gz").as_slice(),
            include_str!("../../../tests/fixtures/update-install-2.0.0.tar.gz.sig"),
        ),
        "3.0.0" => (
            ARCHIVE_V3_PATH,
            include_bytes!("../../../tests/fixtures/update-install-3.0.0.tar.gz").as_slice(),
            include_str!("../../../tests/fixtures/update-install-3.0.0.tar.gz.sig"),
        ),
        _ => panic!("missing signed release fixture for {target}"),
    };
    let (fixture, checker) = Fixture::start_with_updates(startup).await;
    let mut checker = checker.unwrap();
    tokio::join!(
        checker.check_once(fixture.home.clone(), &fixture.update_client),
        async {
            feed.announce(target).await;
            reply(feed.request(archive_path).await, archive).await;
            feed.signature(archive_path, signature).await;
        }
    );
    (fixture, checker)
}

const TARGET: &str = "x86_64-unknown-linux-gnu";
const ARCHIVE_V2_PATH: &str =
    "/app-v2.0.0/metheus-agent-daemon_2.0.0_x86_64-unknown-linux-gnu.tar.gz";
const ARCHIVE_V3_PATH: &str =
    "/app-v3.0.0/metheus-agent-daemon_3.0.0_x86_64-unknown-linux-gnu.tar.gz";
const ARCHIVE_V2: &[u8] = b"Agent Daemon 2.0.0 fixture";
const ARCHIVE_V3: &[u8] = b"Agent Daemon 3.0.0 fixture";
const SIGNATURE_V2: &str = concat!(
    "dW50cnVzdGVkIGNvbW1lbnQ6IGRhZW1vbiB1cGRhdGUgdGVzdCBzaWduYXR1cmUKUlVReU9EZ3Rk",
    "R1Z6ZEhQL2t5YWszblNZYWdXNHkveE1HRlRaWlNXS3V2Yys1R0ZHWkpVbGpLVzRETlZIeEZYSklz",
    "eGNJYXRFU1pkczJvWXkvVU5kTHFxK3kyRzl3eVQ0a3d3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVz",
    "dGFtcDoxCWZpbGU6bWV0aGV1cy1hZ2VudC1kYWVtb25fMi4wLjBfeDg2XzY0LXVua25vd24tbGlu",
    "dXgtZ251LnRhci5negl2ZXJzaW9uOjIuMC4wCkh4Z1cyNzVXSVE3QXhFV0JiODR3eWZKVUtrU0xJ",
    "MmdRTklSVElvRklpVmVBN3RQNStYNEVxS3VCdzA0YmYxSGRYWFEwYTVjVUR4ZmZGM2hPWUxsdkRBPT0K",
);
const SIGNATURE_V3: &str = concat!(
    "dW50cnVzdGVkIGNvbW1lbnQ6IGRhZW1vbiB1cGRhdGUgdGVzdCBzaWduYXR1cmUKUlVReU9EZ3Rk",
    "R1Z6ZEg1MGE5VElJSTU0M244RzdQNXNvR1RIcTE2amdQQUlha01pbXNXbXBXSjFIcmlFQjltMUov",
    "VHQ3WHE2UG5KRldGelYwRFZxdkxxRnMzc1hSU0lNL1FNPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVz",
    "dGFtcDoxCWZpbGU6bWV0aGV1cy1hZ2VudC1kYWVtb25fMy4wLjBfeDg2XzY0LXVua25vd24tbGlu",
    "dXgtZ251LnRhci5negl2ZXJzaW9uOjMuMC4wCnlXSG4wdUxUc0ZISnQ5M0tMUDY1STRDNlpxejlD",
    "ZGRJYUMwNVBablVkY3Zpa3VoR1JpNlIrbFpIdVE3U21mVmFzUUxSY0d0ZHRSVmptd3J2a2xhc0RBPT0K",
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

    fn startup<'a>(&'a self, executable: &'a Path) -> Startup<'a> {
        Startup {
            enabled: true,
            executable: Some(executable),
            target: Some(TARGET),
            feed: &self.url,
            public_key: PUBLIC_KEY,
            ..startup()
        }
    }

    #[cfg(unix)]
    fn install_startup<'a>(&'a self, executable: &'a Path, version: &'static str) -> Startup<'a> {
        Startup {
            version,
            public_key: include_str!("../../../tests/fixtures/update-install-test.pub"),
            ..self.startup(executable)
        }
    }

    async fn announce(&self, version: &str) {
        reply_manifest(self.request("/app-latest/latest.json").await, version).await;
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

async fn reply_manifest(socket: TcpStream, version: &str) {
    let manifest = json!({"version": version, "platforms": {}, "protocolVersion": 9});
    reply(socket, manifest.to_string().as_bytes()).await;
}

async fn reply(mut socket: TcpStream, payload: &[u8]) {
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    socket.write_all(headers.as_bytes()).await.unwrap();
    socket.write_all(payload).await.unwrap();
}
