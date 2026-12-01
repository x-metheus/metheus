mod agent;
mod api;
mod approvals;
mod attachments;
mod desktop_tools;
mod duties;
mod file_changes;
mod host_tools;
mod logging;
mod mcp;
mod precheck;
mod recall;
mod recall_assets;
mod settings;
mod store;
mod user_memory;
mod web_search;
mod workspace_path;

use std::env;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;

use anyhow::{Context, Result};
use metheus_daemon_instance::{Root, token_digest};
use rig_harness::AppExit;
use rig_harness::prelude::Wake;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::store::Store;

fn main() -> AppExit {
    let command = command();
    let log_directory = match &command {
        Ok(Command::Start {
            root,
            file_logs: true,
        }) => Some(root.log_dir()),
        _ => None,
    };
    logging::init(log_directory);
    tracing::info!(pid = std::process::id(), "Agent Daemon startup");
    match command.and_then(run) {
        Ok(exit) => exit,
        Err(error) => {
            let error_code = error
                .downcast_ref::<&str>()
                .copied()
                .unwrap_or("startup_failed");
            logging::failure(error_code, "Agent Daemon startup failed", &error);
            AppExit::error()
        }
    }
}

enum Command {
    Init(Root),
    Start { root: Root, file_logs: bool },
    Recall { directory: PathBuf, download: bool },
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
    let mut explicit = None;
    let mut init = false;
    let mut file_logs = false;
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--instance-root") if explicit.is_none() => {
                explicit = Some(PathBuf::from(args.next().context("missing_instance_root")?));
            }
            Some("--init") if !init => init = true,
            Some("--file-logs") if !file_logs => file_logs = true,
            _ => anyhow::bail!("unknown_or_duplicate_argument"),
        }
    }
    let root = Root::resolve(explicit.as_deref())?;
    if init {
        anyhow::ensure!(!file_logs, "file_logs_require_daemon_start");
        Ok(Command::Init(root))
    } else {
        Ok(Command::Start { root, file_logs })
    }
}

fn run(command: Command) -> Result<AppExit> {
    match command {
        Command::Init(root) => root.initialize(Store::initialize)?,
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
        Command::Start { root, .. } => return serve(root),
    }
    Ok(AppExit::Success)
}

fn serve(root: Root) -> Result<AppExit> {
    let (_lock, instance) = root.start()?;
    let runtime = Runtime::new().context("http_runtime_failed")?;
    let listener = runtime
        .block_on(TcpListener::bind(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            instance.config.listen_port,
        )))
        .context("http_bind_failed")?;
    let address = listener.local_addr().context("http_address_failed")?;
    let store =
        Store::open(&root.database(), &instance.master_key).context("database_open_failed")?;
    drop(instance.master_key);
    let mcp = mcp::Registry::new(
        store.clone(),
        instance.config.mcp_read_tools,
        instance.config.mcp_oauth,
        address.port(),
    )?;
    let settings_token = token_digest(&instance.token);
    drop(instance.token);
    let model = recall_assets::location(&root);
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
    app.insert_resource(recall.clone());
    recall::register(&mut app);
    mcp::register(&mut app, mcp.clone());
    web_search::register(&mut app, &root, instance.config.web_search, &store)?;
    let desktops = desktop_tools::Desktops::new(store.clone());
    let workspace = instance
        .config
        .host_tools_enabled
        .then_some(host_tools::WorkspaceRoot(instance.workspace));
    let watched_workspace = workspace.as_ref().map(|root| root.0.clone());
    host_tools::register(&mut app, workspace);
    agent::host_approval::install(&mut app, instance.id);
    desktop_tools::install(&mut app, desktops.clone());
    let router = api::router(
        store.clone(),
        conversations,
        settings_token,
        instance.id,
        address.port(),
        recall.clone(),
        desktops.clone(),
    )
    .layer(axum::Extension(mcp.clone()));
    let wake = app.world().resource::<Wake>().clone();
    let subscriptions = runtime.spawn(mcp::resources::watch(mcp, turns.clone(), wake.clone()));
    let conversation_loop = runtime.spawn(api::run_conversations(
        store,
        turns,
        wake,
        commands,
        recall,
        desktops,
        watched_workspace,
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

fn env_or(name: &str, default: &str) -> Result<String> {
    match env::var(name) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok(default.to_owned()),
        Err(env::VarError::NotUnicode(_)) => anyhow::bail!("{name} must be valid UTF-8"),
    }
}
