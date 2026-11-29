use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{any, post};
use axum::{Json, Router};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::rustls::{self, pki_types::pem::PemObject};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

use super::{Client, Command, Path, Value, fs, init, json, linear_app, listening, start};

const AUTHORIZE: &str = "https://linear.app/oauth/authorize?state=fixture";

struct TlsListener(TcpListener, TlsAcceptor);

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = self.0.accept().await.unwrap();
            if let Ok(tls) = self.1.accept(stream).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

async fn tls_listener(directory: &Path) -> TlsListener {
    let openssl = |args: &[&str]| {
        let output = Command::new("openssl")
            .args(args)
            .current_dir(directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    openssl(&[
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-noenc",
        "-days",
        "1",
        "-subj",
        "/CN=Metheus fixture CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-out",
        "ca.pem",
        "-keyout",
        "ca.key",
    ]);
    openssl(&[
        "req",
        "-new",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-noenc",
        "-subj",
        "/CN=Metheus fixture server",
        "-addext",
        "subjectAltName=IP:127.0.0.1",
        "-out",
        "server.csr",
        "-keyout",
        "server.key",
    ]);
    openssl(&[
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-set_serial",
        "1",
        "-days",
        "1",
        "-copy_extensions",
        "copy",
        "-out",
        "server.pem",
    ]);
    let certificate =
        rustls::pki_types::CertificateDer::from_pem_file(directory.join("server.pem")).unwrap();
    let key =
        rustls::pki_types::PrivateKeyDer::from_pem_file(directory.join("server.key")).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![certificate], key)
    .unwrap();
    TlsListener(
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TlsAcceptor::from(Arc::new(config)),
    )
}

#[tokio::test]
#[ignore = "requires OpenSSL and Linux certificate store overrides"]
async fn linear_staging_uses_tls_and_the_fixed_oauth_contract() {
    let profile = tempfile::tempdir().unwrap();
    let cwd = profile.path();
    let root = cwd.join("instance");
    assert!(init(&root, cwd).status.success());
    let listener = tls_listener(cwd).await;
    let origin = format!("https://{}", listener.0.local_addr().unwrap());
    fs::write(
        root.join("config.toml"),
        format!("listen_port = 0\nlinear_staging_broker_origin = {origin:?}\n"),
    )
    .unwrap();
    let token = fs::read_to_string(root.join("secrets/settings-token")).unwrap();
    let (starts, mut start_requests) = mpsc::unbounded_channel();
    let (exchanges, mut exchange_requests) = mpsc::unbounded_channel();
    let router = Router::new()
        .route(
            "/api/plugins/oauth/start",
            post({
                let count = AtomicUsize::new(0);
                let count = Arc::new(count);
                move |Json(body): Json<Value>| {
                    let index = count.fetch_add(1, Ordering::Relaxed);
                    let starts = starts.clone();
                    async move {
                        let response = match index {
                            0 => Json(json!({"url": body["callbackUrl"]})).into_response(),
                            1 => (StatusCode::FOUND, [("location", "/redirect-trap")])
                                .into_response(),
                            _ => Json(json!({"url": AUTHORIZE})).into_response(),
                        };
                        starts.send(body).unwrap();
                        response
                    }
                }
            }),
        )
        .route(
            "/redirect-trap",
            any(|| async { Json(json!({"url": AUTHORIZE})) }),
        )
        .route(
            "/api/plugins/oauth/token",
            post(move |Json(body): Json<Value>| async move {
                exchanges.send(body).unwrap();
                StatusCode::UNAUTHORIZED
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::builder()
        .no_proxy()
        .timeout(super::Duration::from_secs(5))
        .build()
        .unwrap();

    let mut command = start(&root, cwd);
    command
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
    let (mut untrusted, endpoint) = listening(command).await;
    let app = linear_app(&client, &endpoint, &token).await;
    let id = app["id"].as_str().unwrap();
    let callback = format!("{endpoint}/api/plugins/oauth/callback");
    let response = client
        .post(format!("{endpoint}/settings/mcp/{id}/oauth"))
        .bearer_auth(&token)
        .json(&json!({"callbackUrl":callback}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(start_requests.try_recv().is_err());
    untrusted.kill().await.unwrap();

    let mut command = start(&root, cwd);
    command
        .env("SSL_CERT_FILE", cwd.join("ca.pem"))
        .env_remove("SSL_CERT_DIR")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env("HTTPS_PROXY", origin.replace("https://", "http://"))
        .env("https_proxy", origin.replace("https://", "http://"));
    let (mut daemon, endpoint) = listening(command).await;
    let route = format!("{endpoint}/settings/mcp/{id}/oauth");
    let callback = format!("{endpoint}/api/plugins/oauth/callback");
    let authorize = || {
        client
            .post(&route)
            .bearer_auth(&token)
            .json(&json!({"callbackUrl":callback}))
            .send()
    };
    for _ in 0..2 {
        assert_eq!(
            authorize().await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(start_requests.try_recv().unwrap()["callbackUrl"], callback);
    }
    let flow: Value = authorize()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(flow["url"], AUTHORIZE);
    let request = start_requests.try_recv().unwrap();
    assert_eq!(request["providerId"], "linear");
    assert_eq!(request["callbackUrl"], callback);
    assert!(request.get("verifier").is_none());

    let mut callback_url = reqwest::Url::parse(&callback).unwrap();
    callback_url.query_pairs_mut().extend_pairs([
        ("state", request["localState"].as_str().unwrap()),
        ("code", "fixture-code"),
        ("brokerState", "fixture-state"),
    ]);
    let response = client.get(callback_url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let exchange = exchange_requests.try_recv().unwrap();
    let verifier = exchange["verifier"].as_str().unwrap();
    assert_eq!(
        exchange,
        json!({"grantType":"authorization_code", "code":"fixture-code", "state":"fixture-state", "verifier":verifier})
    );
    assert_eq!(
        request["challenge"],
        URL_SAFE_NO_PAD
            .encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref())
    );
    assert_eq!(
        linear_app(&client, &endpoint, &token).await["connectionCount"],
        0
    );
    daemon.kill().await.unwrap();
    server.abort();
}
