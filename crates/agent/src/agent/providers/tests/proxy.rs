use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Redirect};
use futures::StreamExt;
use rig_core::http_client::{Bytes, DynHttpClient, HttpClientExt, Request};
use tokio::net::TcpListener;

use super::*;
use crate::agent::providers::{
    builtin_http, connect_builtin, connect_responses, discover, provider_http,
};

#[tokio::test]
async fn configured_providers_use_the_same_proxy_for_models_completions_and_streams() {
    proxy_scenario(false).await;
}

#[cfg(any(windows, target_os = "macos"))]
#[tokio::test]
async fn providers_follow_live_system_exceptions_without_environment_proxies() {
    proxy_scenario(true).await;
}

async fn proxy_scenario(native: bool) {
    const CHILD: &str = "METHEUS_TEST_PROVIDER_PROXY";
    if let Ok(address) = std::env::var(CHILD) {
        let base = format!("http://{address}");
        #[cfg(any(windows, target_os = "macos"))]
        if native {
            let bypass =
                metheus_daemon_core::network::install_model_proxy(address.parse().unwrap());
            for excluded in [false, true, false] {
                bypass.store(excluded, std::sync::atomic::Ordering::SeqCst);
                exercise_providers(&base).await;
            }
            return;
        }
        exercise_providers(&base).await;
        return;
    }

    // Set the environment before either shared client is initialized, without
    // mutating the process environment of other concurrent tests.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, mut seen) = mpsc::unbounded_channel();
    let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let tx = tx.clone();
        async move {
            tx.send((uri.clone(), headers)).unwrap();
            match uri.path() {
                "/models" => Json(json!({"data":[{"id":"fixture"}]})).into_response(),
                "/redirect" => {
                    let mut redirect =
                        Redirect::temporary(&format!("http://localhost:{}/stream", address.port()))
                            .into_response();
                    // A valid Location must be followed without draining the 307 body.
                    *redirect.body_mut() =
                        axum::body::Body::from_stream(futures::stream::pending::<
                            Result<Bytes, std::io::Error>,
                        >());
                    redirect
                }
                "/stream" => {
                    ([("content-type", "text/event-stream")], "data: done\n\n").into_response()
                }
                _ => StatusCode::BAD_REQUEST.into_response(),
            }
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let name = std::thread::current().name().unwrap().to_owned();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", &name])
        .env_remove("REQUEST_METHOD")
        .env(CHILD, address.to_string());
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
        child.env_remove(key).env_remove(key.to_ascii_lowercase());
    }
    if !native {
        child
            .env("HTTP_PROXY", format!("http://{address}"))
            .env("NO_PROXY", "localhost");
    }
    let status = child.status().await.unwrap();
    server.abort();
    assert!(status.success());
    let routes: &[bool] = if native {
        &[true, false, true]
    } else {
        &[true]
    };
    for &proxied in routes {
        assert_requests(&mut seen, proxied);
    }
    assert!(seen.try_recv().is_err());
}

fn assert_requests(seen: &mut mpsc::UnboundedReceiver<(Uri, HeaderMap)>, proxied: bool) {
    for path in [
        "/models",
        "/models",
        "/responses",
        "/chat/completions",
        "/v1/messages",
        "/stream",
        "/redirect",
    ] {
        let (uri, _) = seen.try_recv().unwrap();
        assert_eq!(uri.path(), path);
        assert_eq!(uri.authority().is_some(), proxied, "wrong route for {path}");
    }
    let (uri, headers) = seen.try_recv().unwrap();
    assert_eq!(uri, "/stream", "the localhost redirect should go direct");
    for name in ["authorization", "x-api-key", "x-custom-secret", "referer"] {
        assert!(
            !headers.contains_key(name),
            "forwarded {name} across origins"
        );
    }
}

async fn exercise_providers(base: &str) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let db = schema::open(file.path()).unwrap();
    let input = serde_json::from_value(json!({
        "name": "Proxy fixture", "model": "fixture", "baseUrl": base,
        "authentication": "apiKey", "apiKey": "fixture-key"
    }))
    .unwrap();
    let save = prepare_save(&db, None, input).unwrap();
    assert_eq!(discover(save.target()).await.unwrap(), ["fixture"]);
    let responses = connect_responses(
        save.target(),
        "fixture",
        Uuid::new_v4(),
        0,
        ModelTokenLimits::default(),
    )
    .unwrap();
    validate_save(save).await.unwrap();
    let builtin = |provider| {
        connect_builtin(
            provider,
            "fixture",
            Some(base),
            &String::from("fixture-key").into(),
            ModelTokenLimits::default(),
        )
        .unwrap()
    };
    for connection in [
        responses,
        builtin(Provider::OpenAi),
        builtin(Provider::Anthropic),
    ] {
        let error = connection
            .handler
            .0
            .handle(
                EffectKind::Completion {
                    request: CompletionRequest::new("Hello").into(),
                    stream: true,
                },
                Dispatch::new(EffectId::from_raw(1), true),
            )
            .await
            .into_outcome()
            .await
            .unwrap_err();
        assert_eq!(error.http_status, Some(400));
    }

    // Metheus currently requests whole completions. Exercise both streaming
    // transports explicitly, including a cross-origin 307 for built-in models.
    for (http, path) in [
        (DynHttpClient::new(provider_http().unwrap()), "stream"),
        (builtin_http().unwrap(), "redirect"),
    ] {
        let request = Request::post(format!("{base}/{path}"))
            .header("authorization", "Bearer fixture")
            .header("x-api-key", "fixture")
            .header("x-custom-secret", "fixture")
            .body(Bytes::new())
            .unwrap();
        let mut stream = tokio::time::timeout(Duration::from_secs(3), http.send_streaming(request))
            .await
            .expect("a redirect must not wait for its response body")
            .unwrap()
            .into_body();
        assert_eq!(stream.next().await.unwrap().unwrap(), "data: done\n\n");
    }
}
