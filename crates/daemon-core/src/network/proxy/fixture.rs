//! Isolated provider tests use one loopback listener for the proxy and origin.

use std::net::SocketAddr;
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

use proxy_watch::{ManualProxy, ProxyConfig, ProxyConfigSource, SourceRecord, parse};

static MODEL: OnceLock<(SocketAddr, AtomicBool)> = OnceLock::new();

/// Toggle the system exclusion between requests in a dedicated test process.
pub fn install_model_proxy(address: SocketAddr) -> &'static AtomicBool {
    assert!(address.ip().is_loopback());
    MODEL.set((address, AtomicBool::new(false))).unwrap();
    &MODEL.get().unwrap().1
}

pub(super) fn model_settings() -> Option<ProxyConfig> {
    let (address, bypass) = MODEL.get()?;
    let rules = if bypass.load(Ordering::SeqCst) {
        "localhost,127.0.0.1"
    } else {
        "<-loopback>,localhost"
    };
    let manual = ManualProxy::new(
        parse::proxy_server(&address.to_string()),
        parse::no_proxy(rules),
    );
    Some(ProxyConfig::from_records(vec![SourceRecord::manual(
        ProxyConfigSource::Caller,
        manual,
    )]))
}
