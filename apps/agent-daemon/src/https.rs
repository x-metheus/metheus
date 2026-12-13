//! Native TLS for the optional remote listener.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use axum::Router;
use hyper::{
    Request,
    body::Incoming,
    server::conn::http1,
    service::{Service, service_fn},
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinSet,
};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{
    self, ServerConfig,
    crypto::aws_lc_rs,
    pki_types::{
        CertificateDer, PrivateKeyDer,
        pem::{self, PemObject},
    },
    server::ParsedCertificate,
    version,
};
use zeroize::Zeroizing;

use crate::startup::Https;

const MAX_CONNECTIONS: usize = 128;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// Only the HTTPS transport can construct this after a successful handshake.
#[derive(Clone, Copy)]
pub(crate) struct TrustedHttps(());

pub(crate) struct Listener {
    socket: TcpListener,
    acceptor: TlsAcceptor,
}

impl Listener {
    pub(crate) async fn bind(options: Https) -> Result<Self> {
        let mut config = server_config(&options)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let socket = TcpListener::bind(options.address)
            .await
            .context("https_bind_failed")?;
        Ok(Self {
            socket,
            acceptor: TlsAcceptor::from(Arc::new(config)),
        })
    }

    pub(crate) async fn serve(self, router: Router, mut shutdown: watch::Receiver<()>) {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = connections.join_next(), if !connections.is_empty() => (),
                result = self.socket.accept() => match result {
                    Ok(_) if connections.len() >= MAX_CONNECTIONS => continue,
                    Ok((stream, _)) => {
                        connections.spawn(serve_connection(
                            stream, self.acceptor.clone(), router.clone(), shutdown.clone(),
                        ));
                    }
                    Err(error) => {
                        tracing::warn!(?error, "HTTPS accept failed");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        }
        drop(self.socket);
        while connections.join_next().await.is_some() {}
    }
}

async fn serve_connection(
    stream: TcpStream,
    acceptor: TlsAcceptor,
    router: Router,
    mut shutdown: watch::Receiver<()>,
) {
    let stream = tokio::select! {
        _ = shutdown.changed() => return,
        result = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)) => match result {
            Ok(Ok(stream)) => stream,
            _ => return,
        }
    };
    let router = TowerToHyperService::new(router);
    let service = service_fn(move |mut request: Request<Incoming>| {
        request.extensions_mut().insert(TrustedHttps(()));
        router.call(request)
    });
    // Limit each request's headers, leaving the response lifetime to the SSE handler.
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    tokio::select! {
        _ = &mut connection => (),
        _ = shutdown.changed() => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        }
    }
}

fn server_config(options: &Https) -> Result<ServerConfig> {
    let cert = Zeroizing::new(fs::read(&options.cert).context("tls_cert_read_failed")?);
    let key = options
        .key
        .as_ref()
        .map(fs::read)
        .transpose()
        .context("tls_key_read_failed")?
        .map(Zeroizing::new);
    let key = key.as_ref().unwrap_or(&cert);
    // Encrypted PKCS#8 is skipped by the PEM reader. Traditional OpenSSL PEM
    // instead marks encryption in a header inside the key section.
    ensure!(
        !key.split(|&byte| byte == b'\n').any(|line| {
            line.starts_with(b"-----BEGIN ENCRYPTED PRIVATE KEY-----")
                || line.starts_with(b"Proc-Type: 4,ENCRYPTED")
        }),
        "tls_key_encrypted"
    );
    let chain = CertificateDer::pem_slice_iter(&cert)
        .collect::<Result<Vec<_>, _>>()
        .context("tls_cert_invalid")?;
    ensure!(!chain.is_empty(), "tls_cert_invalid");
    for certificate in &chain {
        ParsedCertificate::try_from(certificate).context("tls_cert_invalid")?;
    }
    let key = PrivateKeyDer::from_pem_slice(key).map_err(|error| match error {
        pem::Error::NoItemsFound => anyhow::Error::msg("tls_key_missing"),
        _ => anyhow::Error::msg("tls_key_invalid"),
    })?;
    ServerConfig::builder_with_provider(aws_lc_rs::default_provider().into())
        .with_protocol_versions(&[&version::TLS13, &version::TLS12])
        .context("tls_protocol_configuration_failed")?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|error| match error {
            rustls::Error::InconsistentKeys(_) => anyhow::Error::msg("tls_key_mismatch"),
            _ => anyhow::Error::msg("tls_key_invalid"),
        })
}
