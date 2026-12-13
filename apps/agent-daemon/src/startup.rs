//! Per-launch overrides. Command line wins over environment, then Daemon Home defaults.

use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context, Result, ensure};

use crate::config::Config;

pub(crate) struct Remote {
    pub(crate) address: SocketAddr,
    pub(crate) tls: Option<Tls>,
}

pub(crate) struct Tls {
    pub(crate) cert: PathBuf,
    /// Omit for a combined certificate and private key PEM.
    pub(crate) key: Option<PathBuf>,
}

pub(crate) struct Options {
    pub(crate) remote: Option<Remote>,
    pub(crate) screen_executor: Option<PathBuf>,
    vault_key_file: Option<PathBuf>,
    pub(crate) file_logs: bool,
    listen_port: Option<u16>,
    no_self_update: bool,
    host_tools: Option<bool>,
    workspace: Option<PathBuf>,
}

impl Options {
    pub(crate) fn parse<'a>(mut args: impl Iterator<Item = &'a OsString>) -> Result<Self> {
        let mut flags = HashMap::new();
        while let Some(flag) = args.next() {
            let flag = flag.to_str().context("unknown_or_duplicate_argument")?;
            let (flag, inline) = match flag.split_once('=') {
                Some(("--host-tools", value)) => ("--host-tools", Some(value)),
                _ => (flag, None),
            };
            let value = match flag {
                "--file-logs" | "--no-self-update" => OsString::from("true"),
                "--host-tools" => OsString::from(inline.unwrap_or("true")),
                "--listen-port"
                | "--workspace"
                | "--vault-key-file"
                | "--remote-listen"
                | "--tls-cert"
                | "--tls-key"
                | "--bot-screen-executor" => args
                    .next()
                    .filter(|value| {
                        !value.is_empty() && !value.as_encoded_bytes().starts_with(b"--")
                    })
                    .context("missing_startup_value")?
                    .clone(),
                _ => anyhow::bail!("unknown_or_duplicate_argument"),
            };
            ensure!(
                flags.insert(flag, value).is_none(),
                "unknown_or_duplicate_argument"
            );
        }
        let value =
            |flag: &str, variable: &str| flags.get(flag).cloned().or_else(|| env::var_os(variable));
        let cert = value("--tls-cert", "METHEUS_TLS_CERT").map(PathBuf::from);
        let key = value("--tls-key", "METHEUS_TLS_KEY").map(PathBuf::from);
        let address = parse(
            value("--remote-listen", "METHEUS_REMOTE_LISTEN"),
            "invalid_remote_listen",
        )?;
        ensure!(
            address.is_some() || (cert.is_none() && key.is_none()),
            "remote_listen_required"
        );
        let tls = match cert {
            Some(cert) => {
                ensure!(!cert.as_os_str().is_empty(), "tls_cert_required");
                ensure!(
                    !key.as_ref().is_some_and(|path| path.as_os_str().is_empty()),
                    "invalid_tls_key"
                );
                Some(Tls { cert, key })
            }
            None if key.is_some() => anyhow::bail!("tls_cert_required"),
            None => None,
        };
        let vault_key_file = value("--vault-key-file", "METHEUS_VAULT_KEY_FILE").map(PathBuf::from);
        if let Some(path) = &vault_key_file {
            ensure!(
                path.is_absolute() || path.starts_with("$CREDENTIALS_DIRECTORY"),
                "invalid_vault_key_file"
            );
        }
        Ok(Self {
            remote: address.map(|address| Remote { address, tls }),
            screen_executor: value("--bot-screen-executor", "METHEUS_BOT_SCREEN_EXECUTOR")
                .map(PathBuf::from),
            vault_key_file,
            file_logs: flags.contains_key("--file-logs"),
            listen_port: parse(
                value("--listen-port", "METHEUS_LISTEN_PORT"),
                "invalid_listen_port",
            )?,
            no_self_update: parse(
                value("--no-self-update", "METHEUS_NO_SELF_UPDATE"),
                "invalid_no_self_update",
            )?
            .unwrap_or(false),
            host_tools: parse(
                value("--host-tools", "METHEUS_HOST_TOOLS"),
                "invalid_host_tools",
            )?,
            workspace: value("--workspace", "METHEUS_WORKSPACE").map(PathBuf::from),
        })
    }

    pub(crate) fn apply(self, mut config: Config) -> Config {
        if let Some(port) = self.listen_port {
            config.listen_port = port;
        }
        if self.no_self_update {
            config.self_update = false;
        }
        if let Some(enabled) = self.host_tools {
            config.host_tools_enabled = enabled;
        }
        if let Some(path) = self.vault_key_file {
            config.vault_key_file = Some(path);
        }
        if let Some(workspace) = self.workspace {
            config.workspace = workspace;
        }
        config
    }
}

fn parse<T: FromStr>(value: Option<OsString>, error: &'static str) -> Result<Option<T>> {
    value
        .map(|v| v.to_str().and_then(|v| v.parse().ok()).context(error))
        .transpose()
}
