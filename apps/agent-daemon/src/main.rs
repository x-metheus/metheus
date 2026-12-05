mod agent;
mod api;
mod approvals;
mod attachments;
mod cards;
mod credential_attachments;
mod credential_requests;
mod desktop_tools;
mod duties;
mod ephemeral_credentials;
mod file_changes;
mod host_tools;
mod logging;
mod mcp;
mod network;
mod precheck;
mod recall;
mod recall_assets;
mod settings;
mod store;
mod user_memory;
mod web_search;
mod workspace_path;

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::{env, io};

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use metheus_daemon_instance::{DaemonHome, DaemonHomeError, LockedDaemonHome};
use rig_harness::AppExit;
use rig_harness::prelude::Wake;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::store::Store;

const DESKTOP_INGRESS_ENV: &str = "METHEUS_DESKTOP_HTTPS_INGRESS_TOKEN";

fn main() -> AppExit {
    let command = command();
    let log_directory = match &command {
        Ok(Command::Start {
            home,
            file_logs: true,
        }) => Some(home.log_dir()),
        _ => None,
    };
    logging::init(log_directory);
    tracing::info!(pid = std::process::id(), "Agent Daemon startup");
    match command.and_then(run) {
        Ok(exit) => exit,
        Err(error) => {
            let error_code = error
                .downcast_ref::<DaemonHomeError>()
                .map(DaemonHomeError::code)
                .or_else(|| error.downcast_ref::<&str>().copied())
                .unwrap_or("startup_failed");
            logging::failure(error_code, "Agent Daemon startup failed", &error);
            AppExit::error()
        }
    }
}

enum Command {
    Start {
        home: LockedDaemonHome,
        file_logs: bool,
    },
    Recall {
        directory: PathBuf,
        download: bool,
    },
}

fn command() -> Result<Command> {
    let mut args = env::args_os().skip(1).peekable();
    if let Some(option @ ("--prepare-recall-model" | "--verify-recall-model")) =
        args.peek().and_then(|value| value.to_str())
    {
        let download = option == "--prepare-recall-model";
        args.next();
        let directory = args
            .next()
            .context("missing_recall_model_directory")?
            .into();
        anyhow::ensure!(args.next().is_none(), "unexpected_recall_argument");
        return Ok(Command::Recall {
            directory,
            download,
        });
    }
    let file_logs = match args.next() {
        None => false,
        Some(option) if option == "--file-logs" && args.next().is_none() => true,
        Some(_) => anyhow::bail!("unknown_or_duplicate_argument"),
    };
    let home = DaemonHome::default_home()?.lock()?;
    Ok(Command::Start { home, file_logs })
}

fn run(command: Command) -> Result<AppExit> {
    match command {
        Command::Recall {
            directory,
            download,
        } => {
            Runtime::new()
                .context("recall_runtime_failed")?
                .block_on(recall::prepare_model(directory, download))
                .map_err(|reason| {
                    tracing::error!(?reason, "Recall model preparation failed");
                    anyhow::Error::msg("recall_model_preparation_failed")
                })?;
            println!("Verified Recall model and CPU inference");
        }
        Command::Start { home, .. } => return serve(home),
    }
    Ok(AppExit::Success)
}

fn serve(mut home: LockedDaemonHome) -> Result<AppExit> {
    let instance = home.initialize(random_secret::<32>)?;
    let runtime = Runtime::new().context("http_runtime_failed")?;
    let listener = runtime
        .block_on(TcpListener::bind(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            instance.config.listen_port,
        )))
        .context("http_bind_failed")?;
    let address = listener.local_addr().context("http_address_failed")?;
    let store = Store::open(&home.database()).context("database_open_failed")?;
    let runs = runtime
        .block_on(store.recover_scheduled())
        .context("scheduled_recovery_failed")?;
    let mcp = mcp::Registry::new(
        store.clone(),
        instance.config.mcp_read_tools,
        instance.config.mcp_oauth,
        address.port(),
    )?;
    let settings_token = token_digest(&instance.token);
    drop(instance.token);
    let model = recall_assets::location(&home);
    let recall = recall::Recall::start(runtime.handle(), model, store.clone());
    let scratch = tempfile::tempdir().context("scratch_directory_failed")?;
    let (turns, pending) = mpsc::unbounded_channel();
    let (conversations, commands) = mpsc::unbounded_channel();
    let mut app = agent::headless_app(
        pending,
        conversations.clone(),
        runtime.handle().clone(),
        scratch.path(),
        &store,
    );
    if instance.config.http_request_enabled {
        agent::http_request::register(&mut app);
    }
    app.insert_resource(recall.clone());
    recall::register(&mut app);
    mcp::register(&mut app, mcp.clone());
    web_search::register(&mut app, &store)?;
    let desktops = desktop_tools::Desktops::new(store.clone());
    match host_tools::CredentialFiles::prepare(
        &home,
        &instance.workspace,
        instance.config.host_tools_enabled,
    ) {
        Ok(Some(files)) => {
            app.insert_resource(files);
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "Private shell credential files are unavailable"),
    }
    let workspace = instance
        .config
        .host_tools_enabled
        .then_some(host_tools::WorkspaceRoot(instance.workspace));
    let watched_workspace = workspace.as_ref().map(|root| root.0.clone());
    host_tools::register(&mut app, workspace);
    agent::host_approval::install(&mut app, instance.id);
    desktop_tools::install(&mut app, desktops.clone());
    let mut router = api::router(
        store.clone(),
        conversations,
        settings_token,
        instance.id,
        recall.clone(),
        desktops.clone(),
    )
    .layer(axum::Extension(mcp.clone()));
    match env::var(DESKTOP_INGRESS_ENV) {
        Ok(token) if token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            router = router.layer(axum::Extension(token_digest(&token)));
        }
        Err(env::VarError::NotPresent) => {}
        _ => anyhow::bail!("{DESKTOP_INGRESS_ENV} must contain 64 hexadecimal digits"),
    }
    let wake = app.world().resource::<Wake>().clone();
    let subscriptions = runtime.spawn(mcp::resources::watch(mcp, turns.clone(), wake.clone()));
    let conversation_loop = runtime.spawn(api::run_conversations(
        store,
        turns,
        wake,
        commands,
        recall,
        desktops,
        api::ConversationStartup {
            workspace: watched_workspace,
            runs,
        },
    ));
    tracing::info!(port = address.port(), "Agent Daemon ready");
    let http = runtime.spawn(async move {
        if axum::serve(listener, router).await.is_err() {
            tracing::error!(
                error_code = "http_serve_failed",
                "Agent Daemon HTTP server failed"
            );
        }
    });
    println!("LISTENING http://{address}");
    let exit = app.run();
    http.abort();
    subscriptions.abort();
    conversation_loop.abort();
    tracing::info!(?exit, "Agent Daemon exit");
    Ok(exit)
}

fn token_digest(token: &str) -> digest::Digest {
    digest::digest(&digest::SHA256, token.as_bytes())
}

fn random_secret<const BYTES: usize>() -> io::Result<String> {
    let mut bytes = zeroize::Zeroizing::new([0; BYTES]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .map_err(|_| io::Error::other("system_random_unavailable"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes.as_ref()))
}

fn env_or(name: &str, default: &str) -> Result<String> {
    match env::var(name) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok(default.to_owned()),
        Err(env::VarError::NotUnicode(_)) => anyhow::bail!("{name} must be valid UTF-8"),
    }
}
