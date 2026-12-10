mod activity_problems;
mod agent;
mod api;
mod approvals;
mod attachments;
mod cards;
mod conversation_writer;
mod credential_attachments;
mod credential_requests;
mod desktop_tools;
mod duties;
mod ephemeral_credentials;
mod file_changes;
mod host_tools;
mod logging;
mod managed_session;
mod mcp;
mod network;
mod precheck;
mod recall;
mod recall_assets;
mod settings;
mod shutdown;
mod store;
mod updates;
mod user_memory;
mod web_search;
mod workspace_path;

use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use std::{env, io};

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use metheus_daemon_instance::{DaemonHome, LockedDaemonHome};
use rig_harness::AppExit;
use rig_harness::prelude::Wake;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};

use crate::shutdown::Drain;
use crate::store::{Store, schema, vault::KeySource};

/// Build version shared by the daemon's diagnostics and release tooling.
const BUILD_VERSION: &str = match option_env!("METHEUS_DAEMON_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
const DESKTOP_INGRESS_ENV: &str = "METHEUS_DESKTOP_HTTPS_INGRESS_TOKEN";

fn main() -> AppExit {
    let arguments: Vec<_> = env::args_os().collect();
    if let [_, argument] = arguments.as_slice()
        && argument == "--version"
    {
        println!("{BUILD_VERSION}");
        return AppExit::Success;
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
            AppExit::error()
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
    fn exec(&self) -> Result<AppExit> {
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
    fn exec(&self) -> Result<AppExit> {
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
) -> Result<AppExit> {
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
    Ok(AppExit::Success)
}

fn serve(
    mut home: LockedDaemonHome,
    diagnostics: metheus_logging::Diagnostics,
    launch: &Launch,
) -> Result<AppExit> {
    let started_at = Instant::now();
    let instance = home.initialize(random_secret::<32>)?;
    let key_source = KeySource::select(home.path(), instance.config.vault_key_file.as_deref());
    let home = Arc::new(home);
    let connection = schema::open_with_key(&home.database(), &key_source)?;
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
    let (turns, pending) = mpsc::unbounded_channel();
    let (conversations, commands) = conversation_writer::channel();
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
        conversations.clone(),
        settings_token,
        instance.id,
        recall.clone(),
        desktops.clone(),
        api::StatusSources {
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
    app.insert_resource(shutdown.clone());
    let managed_session = if let Some(token) = managed_token {
        let session =
            managed_session::ManagedSession::publish(&home, instance.id, &token, address)?;
        router = router.merge(shutdown.managed_routes(
            token_digest(&token),
            session.as_ref().map(|session| session.identity),
        ));
        session
    } else {
        None
    };
    let wake = app.world().resource::<Wake>().clone();
    let subscriptions = runtime.spawn(mcp::resources::watch(mcp, turns.clone(), wake.clone()));
    let conversation_loop = runtime.spawn(conversation_writer::run(
        store.clone(),
        turns,
        wake.clone(),
        commands,
        recall,
        conversation_writer::ConversationStartup {
            workspace: watched_workspace,
            runs,
        },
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
    let drain = runtime.spawn(shutdown.clone().drain(Drain {
        wake,
        subscriptions: subscriptions.abort_handle(),
        conversations,
        writer: conversation_loop,
        store,
        close_http,
        http,
    }));
    println!("LISTENING http://{address}");
    let exit = app.run();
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
    if shutdown.exit_ready() && shutdown.restart_requested() {
        drop(scratch);
        return launch.exec().or_else(|error| {
            logging::failure(
                "update_exec_failed",
                "Could not restart the Agent Daemon after installing an update",
                &error,
            );
            Ok(AppExit::error())
        });
    }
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
