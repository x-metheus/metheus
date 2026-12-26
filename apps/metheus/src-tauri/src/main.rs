#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_daemon;
mod application_menu;
mod attachments;
mod connection;
mod connection_ipc;
mod daemon_proxy;
mod desktop_tools;
mod diagnostics;
mod http;
#[cfg(desktop)]
mod install_record;
mod logging;
mod mcp_oauth_callback;
mod notifications;
mod remote_images;
mod shell_error;
#[cfg(desktop)]
mod updates;

use agent_daemon::LocalDaemon;
#[cfg(test)]
use connection::{
    decode_connection, pairing_request, retry_login_startup_removal, save_connection,
    PairingDecision, PairingSource,
};
use connection::{
    pairing_link_required, read_connection, receive_link, service_origin, Connection,
    PairingRequest, ShellState,
};
use connection_ipc::{BootstrapState, ConnectionGeneration};
use daemon_proxy::{CurrentProxy, Proxy};
use metheus_credential_redaction::Scrubber;
use metheus_protocol::ShellProblem::*;
use shell_error::ShellError;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
#[cfg(target_os = "linux")]
use tauri_plugin_deep_link::DeepLinkExt as _;
use tauri_plugin_opener::OpenerExt;
use url::Url;
use zeroize::Zeroizing;

const RESTART_EXIT_CODE: i32 = 75;

#[tauri::command]
#[specta::specta]
fn open_browser<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    value: String,
) -> Result<(), ShellError> {
    let invalid = || ShellError::new(ShellBrowserUrlInvalid, "Invalid browser URL").field("value");
    let url = Url::parse(&value).map_err(|error| invalid().detail(error))?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    if url.query_pairs().any(|(key, _)| key == "access_token") {
        return Err(ShellError::new(
            ShellBrowserLinkAuthenticated,
            "Browser URL contains an access token",
        )
        .field("value"));
    }
    app.opener()
        .open_url(url.as_str(), None::<&str>)
        .map_err(|error| {
            let secrets = url
                .query_pairs()
                .map(|(_, value)| Zeroizing::new(value.into_owned()))
                .chain(
                    url.fragment()
                        .map(|fragment| Zeroizing::new(fragment.to_owned())),
                );
            let scrubber = Scrubber::for_lines(secrets, [value, url.to_string()]);
            ShellError::new(ShellBrowserOpenFailed, "Could not open the system browser")
                .redacted_detail(error, &scrubber)
        })
}

fn allows_app_navigation(url: &Url, dev: bool) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let origin = (url.scheme(), url.host_str(), url.port());
    matches!(
        origin,
        ("tauri", Some("localhost"), None) | ("http" | "https", Some("tauri.localhost"), None)
    ) || (dev && origin == ("http", Some("127.0.0.1"), Some(7322)))
}

fn restart_process(environment: &tauri::Env) -> ! {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::process::CommandExt;

        let error = match tauri::process::current_binary(environment) {
            Ok(binary) => {
                #[cfg(target_os = "linux")]
                let bundled = environment.appimage.is_some()
                    || tauri::utils::platform::bundle_type().is_some();
                #[cfg(target_os = "macos")]
                let bundled = binary
                    .parent()
                    .and_then(|directory| directory.file_name())
                    .is_some_and(|directory| directory == "MacOS");

                if bundled {
                    tauri::process::restart(environment);
                }
                // Replacing a plain executable in place preserves its process supervisor.
                std::process::Command::new(binary)
                    .args(environment.args_os.iter().skip(1))
                    .exec()
            }
            Err(error) => error,
        };
        tracing::error!(
            error_code = "restart_failed",
            kind = ?error.kind(),
            "Could not restart the desktop app"
        );
        std::process::exit(1);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    tauri::process::restart(environment)
}

fn startup_data_directory(config: &tauri::utils::config::Config) -> Option<std::path::PathBuf> {
    // Match the App's local data directory before the Tauri runtime is available.
    let directory_override = config
        .app
        .app_directories_override
        .as_ref()
        .and_then(|paths| {
            use tauri::utils::config::AppDirectoriesOverride;
            match paths {
                AppDirectoriesOverride::Root(path) => Some(path),
                AppDirectoriesOverride::Directories(paths) => paths.local_data.as_ref(),
            }
        });
    directory_override
        .cloned()
        .or_else(|| dirs::data_local_dir().map(|directory| directory.join(&config.identifier)))
}

#[cfg(desktop)]
fn run_daemon_only(context: &tauri::Context<tauri::Wry>) -> Result<(), ShellError> {
    let directory = startup_data_directory(context.config()).ok_or_else(|| {
        agent_daemon::lifecycle_failed("Desktop local data directory is unavailable")
    })?;
    let profile = directory.join(agent_daemon::PROFILE_DIRECTORY);
    if !agent_daemon::login_mode_enabled(&profile)? {
        return Ok(());
    }
    let Some(_launch) = install_record::try_lock_at_login(&directory, std::time::SystemTime::now())
        .map_err(agent_daemon::launch_failed)?
    else {
        return Ok(());
    };
    let Some(saved) = read_connection()?.and_then(|connection| connection.saved_local_instance())
    else {
        return Ok(());
    };
    let resources =
        tauri::utils::platform::resource_dir(context.package_info(), &tauri::Env::default()).ok();
    let daemon = LocalDaemon::for_desktop(profile, resources, Some(saved));
    tauri::async_runtime::block_on(daemon.start_at_login())
}

/// Links delivered before setup manages `ShellState`.
#[derive(Default)]
struct EarlyLinks(std::sync::Mutex<Vec<String>>);

/// Delivers links from macOS `Opened` and second instances; call it on the event-loop thread.
fn receive_event_links<R: tauri::Runtime>(app: &tauri::AppHandle<R>, links: Vec<String>) {
    // Both sources can precede Ready, which runs setup. Setup also runs on the event-loop
    // thread, so it cannot drain the buffer between the state check and the append.
    if app.try_state::<ShellState>().is_none() {
        app.state::<EarlyLinks>()
            .0
            .lock()
            .expect("early links lock poisoned")
            .extend(links);
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        for link in links {
            receive_link(&app, &link).await;
        }
    });
}

/// Focuses the main window for a bare second launch, or forwards its links.
#[cfg(desktop)]
fn receive_second_instance<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    arguments: Vec<String>,
    _cwd: String,
) {
    if arguments.len() == 1 {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
        return;
    }
    let handle = app.clone();
    // The callback can arrive on a background thread, even before setup runs.
    let _ = app.run_on_main_thread(move || {
        receive_event_links(&handle, arguments.into_iter().skip(1).collect());
    });
}

async fn receive_startup_links<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) {
    for argument in arguments {
        let Some(link) = argument.to_str() else {
            continue;
        };
        receive_link(app, link).await;
    }
    // Early event links arrived after the startup arguments, so deliver them last.
    let early = app.state::<EarlyLinks>();
    let links = std::mem::take(&mut *early.0.lock().expect("early links lock poisoned"));
    for link in links {
        receive_link(app, &link).await;
    }
}

#[cfg(desktop)]
fn dispatch_startup<T>(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
    context: T,
    daemon_only: impl FnOnce(T),
    desktop: impl FnOnce(T),
) {
    if arguments
        .into_iter()
        .any(|arg| arg == agent_daemon::DAEMON_ONLY_ARG)
    {
        daemon_only(context);
    } else {
        desktop(context);
    }
}

fn main() {
    metheus_logging::install_panic_hook();
    let context = tauri::generate_context!();
    #[cfg(windows)]
    let context = {
        let mut context = context;
        if let Some(directory) = std::env::var_os("METHEUS_SMOKE_DIR") {
            context.config_mut().app.app_directories_override = Some(
                tauri::utils::config::AppDirectoriesOverride::Root(directory.into()),
            );
        }
        context
    };
    let data_directory = startup_data_directory(context.config());
    let diagnostics = metheus_logging::Diagnostics::new(data_directory.as_deref());
    diagnostics.install_panic_hook(&context.package_info().version.to_string());
    let log_directory = logging::directory(&context.config().identifier);
    let close_log_file = logging::init(log_directory.as_deref(), &diagnostics);
    #[cfg(desktop)]
    dispatch_startup(
        std::env::args_os().skip(1),
        context,
        |context| {
            let result = run_daemon_only(&context);
            if let Err(error) = &result {
                tracing::error!(
                    error_code = "daemon_sign_in_start_failed",
                    ?error,
                    "Could not start the local Agent Daemon at sign-in"
                );
            }
            close_log_file();
            if result.is_err() {
                std::process::exit(1);
            }
        },
        move |context| run_desktop(context, close_log_file, diagnostics),
    );
    #[cfg(not(desktop))]
    run_desktop(context, close_log_file, diagnostics);
}

fn run_desktop(
    context: tauri::Context<tauri::Wry>,
    close_log_file: fn(),
    diagnostics: metheus_logging::Diagnostics,
) {
    tracing::info!(pid = std::process::id(), "startup");
    let loaded = read_connection();
    let error = loaded.as_ref().err().cloned();
    if error.is_some() {
        tracing::warn!(
            error_code = "connection_load_failed",
            "Could not load the saved Agent Daemon connection"
        );
    }
    let connection = loaded.ok().flatten();
    let saved_instance = connection
        .as_ref()
        .and_then(Connection::saved_local_instance);
    let builder = tauri::Builder::default().manage(EarlyLinks::default());
    #[cfg(target_os = "macos")]
    let builder = builder
        .enable_macos_default_menu(false)
        .on_menu_event(application_menu::route_menu_event);
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(receive_second_instance));
    // The Linux plugin emits `deep-link://new-url` during setup, before the main WebView
    // exists. There is no Rust listener, and Tauri delivers only to existing receivers.
    #[cfg(target_os = "linux")]
    let builder = builder.plugin(tauri_plugin_deep_link::init());
    #[cfg(desktop)]
    let builder = {
        let autostart = tauri_plugin_autostart::Builder::new().arg(agent_daemon::DAEMON_ONLY_ARG);
        #[cfg(dev)]
        let autostart = autostart.app_name("Metheus Development");
        builder
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(autostart.build())
    };
    let bindings = connection_ipc::bindings();
    let application = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .manage(diagnostics)
        .manage(desktop_tools::DesktopTools::default())
        .manage(mcp_oauth_callback::McpOauthCallbacks::default())
        .manage(CurrentProxy::new(Proxy::new(
            connection.clone(),
            ConnectionGeneration::INITIAL,
        )))
        .invoke_handler(bindings.invoke_handler())
        .setup(move |app| {
            bindings.mount_events(app);
            notifications::install(app.handle())?;
            app.manage(daemon_proxy::opened_files::OpenDirectory::start(
                &app.path().app_local_data_dir()?,
            ));
            app.manage(desktop_tools::credentials::CredentialFiles::start(
                app.path()
                    .app_local_data_dir()?
                    .join("credential-executions"),
            ));
            let daemon = LocalDaemon::for_desktop(
                app.path()
                    .app_local_data_dir()?
                    .join(agent_daemon::PROFILE_DIRECTORY),
                app.path().resource_dir().ok(),
                saved_instance.clone(),
            );
            let local = tauri::async_runtime::block_on(daemon.info());
            app.manage(daemon);
            #[cfg(desktop)]
            updates::initialize(app.handle());
            let revoked = if connection.is_none() {
                std::fs::read_to_string(app.path().app_config_dir()?.join("revoked-agent-daemon"))
                    .ok()
                    .and_then(|origin| service_origin(&origin).ok())
                    .map(|url| url.origin().ascii_serialization())
            } else {
                None
            };
            app.manage(ShellState::new(BootstrapState::initial(
                app.package_info().version.to_string(),
                connection.as_ref(),
                local,
                error,
                revoked,
            )));
            tauri::async_runtime::block_on(receive_startup_links(
                app.handle(),
                std::env::args_os().skip(1),
            ));
            if let Some(connection) = connection {
                app.state::<desktop_tools::DesktopTools>()
                    .start(app.handle().clone(), connection);
            }
            let window =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .title(app.package_info().name.as_str())
                    .inner_size(1200.0, 800.0)
                    .min_inner_size(480.0, 480.0)
                    .disable_drag_drop_handler()
                    .on_navigation(|url| allows_app_navigation(url, cfg!(dev)));
            // The WebView fills the title bar and the system window buttons float above it.
            // index.css reserves their space wherever this attribute is set.
            #[cfg(target_os = "macos")]
            let window = window
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true)
                .traffic_light_position(tauri::LogicalPosition::new(14.0, 28.0))
                .initialization_script("document.documentElement.dataset.titlebar = 'overlay';");
            window.build()?;
            #[cfg(target_os = "linux")]
            if let Err(error) = app.deep_link().register_all() {
                tracing::warn!(?error, "Could not register the metheus URL scheme");
            }
            Ok(())
        })
        .on_window_event(|_window, event| match event {
            tauri::WindowEvent::CloseRequested { api: _api, .. } => {
                tracing::info!("window-close-requested");
                #[cfg(desktop)]
                if _window
                    .try_state::<updates::AppUpdates>()
                    .is_some_and(|updates| updates.blocks_close())
                {
                    _api.prevent_close();
                }
            }
            tauri::WindowEvent::Destroyed => tracing::info!("window-destroyed"),
            _ => {}
        })
        .build(context);
    let application = match application {
        Ok(application) => application,
        Err(_) => {
            tracing::error!(
                error_code = "native_app_build_failed",
                "Could not start the desktop app"
            );
            std::process::exit(1);
        }
    };
    let handle = application.handle().clone();
    let mut environment = handle.env();
    // Rebuild argv at the process boundary so consumed pairing codes are never replayed.
    environment.args_os.truncate(1);
    let exit = application.run_return(|_app, event| match event {
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Opened { urls } => {
            receive_event_links(_app, urls.into_iter().map(String::from).collect());
        }
        tauri::RunEvent::ExitRequested {
            code, api: _api, ..
        } => {
            tracing::info!(?code, "exit-requested");
            #[cfg(desktop)]
            if _app
                .try_state::<updates::AppUpdates>()
                .is_some_and(|updates| !updates.request_exit(code))
            {
                _api.prevent_exit();
            }
        }
        tauri::RunEvent::Exit => tracing::info!("exit"),
        _ => {}
    });
    tracing::info!(code = exit, "event-loop-return");
    tauri::async_runtime::block_on(async {
        let shell = handle.state::<ShellState>();
        let _commit = shell.commit.lock().await;
        handle.state::<CurrentProxy>().get().retire();
        handle.state::<desktop_tools::DesktopTools>().stop().await;
        if let Err(error) = handle.state::<LocalDaemon>().shutdown_on_exit().await {
            tracing::warn!(?error, "Could not shut down the local Agent Daemon");
        }
    });
    if exit == RESTART_EXIT_CODE {
        close_log_file();
        restart_process(&environment);
    }
    std::process::exit(exit);
}

#[cfg(test)]
mod bootstrap_tests;

#[cfg(test)]
fn saved_https_connection(origin: &str, token: &str) -> Connection {
    let record = serde_json::json!({"baseUrl": origin, "token": token, "nativeCredential": "native-fixture"});
    decode_connection(&record.to_string()).expect("valid HTTPS pairing")
}

#[test]
fn remote_pairing_links_and_saved_connections_require_tls_for_public_ips() {
    for (origin, allowed) in [
        ("http://192.168.1.2:8766", true),
        ("http://daemon.lan:8766", true),
        ("http://[fd00::1]", true),
        ("http://100.96.0.9", true),
        ("https://8.8.8.8", true),
        ("http://8.8.8.8", false),
        ("http://[::ffff:8.8.8.8]", false),
        ("http://[2606:4700:4700::1111]", false),
        ("http://0.0.0.0", false),
        ("http://user@daemon.lan", false),
        ("http://daemon.lan/path", false),
    ] {
        let link = format!("metheus://pair?service={origin}&code=fixture");
        assert_eq!(pairing_request(&link).is_some(), allowed, "{origin}");
        let mut saved = serde_json::json!({"baseUrl": origin, "token": "fixture"});
        if origin.starts_with("https://") {
            saved["nativeCredential"] = "native-fixture".into();
        }
        assert_eq!(
            decode_connection(&saved.to_string()).is_ok(),
            allowed,
            "{origin}"
        );
    }
}

#[test]
fn saved_local_pairing_requires_a_daemon_identity() {
    let unverified = r#"{"baseUrl":"http://127.0.0.1:8765","token":"fixture-token"}"#;
    assert!(decode_connection(unverified)
        .unwrap()
        .saved_local_instance()
        .is_none());
    let verified = r#"{"baseUrl":"http://127.0.0.1:8765","token":"fixture-token","localInstanceId":"36a5fcd7-34b8-41f5-9487-82aff9ad6469"}"#;
    assert!(decode_connection(verified)
        .unwrap()
        .saved_local_instance()
        .is_some());
    let other_loopback = verified.replace("127.0.0.1", "127.0.0.2");
    assert!(decode_connection(&other_loopback).is_err());
    let https = r#"{"baseUrl":"https://daemon.example","token":"fixture-token","nativeCredential":"native-fixture","localInstanceId":"36a5fcd7-34b8-41f5-9487-82aff9ad6469"}"#;
    assert!(decode_connection(https).is_err());
    assert!(decode_connection("{invalid").is_err());
}

#[test]
fn native_credential_round_trips_in_keychain_storage() {
    for invalid in [
        r#"{"baseUrl":"https://daemon.example","token":"fixture-token"}"#,
        r#"{"baseUrl":"https://daemon.example","token":"fixture-token","nativeCredential":""}"#,
        r#"{"baseUrl":"http://daemon.lan","token":"fixture-token","nativeCredential":"native-fixture"}"#,
    ] {
        assert!(decode_connection(invalid).is_err());
    }
    let paired = saved_https_connection("https://daemon.example", "fixture-token");
    let stored = serde_json::to_string(&paired).unwrap();
    let restored = decode_connection(&stored).unwrap();
    assert_eq!(
        restored.native_credential.as_deref(),
        Some("native-fixture")
    );
    assert_eq!(restored.token, paired.token);
}

#[test]
fn pairing_links_require_the_metheus_scheme() {
    let query = "pair?service=https%3A%2F%2Fdaemon.example&code=fixture-code";
    let request = pairing_request(&format!("metheus://{query}")).expect("valid pairing link");
    assert_eq!(request.service_url, "https://daemon.example");
    assert_eq!(request.code.as_str(), "fixture-code");
    assert!(pairing_request(&format!("omarchy-bot://{query}")).is_none());
    assert!(pairing_request(
        "metheus://pair?service=http%3A%2F%2F127.0.0.1%3A8765&code=fixture-code"
    )
    .is_some());
    assert!(pairing_request(
        "metheus://pair?service=http%3A%2F%2Fdaemon.example&code=fixture-code"
    )
    .is_some());
}

#[cfg(desktop)]
#[test]
fn daemon_only_start_dispatches_without_entering_interactive_setup() {
    let daemon_started = std::cell::Cell::new(false);
    dispatch_startup(
        [std::ffi::OsString::from("--start-daemon-only")],
        (),
        |()| daemon_started.set(true),
        |()| panic!("interactive setup would initialize app updates"),
    );
    assert!(daemon_started.get());
}

#[test]
fn navigation_allows_only_app_origins_and_the_exact_vite_origin_in_dev() {
    for allowed in [
        "tauri://localhost/index.html",
        "http://tauri.localhost/index.html",
        "https://tauri.localhost/index.html",
    ] {
        let url = Url::parse(allowed).expect("app origin");
        assert!(allows_app_navigation(&url, true), "{allowed}");
        assert!(allows_app_navigation(&url, false), "{allowed}");
    }
    let dev = Url::parse("http://127.0.0.1:7322/").expect("dev origin");
    assert!(allows_app_navigation(&dev, true));
    assert!(!allows_app_navigation(&dev, false));
    for foreign in [
        "http://127.0.0.1:8765/",
        "https://127.0.0.1:7322",
        "http://127.0.0.1",
        "http://user@127.0.0.1:7322",
        "https://tauri.localhost:7322",
        "https://example.test",
    ] {
        let url = Url::parse(foreign).expect("foreign origin");
        assert!(!allows_app_navigation(&url, true), "{foreign}");
        assert!(!allows_app_navigation(&url, false), "{foreign}");
    }
}
