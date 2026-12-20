mod api;
#[cfg(test)]
mod bindings_tests;
mod managed_session;
mod remote;
mod startup;
mod updates;

use std::env;
use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use futures::FutureExt;
use metheus_agent::runtime::{self, RuntimeConfig};
#[cfg(test)]
use metheus_daemon_core::cards;
use metheus_daemon_core::{
    approvals, attachments, config, conversation_writer, credential_requests, desktop_tools,
    embedder, host_tools, instance, logging, mcp, network, recall, recall_assets, runtime_port,
    settings, shutdown, store,
};
use metheus_daemon_instance::{DaemonHome, LockedDaemonHome};
use ring::digest;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::sync::watch;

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
    if let [_, argument] = arguments.as_slice() {
        if argument == "--version" {
            println!("{BUILD_VERSION}");
            return ExitCode::SUCCESS;
        }
        if argument == "--notices" {
            print!("{}", include_str!(concat!(env!("OUT_DIR"), "/notices.txt")));
            return ExitCode::SUCCESS;
        }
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
        Ok(Command::Start { home, options }) if options.file_logs => Some(home.log_dir()),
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
        options: startup::Options,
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
    let options = startup::Options::parse(args)?;
    let home = DaemonHome::default_home()?.lock()?;
    Ok(Command::Start { home, options })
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
        Command::Start { home, options } => {
            let backups = [
                instance::database_backup_path(home.path()),
                instance::knowledge_backup_path(home.path()),
            ];
            return serve(home, options, diagnostics, launch).inspect_err(|_| {
                for backup in backups.iter().filter(|path| path.is_file()) {
                    tracing::error!(
                        error_code = "database_backup_retained",
                        backup_path = %backup.display(),
                        "Database upgrade backup retained"
                    );
                }
            });
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn serve(
    mut home: LockedDaemonHome,
    mut options: startup::Options,
    diagnostics: metheus_logging::Diagnostics,
    launch: &Launch,
) -> Result<ExitCode> {
    let started_at = Instant::now();
    let remote = options.remote.take();
    let screen_executor = options.screen_executor.take();
    let config = options.apply(home.read_config()?);
    let instance = Instance::initialize_with_config(&mut home, config)?;
    let key_source = KeySource::select(home.path(), instance.config.vault_key_file.as_deref());
    let home = Arc::new(home);
    let connection = schema::open(&instance.database)?;
    let knowledge = schema::open_knowledge(&instance.knowledge_database)?;
    let runtime = Runtime::new().context("http_runtime_failed")?;
    let listener = runtime
        .block_on(TcpListener::bind(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            instance.config.listen_port,
        )))
        .context("http_bind_failed")?;
    let address = listener.local_addr().context("http_address_failed")?;
    let remote = remote
        .map(|config| runtime.block_on(remote::Listener::bind(config)))
        .transpose()?;
    let mut store = Store::recover_on_startup(connection, knowledge, key_source)
        .map_err(schema::OpenError::OpenFailed)?;
    if let Ok(bytes) = std::env::var("METHEUS_LIBRARY_QUOTA_BYTES") {
        store = store.with_library_quota(bytes.parse().context("invalid Library quota")?);
    }
    runtime
        .block_on(store.recover_library_deletions(&home))
        .map_err(schema::OpenError::OpenFailed)?;
    runtime
        .block_on(
            store.bind_library_workspace(
                instance
                    .config
                    .host_tools_enabled
                    .then(|| instance.workspace.clone()),
            ),
        )
        .map_err(schema::OpenError::OpenFailed)?;
    runtime
        .block_on(store.recover_library_jobs())
        .map_err(schema::OpenError::OpenFailed)?;
    runtime
        .block_on(store.recover_uploads())
        .map_err(schema::OpenError::OpenFailed)?;
    let executor = screen_executor.as_deref().map(|path| {
        let _runtime = runtime.enter();
        use metheus_daemon_core::bot_computer::{Executor, ExecutorSettings};
        Executor::start_with_settings(
            path,
            home.path(),
            &instance.workspace,
            ExecutorSettings {
                idle_seconds: std::env::var_os("METHEUS_BOT_SCREEN_IDLE_SECONDS"),
            },
        )
    });
    let profiles = runtime.block_on(metheus_daemon_core::bot_computer::Profiles::recover(
        &store,
        home.directory()
            .try_clone()
            .context("daemon_home_unavailable")?,
        executor.as_ref(),
    ));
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
    let embedder = embedder::Embedder::start(runtime.handle(), model);
    let recall = recall::Recall::with_embedder(runtime.handle(), embedder, store.clone());
    let store = store.with_library_embeddings(recall.embedder().clone());
    let library = store.clone();
    let shared = recall.embedder().clone();
    runtime.spawn(async move {
        if shared.wait_ready().await && library.run_library_embeddings().await.is_err() {
            tracing::warn!(
                code = "library_index_failed",
                "Library embedding worker stopped"
            );
        }
    });
    let scratch = tempfile::tempdir().context("scratch_directory_failed")?;
    let (conversations, commands) = conversation_writer::channel();
    let account = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into());
    let accessible_scope = std::env::current_dir()
        .map(|path| format!("daemon account filesystem, cwd {}", path.display()))
        .unwrap_or_else(|_| "daemon account filesystem".into());
    runtime
        .block_on(store.update_device_disclosure(
            instance.id,
            Some(account.clone()),
            Some(accessible_scope.clone()),
        ))
        .context("local_target_device_disclosure_failed")?;
    let desktops = desktop_tools::TargetDevices::with_local_device(
        store.clone(),
        instance.id,
        "This computer",
        account,
        accessible_scope,
    );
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
    let api = api::Api::new(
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
    );
    let shutdown = store.shutdown().clone();
    #[cfg(unix)]
    listen_for_shutdown(&runtime, shutdown.clone()).context("shutdown_signal_failed")?;
    let managed_session = managed_token
        .as_ref()
        .map(|token| managed_session::ManagedSession::publish(&home, instance.id, token, address))
        .transpose()?
        .flatten();
    let managed = managed_token.map(|token| api::shutdown::Managed {
        token: token_digest(&token),
        session: managed_session.as_ref().map(|session| session.identity),
    });
    let router = api
        .router(api::Audience::Local, managed)
        .layer(axum::Extension(mcp.clone()));
    let (close_http, mut http_closed) = watch::channel(());
    let remote = remote.map(|listener| {
        let router = api
            .router(api::Audience::Remote, None)
            .layer(axum::Extension(mcp.clone()));
        runtime.spawn(listener.serve(router, http_closed.clone()))
    });
    let subscriptions = runtime.spawn(mcp::resources::watch(mcp, agent.submit.clone()));
    let conversation_loop = runtime.spawn(conversation_writer::run(
        store.clone(),
        agent.submit,
        agent.planner,
        commands,
        recall,
        conversation_writer::ConversationStartup {
            workspace,
            runs,
            profiles: Some(profiles),
        },
    ));
    let updates =
        checker.map(|checker| runtime.spawn(checker.run(home.clone(), started_at.into())));
    let mut server = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = http_closed.changed().await;
        })
        .into_future();
    // Drive Axum into its accept loop before announcing readiness or removing
    // the snapshot. Spawning alone doesn't guarantee the task has run.
    {
        let _runtime = runtime.enter();
        anyhow::ensure!((&mut server).now_or_never().is_none(), "http_serve_failed");
    }
    let http = runtime.spawn(async move {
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
            drop(close_http);
            // HTTP and the screen executor share the original shutdown deadline.
            tokio::join!(
                async {
                    let _ = http.await;
                    if let Some(remote) = remote {
                        let _ = remote.await;
                    }
                },
                async {
                    if let Some(executor) = executor {
                        executor.shutdown().await;
                    }
                }
            );
        },
    ));
    schema::discard_upgrade_backup(home.directory(), home.path());
    tracing::info!(port = address.port(), "Agent Daemon ready");
    println!("LISTENING http://{address}");
    let exit = (agent.run)();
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

#[cfg(unix)]
fn listen_for_shutdown(runtime: &Runtime, shutdown: shutdown::Shutdown) -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    // Register synchronously so a signal immediately after LISTENING cannot bypass the drain.
    let _guard = runtime.enter();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    runtime.spawn(async move {
        tokio::select! {
            _ = terminate.recv() => shutdown.request(),
            _ = interrupt.recv() => shutdown.request(),
            () = shutdown.wait_for_request() => {}
        }
    });
    Ok(())
}

fn token_digest(token: &str) -> digest::Digest {
    digest::digest(&digest::SHA256, token.as_bytes())
}
