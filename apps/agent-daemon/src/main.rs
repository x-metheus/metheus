mod api;
#[cfg(test)]
mod bindings_tests;
mod managed_session;
mod updates;

use std::env;
use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use metheus_agent::runtime::{self, RuntimeConfig};
#[cfg(test)]
use metheus_daemon_core::cards;
use metheus_daemon_core::{
    approvals, attachments, config, conversation_writer, credential_requests, desktop_tools,
    host_tools, instance, logging, mcp, network, recall, recall_assets, runtime_port, settings,
    shutdown, store,
};
use metheus_daemon_instance::{DaemonHome, LockedDaemonHome};
use ring::digest;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::config::DESKTOP_INGRESS_ENV;
use crate::instance::Instance;
use crate::runtime_port::ExitOutcome;
use crate::shutdown::Drain;
use crate::store::{Store, schema, vault::KeySource};

/// Build version shared by the daemon's diagnostics and release tooling.
const BUILD_VERSION: &str = match option_env!("METHEUS_DAEMON_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args_os().collect();
    if let [_, argument] = arguments.as_slice()
        && argument == "--version"
    {
        println!("{BUILD_VERSION}");
        return ExitCode::SUCCESS;
    }

    let launch = Launch {
        executable: env::current_exe().ok(),
        arguments,
    };
    metheus_logging::install_panic_hook();
    let command = command(&launch.arguments);
    let diagnostics = match &command {
        Ok(Command::Start { home, .. }) => metheus_logging::Diagnostics::new(Some(home.path())),
        _ => metheus_logging::Diagnostics::default(),
    };
    diagnostics.install_panic_hook(BUILD_VERSION);
    let log_directory = match &command {
        Ok(Command::Start {
            home,
            file_logs: true,
        }) => Some(home.log_dir()),
        _ => None,
    };
    logging::init(log_directory, &diagnostics);
    tracing::info!(pid = std::process::id(), "Agent Daemon startup");
    match command.and_then(|command| run(command, diagnostics, &launch)) {
        Ok(exit) => exit,
        Err(error) => {
            logging::startup_failure(&error);
            ExitCode::FAILURE
        }
    }
}

/// Executable path and arguments captured before opening the Daemon Home.
struct Launch {
    executable: Option<PathBuf>,
    arguments: Vec<OsString>,
}

impl Launch {
    #[cfg(unix)]
    fn exec(&self) -> Result<ExitCode> {
        use std::os::unix::process::CommandExt;

        let executable = self
            .executable
            .as_deref()
            .context("missing captured executable path")?;
        let (arg0, args) = self
            .arguments
            .split_first()
            .context("missing captured argv[0]")?;
        let error = std::process::Command::new(executable)
            .arg0(arg0)
            .args(args)
            .exec();
        Err(error).with_context(|| format!("exec {}", executable.display()))
    }

    #[cfg(not(unix))]
    fn exec(&self) -> Result<ExitCode> {
        anyhow::bail!("exec is unavailable on this platform")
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
    #[cfg(any(target_os = "macos", windows))]
    ExportVaultKey {
        home: LockedDaemonHome,
        destination: PathBuf,
    },
}

fn command(arguments: &[OsString]) -> Result<Command> {
    let mut args = arguments.iter().skip(1).peekable();
    #[cfg(any(target_os = "macos", windows))]
    if args
        .peek()
        .is_some_and(|argument| *argument == "export-vault-key")
    {
        args.next();
        let destination = PathBuf::from(args.next().context("missing_vault_export_destination")?);
        anyhow::ensure!(args.next().is_none(), "unexpected_vault_export_argument");
        let home = DaemonHome::default_home()?.lock()?;
        return Ok(Command::ExportVaultKey { home, destination });
    }
    if let Some(option @ ("--prepare-recall-model" | "--verify-recall-model")) =
        args.peek().and_then(|value| value.to_str())
    {
        let download = option == "--prepare-recall-model";
        args.next();
        let directory = PathBuf::from(args.next().context("missing_recall_model_directory")?);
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

fn run(
    command: Command,
    diagnostics: metheus_logging::Diagnostics,
    launch: &Launch,
) -> Result<ExitCode> {
    match command {
        Command::Recall {
            directory,
            download,
        } => {
            Runtime::new()
                .context("recall_runtime_failed")?
                .block_on(recall::prepare_model(directory, download))
                .map_err(|reason| {
                    tracing::error!(
                        error_code = "recall_model_preparation_failed",
                        ?reason,
                        "Recall model preparation failed"
                    );
                    anyhow::Error::msg("recall_model_preparation_failed")
                })?;
            println!("Verified Recall model and CPU inference");
        }
        #[cfg(any(target_os = "macos", windows))]
        Command::ExportVaultKey { home, destination } => {
            store::vault::export_native_key(&home, &destination)?;
        }
        Command::Start { home, .. } => return serve(home, diagnostics, launch),
    }
    Ok(ExitCode::SUCCESS)
}

fn serve(
    mut home: LockedDaemonHome,
    diagnostics: metheus_logging::Diagnostics,
    launch: &Launch,
) -> Result<ExitCode> {
    let started_at = Instant::now();
    let instance = Instance::initialize(&mut home)?;
    let key_source = KeySource::select(home.path(), instance.config.vault_key_file.as_deref());
    let home = Arc::new(home);
    let connection = schema::open_with_key(&instance.database, &key_source)?;
    let runtime = Runtime::new().context("http_runtime_failed")?;
    let listener = runtime
        .block_on(TcpListener::bind(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            instance.config.listen_port,
        )))
        .context("http_bind_failed")?;
    let address = listener.local_addr().context("http_address_failed")?;
    let store =
        Store::recover_on_startup(connection, key_source).map_err(schema::OpenError::OpenFailed)?;
    let executor = env::var_os("METHEUS_BOT_SCREEN_EXECUTOR").map(|path| {
        let _runtime = runtime.enter();
        metheus_daemon_core::bot_computer::Executor::start(
            &PathBuf::from(path),
            home.path(),
            &instance.workspace,
        )
    });
    let computer = metheus_daemon_core::bot_computer::BotComputer::new(
        executor.as_ref(),
        &store,
        runtime.handle(),
    );
    let runs = runtime
        .block_on(store.recover_scheduled())
        .context("scheduled_recovery_failed")?;
    let managed_token = managed_session::shutdown_token()?;
    let (updates, checker) = updates::Updates::prepare(updates::Startup::release(
        &instance.config,
        launch,
        managed_token.as_ref().map(|token| token.as_str()),
    ));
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
    let (conversations, commands) = conversation_writer::channel();
    let desktops = desktop_tools::TargetDevices::new(store.clone());
    let credential_files = match host_tools::CredentialFiles::prepare(
        &home,
        &instance.workspace,
        instance.config.host_tools_enabled,
    ) {
        Ok(files) => files,
        Err(error) => {
            tracing::warn!(%error, "Private shell credential files are unavailable");
            None
        }
    };
    let workspace = instance
        .config
        .host_tools_enabled
        .then_some(instance.workspace);
    let agent = runtime::build_with_computer(
        RuntimeConfig {
            store: &store,
            scratch: scratch.path(),
            tokio: runtime.handle().clone(),
            conversations: conversations.clone(),
            http_request_enabled: instance.config.http_request_enabled,
            recall: recall.clone(),
            mcp: mcp.clone(),
            workspace: workspace.clone(),
            credential_files,
            instance_id: instance.id,
            desktops: desktops.clone(),
        },
        computer.clone(),
    )?;
    let mut router = api::router(
        store.clone(),
        conversations.clone(),
        settings_token,
        instance.id,
        recall.clone(),
        desktops.clone(),
        api::StatusSources {
            computer,
            diagnostics: api::DiagnosticsSource {
                started_at,
                diagnostics,
            },
            updates,
        },
    )
    .layer(axum::Extension(mcp.clone()));
    match env::var(DESKTOP_INGRESS_ENV) {
        Ok(token) if token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            router = router.layer(axum::Extension(token_digest(&token)));
        }
        Err(env::VarError::NotPresent) => {}
        _ => anyhow::bail!("{DESKTOP_INGRESS_ENV} must contain 64 hexadecimal digits"),
    }
    let shutdown = store.shutdown().clone();
    let managed_session = if let Some(token) = managed_token {
        let session =
            managed_session::ManagedSession::publish(&home, instance.id, &token, address)?;
        router = router.merge(api::shutdown::managed_routes(
            shutdown.clone(),
            token_digest(&token),
            session.as_ref().map(|session| session.identity),
        ));
        session
    } else {
        None
    };
    let subscriptions = runtime.spawn(mcp::resources::watch(mcp, agent.submit.clone()));
    let conversation_loop = runtime.spawn(conversation_writer::run(
        store.clone(),
        agent.submit,
        agent.planner,
        commands,
        recall,
        conversation_writer::ConversationStartup { workspace, runs },
    ));
    let updates =
        checker.map(|checker| runtime.spawn(checker.run(home.clone(), started_at.into())));
    tracing::info!(port = address.port(), "Agent Daemon ready");
    let (close_http, http_closed) = oneshot::channel();
    let http = runtime.spawn(async move {
        let server = axum::serve(listener, router).with_graceful_shutdown(async {
            let _ = http_closed.await;
        });
        if server.await.is_err() {
            tracing::error!(
                error_code = "http_serve_failed",
                "Agent Daemon HTTP server failed"
            );
        }
    });
    let http_abort = http.abort_handle();
    let writer_abort = conversation_loop.abort_handle();
    let drain = runtime.spawn(shutdown.clone().drain(
        Drain {
            runtime: agent.shutdown,
            subscriptions: subscriptions.abort_handle(),
            conversations,
            writer: conversation_loop,
            store,
        },
        async move {
            let _ = close_http.send(());
            let _ = http.await;
        },
    ));
    println!("LISTENING http://{address}");
    let exit = (agent.run)();
    if let Some(executor) = executor {
        runtime.block_on(executor.shutdown());
    }
    drain.abort();
    http_abort.abort();
    subscriptions.abort();
    writer_abort.abort();
    if let Some(updates) = updates {
        updates.abort();
    }
    if let Some(session) = managed_session {
        session.cleanup();
    }
    tracing::info!(?exit, "Agent Daemon exit");
    if shutdown.requested() {
        // Tokio otherwise waits indefinitely for a blocking task after the drain deadline.
        runtime.shutdown_background();
    }
    match exit {
        ExitOutcome::Exit(code) => Ok(code),
        ExitOutcome::Restart => {
            drop(scratch);
            launch.exec().or_else(|error| {
                logging::failure(
                    "update_exec_failed",
                    "Could not restart the Agent Daemon after installing an update",
                    &error,
                );
                Ok(ExitCode::FAILURE)
            })
        }
    }
}

fn token_digest(token: &str) -> digest::Digest {
    digest::digest(&digest::SHA256, token.as_bytes())
}
