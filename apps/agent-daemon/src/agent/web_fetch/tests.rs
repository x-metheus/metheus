use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oauth2::http::Response as HttpResponse;
use reqwest::{Response, StatusCode};
use rig_harness::prelude::{App, Footprint, ToolDef};
use serde_json::json;
use url::Url;
use uuid::Uuid;

use super::page::page;
use super::{Call, Failure, register};
use crate::agent::conversation::ConversationTools;
use crate::approvals::{self, Decision, Event, Status};
use crate::store::Store;

#[test]
fn registers_a_shared_read_without_search_configuration() {
    let mut app = App::new();
    app.insert_resource(ConversationTools {
        shared: Vec::new(),
        root_only: Vec::new(),
    });
    register(&mut app);
    let world = app.world_mut();
    assert!(
        world
            .resource::<ConversationTools>()
            .shared
            .contains(&"web_fetch")
    );
    let mut tools = world.query::<(&ToolDef, &Footprint)>();
    assert!(tools.iter(world).any(|(tool, footprint)| {
        tool.0.name.as_str() == "web_fetch" && footprint.0.reads_only()
    }));
}

fn response(status: StatusCode, header: (&str, &str), body: &str) -> Response {
    HttpResponse::builder()
        .status(status)
        .header(header.0, header.1)
        .body(body.to_owned())
        .expect("valid HTTP fixture")
        .into()
}

#[tokio::test]
async fn public_html_returns_readable_untrusted_content() {
    let result = page("https://example.org/updates#latest", |url: Url| {
        assert_eq!(url.as_str(), "https://example.org/updates");
        ready(Ok(response(
            StatusCode::OK,
            ("content-type", "text/html; charset=utf-8"),
            "<title>Updates</title><h1>Release &amp; notes</h1><p>v<strong>1</strong>.2</p><script>hidden script</script>",
        )))
    })
    .await
    .expect("a public page can be read");
    assert_eq!(result.url, "https://example.org/updates");
    assert_eq!(result.untrusted_content, "Release & notes v1.2");
}

#[tokio::test]
async fn follows_public_redirects_and_reports_the_final_url() {
    let result = page("http://example.org/updates", |url: Url| {
        ready(Ok(match url.as_str() {
            "http://example.org/updates" => response(
                StatusCode::MOVED_PERMANENTLY,
                ("location", "https://www.example.org/updates"),
                "",
            ),
            "https://www.example.org/updates" => {
                response(StatusCode::FOUND, ("location", "/release-notes#latest"), "")
            }
            "https://www.example.org/release-notes" => response(
                StatusCode::OK,
                ("content-type", "text/plain"),
                "Version 2 is out.",
            ),
            other => panic!("unexpected URL: {other}"),
        }))
    })
    .await
    .expect("public redirect chain");
    assert_eq!(result.url, "https://www.example.org/release-notes");
    assert_eq!(result.untrusted_content, "Version 2 is out.");
}

#[tokio::test]
async fn redirect_cannot_reach_nonpublic_destinations() {
    for destination in [
        "http://127.0.0.1/admin",
        "http://[::ffff:192.168.1.2]/admin",
        "http://169.254.169.254/",
        "https://example.localhost./",
        "https://user:password@example.org/",
        "file:///etc/hostname",
    ] {
        let failure = page("https://example.org/updates", |url: Url| {
            assert_eq!(url.as_str(), "https://example.org/updates");
            ready(Ok(response(
                StatusCode::FOUND,
                ("location", destination),
                "",
            )))
        })
        .await
        .expect_err("nonpublic redirect must be rejected");
        assert_eq!(failure, Failure::OutsidePublicWeb, "{destination}");
    }
}

#[tokio::test]
async fn large_text_responses_are_truncated_at_a_character_boundary() {
    let body = format!("A{}", "🦀".repeat(256 * 1024));
    let result = page("https://example.org/notes.txt", |_| {
        ready(Ok(response(
            StatusCode::OK,
            ("content-type", "text/plain"),
            &body,
        )))
    })
    .await
    .expect("bounded public text response");
    assert!(result.truncated);
    assert!(result.untrusted_content.len() <= 24 * 1024);
    assert!(body.starts_with(&result.untrusted_content));
}

#[test]
fn dns_answers_must_all_be_public() {
    let public = "93.184.215.14:0".parse().expect("public test address");
    let private = "[::ffff:10.0.0.1]:0".parse().expect("private test address");
    assert!(super::network::public_addresses([public, private].into_iter()).is_err());
    let accepted = super::network::public_addresses([public].into_iter())
        .expect("public address is usable by the connector")
        .collect::<Vec<_>>();
    assert_eq!(accepted, vec![public]);
}

#[tokio::test]
async fn approval_controls_each_http_request_including_redirects() {
    let database = tempfile::NamedTempFile::new().expect("temporary database");
    let store = Store::open(database.path()).expect("initialized Store");
    let bot = store
        .create_bot("Release watcher".into())
        .await
        .expect("Bot")
        .id;
    let settings = serde_json::from_value(json!({
        "mode": "run_all", "alwaysAsk": [], "allowWithoutAsking": []
    }))
    .expect("Bot permissions");
    store
        .save_bot_permissions(settings)
        .await
        .expect("save permissions");

    let call = Call {
        store: store.clone(),
        bot,
        source: None,
    };
    let requests = Arc::new(AtomicUsize::new(0));
    let recorded = requests.clone();
    let fetch = tokio::spawn(async move {
        call.fetch("https://example.org/updates", |url: Url| {
            recorded.fetch_add(1, Ordering::Relaxed);
            assert_eq!(url.as_str(), "https://example.org/updates");
            ready(Ok(response(
                StatusCode::FOUND,
                ("location", "https://www.example.org/releases"),
                "",
            )))
        })
        .await
    });
    let (first, approval) = pending_approval(&store, bot, 0).await;
    assert_eq!(approval.tool, "web_fetch");
    assert_eq!(approval.operation, "https://example.org/updates");
    assert_eq!(requests.load(Ordering::Relaxed), 0);
    assert!(
        store
            .resolve_approval(bot, approval.id, Decision::Approve, None)
            .await
            .expect("allow first URL")
    );

    let (_, approval) = pending_approval(&store, bot, first).await;
    assert_eq!(approval.operation, "https://www.example.org/releases");
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    assert!(
        store
            .resolve_approval(bot, approval.id, Decision::Deny, None)
            .await
            .expect("deny redirect")
    );
    let result = tokio::time::timeout(Duration::from_secs(5), fetch)
        .await
        .expect("fetch settled")
        .expect("fetch task ran");
    assert_eq!(result.expect_err("approval denied"), Failure::Denied);
    assert_eq!(requests.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_transient_failure_does_not_repeat_a_manually_approved_fetch() {
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let bot = store
        .create_bot("Manual Web fetch".into())
        .await
        .unwrap()
        .id;
    let call = Call {
        store: store.clone(),
        bot,
        source: None,
    };
    let requests = AtomicUsize::new(0);
    let fetch = call.fetch("https://example.org/updates", |_| {
        requests.fetch_add(1, Ordering::Relaxed);
        ready(Ok(response(
            StatusCode::SERVICE_UNAVAILABLE,
            ("content-type", "text/plain"),
            "busy",
        )))
    });
    let approve = async {
        let (_, approval) = pending_approval(&store, bot, 0).await;
        assert!(
            store
                .resolve_approval(bot, approval.id, Decision::Approve, None)
                .await
                .unwrap()
        );
    };
    let (result, ()) = tokio::join!(fetch, approve);
    assert_eq!(
        result.unwrap_err(),
        Failure::HttpStatus(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(requests.load(Ordering::Relaxed), 1);
}

async fn pending_approval(store: &Store, bot: Uuid, after: i64) -> (i64, Event) {
    let mut changes = store.watch_events();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            for entry in store.events_after(bot, after).await.expect("read events") {
                if entry.name == approvals::EVENT {
                    let event: Event = serde_json::from_str(&entry.data).expect("approval event");
                    if matches!(event.status, Status::Pending) {
                        return (entry.id, event);
                    }
                }
            }
            changes.changed().await.expect("events are available");
        }
    })
    .await
    .expect("Web request needs an approval when the reviewer has no user message")
}
