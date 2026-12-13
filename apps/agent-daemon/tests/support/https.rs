use std::fs;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::Command;

use rcgen::{CertifiedKey, KeyPair};

pub(crate) struct Https {
    pub(crate) address: SocketAddr,
    pub(crate) identity: CertifiedKey<KeyPair>,
}

impl Https {
    pub(crate) fn new() -> Self {
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        Self { address, identity }
    }

    pub(crate) fn configure(&self, command: &mut Command, directory: &Path) {
        let pem = directory.join("server.pem");
        fs::write(
            &pem,
            self.identity.cert.pem() + &self.identity.signing_key.serialize_pem(),
        )
        .unwrap();
        command
            .arg("--remote-listen")
            .arg(self.address.to_string())
            .arg("--tls-cert")
            .arg(pem);
    }

    pub(crate) fn url(&self) -> String {
        format!("https://{}", self.address)
    }

    pub(crate) fn client(&self) -> reqwest::ClientBuilder {
        let cert = reqwest::Certificate::from_der(self.identity.cert.der()).unwrap();
        reqwest::Client::builder().no_proxy().tls_certs_only([cert])
    }
}
