use std::{collections::BTreeSet, env, fs, path::Path};

use serde_json::{json, Value};
use specta_typescript::Typescript;
use tauri::ipc::CallbackFn;
use tauri::test::{
    get_ipc_response, mock_builder, mock_context, noop_assets, MockRuntime, INVOKE_KEY,
};
use tauri::webview::InvokeRequest;
use tauri::{App, WebviewWindow, WebviewWindowBuilder};

use crate::{connection_ipc, decode_connection, BootstrapState, PairingDecision, ShellState};

#[test]
fn bootstrap_returns_only_public_connection_metadata() {
    let saved = decode_connection(
        r#"{"baseUrl":"HTTPS://DAEMON.EXAMPLE:443/","token":"device-bearer","nativeCredential":"native-bearer"}"#,
    )
    .expect("valid saved connection");
    let local = connection_ipc::LocalDaemonInfo {
        base_url: "http://127.0.0.1:8765".into(),
        problem: None,
        mode: Some(crate::agent_daemon::LocalLifecycleMode::Background),
        paired: false,
        managed: false,
    };
    let state =
        connection_ipc::BootstrapState::initial("1.2.3".into(), Some(&saved), local, None, None);

    let payload = invoke_bootstrap(state, "main").expect("bootstrap from the main WebView");
    assert_eq!(
        payload,
        json!({
            "appVersion": "1.2.3",
            "paired": true,
            "baseUrl": "https://daemon.example",
            "connectionGeneration": "0",
            "localDaemon": {"baseUrl": "http://127.0.0.1:8765", "mode": "background", "paired": false, "managed": false},
            "protocol": {
                "version": metheus_protocol::PROTOCOL_VERSION,
                "minDaemonVersion": metheus_protocol::MIN_DAEMON_PROTOCOL_VERSION,
            },
            "problem": null,
            "revokedOrigin": null,
            "preferredLanguages": sys_locale::get_locales().collect::<Vec<_>>(),
            "macos": cfg!(target_os = "macos"),
        })
    );
}

#[test]
fn bootstrap_rejects_other_webviews_with_a_coded_error() {
    let state = connection_ipc::BootstrapState::initial(
        "1.2.3".into(),
        None,
        connection_ipc::LocalDaemonInfo {
            base_url: "http://127.0.0.1:8765".into(),
            problem: None,
            mode: Some(crate::agent_daemon::LocalLifecycleMode::Background),
            paired: false,
            managed: false,
        },
        None,
        None,
    );
    let error = invoke_bootstrap(state, "secondary").expect_err("secondary WebView access");
    assert_eq!(error["code"], "shell_command_failed");
}

#[test]
fn bootstrap_returns_the_replacement_generation_after_same_origin_pairing() {
    let saved = decode_connection(r#"{"baseUrl":"https://daemon.example","token":"first"}"#)
        .expect("valid first connection");
    let replacement = decode_connection(r#"{"baseUrl":"https://daemon.example","token":"second"}"#)
        .expect("valid replacement connection");
    let mut state = connection_ipc::BootstrapState::initial(
        "1.2.3".into(),
        Some(&saved),
        fixture_local(),
        None,
        None,
    );
    state.replace_connection(Some(&replacement), fixture_local(), None);
    let payload = invoke_bootstrap(state, "main").expect("replacement snapshot");
    assert_eq!(payload["connectionGeneration"], "1");
    assert_eq!(payload["baseUrl"], "https://daemon.example");
    assert!(payload.get("token").is_none());
}

#[test]
fn bootstrap_keeps_the_coded_startup_problem() {
    let problem = decode_connection("invalid saved connection")
        .err()
        .expect("invalid keychain entry");
    let state = connection_ipc::BootstrapState::initial(
        "1.2.3".into(),
        None,
        connection_ipc::LocalDaemonInfo {
            base_url: "http://127.0.0.1:8765".into(),
            problem: None,
            mode: Some(crate::agent_daemon::LocalLifecycleMode::Background),
            paired: false,
            managed: false,
        },
        Some(problem),
        None,
    );
    let payload = invoke_bootstrap(state, "main").expect("bootstrap from the main WebView");
    assert_eq!(payload["problem"]["code"], "shell_saved_connection_invalid");
}

#[test]
fn the_connection_changed_event_uses_the_bootstrap_wire_shape() {
    let state = connection_ipc::BootstrapState::initial(
        "1.2.3".into(),
        None,
        connection_ipc::LocalDaemonInfo {
            base_url: "http://127.0.0.1:8765".into(),
            problem: None,
            mode: Some(crate::agent_daemon::LocalLifecycleMode::Background),
            paired: false,
            managed: false,
        },
        None,
        Some("https://daemon.example".into()),
    );
    let event = connection_ipc::ConnectionChanged(state.clone());
    let bootstrap = invoke_bootstrap(state, "main").expect("bootstrap from the main WebView");
    assert_eq!(
        <connection_ipc::ConnectionChanged as tauri_specta::Event>::NAME,
        "connection-changed"
    );
    assert_eq!(
        serde_json::to_value(event).expect("serialize event"),
        bootstrap
    );
    assert_eq!(bootstrap["problem"]["code"], "device_pairing_required");
    assert_eq!(bootstrap["revokedOrigin"], "https://daemon.example");
    assert_eq!(bootstrap["paired"], false);
    assert!(bootstrap["baseUrl"].is_null());
}

#[test]
fn cancellation_handles_preserve_the_origin_and_exact_generation() {
    let wire = json!({
        "expectedOrigin": "https://daemon.example",
        "connectionGeneration": "18446744073709551615",
        "cancellationId": "26f79db3-1ce5-4e9f-801a-b538e71cf40c",
    });
    let handle: connection_ipc::CancellationHandle =
        serde_json::from_value(wire.clone()).expect("decode cancellation handle");
    assert_eq!(serde_json::to_value(handle).expect("encode handle"), wire);
}

#[test]
fn the_main_webview_sees_confirmation_metadata_without_exposing_the_link_code() {
    let saved =
        decode_connection(r#"{"baseUrl":"https://active.example","token":"fixture-bearer"}"#)
            .expect("valid active connection");
    let state = connection_ipc::BootstrapState::initial(
        "1.2.3".into(),
        Some(&saved),
        fixture_local(),
        None,
        None,
    );
    let app = mock_builder()
        .manage(ShellState::new(state))
        .invoke_handler(tauri::generate_handler![
            crate::connection::pending_pairing_request
        ])
        .build(mock_context(noop_assets()))
        .expect("build mock App");
    let link = "metheus://pair?service=https%3A%2F%2Fdaemon.example&code=fixture-code";
    assert!(tauri::async_runtime::block_on(crate::receive_link(
        app.handle(),
        link
    )));
    let secondary = mock_webview(&app, "secondary");
    let main = mock_webview(&app, "main");

    assert_eq!(
        invoke(&secondary, "pending_pairing_request", Default::default())
            .expect_err("secondary WebView cannot read the pairing link")["code"],
        "shell_command_failed"
    );
    let pending =
        invoke(&main, "pending_pairing_request", Default::default()).expect("queued link");
    assert_eq!(pending["serviceUrl"], "https://daemon.example");
    assert_eq!(pending["connectionGeneration"], "0");
    assert_eq!(pending["requiresConfirmation"], true);
    assert!(pending.get("code").is_none());
    assert!(pending["id"]
        .as_str()
        .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok()));
}

#[test]
fn the_last_valid_startup_argument_is_the_pending_pairing_request() {
    let state = BootstrapState::initial("1.2.3".into(), None, fixture_local(), None, None);
    let app = mock_builder()
        .manage(ShellState::new(state))
        .manage(crate::EarlyLinks::default())
        .invoke_handler(tauri::generate_handler![
            crate::connection::pending_pairing_request
        ])
        .build(mock_context(noop_assets()))
        .expect("build mock App");
    tauri::async_runtime::block_on(crate::receive_startup_links(
        app.handle(),
        [
            "metheus://pair?service=https%3A%2F%2Ffirst.example&code=first-code",
            "metheus://pair?service=https%3A%2F%2Fsecond.example&code=second-code",
            "--unrelated-argument",
        ]
        .map(std::ffi::OsString::from),
    ));
    let main = mock_webview(&app, "main");
    let pending =
        invoke(&main, "pending_pairing_request", Default::default()).expect("queued link");
    assert_eq!(pending["serviceUrl"], "https://second.example");
}

#[test]
fn a_link_delivered_before_setup_is_available_to_the_main_webview() {
    use tauri::Manager;

    let app = mock_builder()
        .manage(crate::EarlyLinks::default())
        .invoke_handler(tauri::generate_handler![
            crate::connection::pending_pairing_request
        ])
        .build(mock_context(noop_assets()))
        .expect("build mock App");
    // A second instance forwards its arguments; macOS Opened shares the same buffer.
    let link = "metheus://pair?service=https%3A%2F%2Fopened.example&code=opened-code";
    crate::receive_second_instance(
        app.handle(),
        vec!["metheus".to_owned(), link.to_owned()],
        String::new(),
    );
    assert_eq!(
        app.state::<crate::EarlyLinks>()
            .0
            .lock()
            .expect("early link buffer lock")
            .len(),
        1,
        "early links must be buffered before setup manages ShellState"
    );
    app.manage(ShellState::new(BootstrapState::initial(
        "1.2.3".into(),
        None,
        fixture_local(),
        None,
        None,
    )));
    tauri::async_runtime::block_on(crate::receive_startup_links(
        app.handle(),
        ["metheus://pair?service=https%3A%2F%2Fargv.example&code=argv-code"]
            .map(std::ffi::OsString::from),
    ));
    let main = mock_webview(&app, "main");
    let pending =
        invoke(&main, "pending_pairing_request", Default::default()).expect("queued link");
    assert_eq!(pending["serviceUrl"], "https://opened.example");
    assert!(pending.get("code").is_none());

    tauri::async_runtime::block_on(crate::receive_startup_links(app.handle(), []));
    assert_eq!(
        invoke(&main, "pending_pairing_request", Default::default()).expect("same queued link"),
        pending,
        "draining startup links again must keep the pending request ID"
    );
}

#[tokio::test]
async fn a_different_origin_pairing_link_requires_confirmation_and_is_single_use() {
    let saved =
        decode_connection(r#"{"baseUrl":"https://active.example","token":"existing-bearer"}"#)
            .expect("valid active connection");
    let state = connection_ipc::BootstrapState::initial(
        "1.2.3".into(),
        Some(&saved),
        fixture_local(),
        None,
        None,
    );
    let link = "metheus://pair?service=HTTPS%3A%2F%2FCANDIDATE.EXAMPLE%3A443%2F&code=fixture-code";
    let shell = ShellState::new(state);
    let mut state = shell.commit.lock().await;
    state.queue_pairing(crate::pairing_request(link).expect("valid pairing link"));
    let info = state
        .pending_pairing
        .as_ref()
        .expect("queued link")
        .info
        .clone();
    assert_eq!(info.service_url, "https://candidate.example");
    assert!(info.requires_confirmation);
    let candidate = crate::service_origin(&info.service_url).expect("canonical candidate");
    assert!(state
        .authorize_manual_pairing(info.connection_generation, &candidate)
        .is_err());
    assert!(state
        .decide_pairing(info.id, PairingDecision::Pair)
        .is_err());
    let grant = state
        .decide_pairing(info.id, PairingDecision::ConfirmSwitch)
        .expect("confirmation succeeds")
        .expect("link is ready to exchange");
    assert_eq!(grant.link.service_url, "https://candidate.example");
    assert_eq!(grant.link.code.as_str(), "fixture-code");
    assert!(state
        .decide_pairing(info.id, PairingDecision::ConfirmSwitch)
        .is_err());

    state.queue_pairing(crate::pairing_request(link).expect("newly received link"));
    let stale = state.pending_pairing.as_ref().expect("queued link").info.id;
    state
        .bootstrap
        .replace_connection(Some(&saved), fixture_local(), None);
    assert!(state
        .decide_pairing(stale, PairingDecision::ConfirmSwitch)
        .is_err());
}

#[tokio::test]
async fn concurrent_pairing_commits_publish_only_the_persisted_generation() {
    use connection_ipc::ConnectionGeneration;
    use std::future::Future;
    use tauri::Manager;
    use tokio::sync::oneshot;

    let saved = decode_connection(r#"{"baseUrl":"https://daemon.example","token":"original"}"#)
        .expect("valid original pairing");
    let replacement =
        decode_connection(r#"{"baseUrl":"https://daemon.example","token":"replacement"}"#)
            .expect("valid replacement pairing");
    let initial = connection_ipc::BootstrapState::initial(
        "1.2.3".into(),
        Some(&saved),
        fixture_local(),
        None,
        None,
    );
    let directory = tempfile::tempdir().expect("temporary desktop profile");
    let mut context = mock_context(noop_assets());
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(directory.path().into()),
    );
    let app = mock_builder()
        .manage(ShellState::new(initial))
        .manage(crate::CurrentProxy::new(crate::Proxy::new(
            Some(saved),
            ConnectionGeneration::INITIAL,
        )))
        .manage(crate::LocalDaemon::for_desktop(
            directory.path().into(),
            None,
            None,
        ))
        .manage(crate::desktop_tools::DesktopTools::default())
        .build(context)
        .expect("mock desktop app");
    tauri_specta::Builder::<MockRuntime>::new()
        .events(tauri_specta::collect_events![
            connection_ipc::ConnectionChanged
        ])
        .mount_events(&app);
    let shell = app.state::<ShellState>();
    let registrar = TestLoginStartup::default();
    let (persisting, started) = oneshot::channel();
    let (finish, completing) = std::sync::mpsc::channel();
    let (winner, loser) = tokio::join!(
        crate::save_connection(
            app.handle(),
            &shell,
            ConnectionGeneration::INITIAL,
            crate::PairingSource::Manual,
            Ok(replacement.clone()),
            &registrar,
            move |secret| {
                assert_eq!(
                    decode_connection(&secret)
                        .expect("valid keychain secret")
                        .token,
                    "replacement"
                );
                persisting.send(()).expect("observe pending keychain write");
                completing
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .expect("finish keychain write");
                Ok(())
            }
        ),
        async {
            started.await.expect("keychain write in progress");
            assert_eq!(
                app.state::<crate::CurrentProxy>().get().generation,
                ConnectionGeneration::INITIAL
            );
            let attempt = crate::save_connection(
                app.handle(),
                &shell,
                ConnectionGeneration::INITIAL,
                crate::PairingSource::Manual,
                Ok(replacement),
                &registrar,
                |_| panic!("stale generation reached the keychain"),
            );
            let mut attempt = std::pin::pin!(attempt);
            assert!(
                std::future::poll_fn(|context| std::task::Poll::Ready(
                    attempt.as_mut().poll(context).is_pending()
                ))
                .await
            );
            finish.send(()).expect("release keychain writer");
            attempt.await
        },
    );
    let committed = winner.expect("persisted replacement is published");
    assert_eq!(
        committed.connection_generation,
        ConnectionGeneration::INITIAL.next()
    );
    assert_eq!(
        app.state::<crate::CurrentProxy>().get().generation,
        committed.connection_generation
    );
    let error = loser.expect_err("concurrent pairing from the old generation is stale");
    assert_eq!(
        serde_json::to_value(error).expect("coded stale pairing error")["code"],
        "shell_connection_changed"
    );
    app.state::<crate::desktop_tools::DesktopTools>()
        .stop()
        .await;
}

#[tokio::test]
async fn live_pairing_links_take_precedence_over_an_in_flight_manual_exchange() {
    use crate::{connection::PairingRequestAvailable, save_connection, PairingSource};
    use connection_ipc::ConnectionGeneration;
    use tauri::{Listener, Manager};
    use tauri_specta::Event;

    let generation = ConnectionGeneration::INITIAL;
    let initial = BootstrapState::initial("1.2.3".into(), None, fixture_local(), None, None);
    let directory = tempfile::tempdir().expect("temporary desktop profile");
    let mut context = mock_context(noop_assets());
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(directory.path().into()),
    );
    let app = mock_builder()
        .manage(ShellState::new(initial))
        .manage(crate::CurrentProxy::new(crate::Proxy::new(
            None, generation,
        )))
        .manage(crate::LocalDaemon::for_desktop(
            directory.path().into(),
            None,
            None,
        ))
        .manage(crate::desktop_tools::DesktopTools::default())
        .build(context)
        .expect("mock desktop app");
    tauri_specta::Builder::<MockRuntime>::new()
        .events(tauri_specta::collect_events![
            connection_ipc::ConnectionChanged,
            crate::connection::PairingRequestAvailable
        ])
        .mount_events(&app);
    let shell = app.state::<ShellState>();
    let registrar = TestLoginStartup::default();
    let manual = crate::Connection {
        base_url: "http://127.0.0.1:7321".into(),
        token: "local-device-token".into(),
        local_instance_id: Some(uuid::Uuid::new_v4()),
        native_credential: None,
    };
    shell
        .commit
        .lock()
        .await
        .authorize_manual_pairing(
            generation,
            &crate::service_origin(&manual.base_url).unwrap(),
        )
        .unwrap();

    // The link arrives after the local exchange is authorized and before its result is committed.
    let main = mock_webview(&app, "main");
    let (send, events) = std::sync::mpsc::channel();
    main.as_ref()
        .listen(PairingRequestAvailable::NAME, move |event| {
            send.send(event.payload().to_owned())
                .expect("capture the pairing signal");
        });
    let link = "metheus://pair?service=https%3A%2F%2Ffirst.example&code=first-code";
    assert!(crate::receive_link(app.handle(), link).await);
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        ["null"],
        "the main WebView receives one signal with an empty payload"
    );
    let link_id = shell
        .commit
        .lock()
        .await
        .pending_pairing
        .as_ref()
        .unwrap()
        .info
        .id;
    let error = save_connection(
        app.handle(),
        &shell,
        generation,
        PairingSource::Manual,
        Ok(manual),
        &registrar,
        |_| panic!("the queued link must take precedence before persisting the manual pairing"),
    )
    .await
    .expect_err("manual pairing is superseded");
    assert_eq!(
        serde_json::to_value(error).unwrap()["code"],
        "shell_connection_changed"
    );

    let next_id = {
        let mut state = shell.commit.lock().await;
        assert!(state.bootstrap.base_url.is_none());
        let first = state
            .decide_pairing(link_id, PairingDecision::Pair)
            .unwrap()
            .unwrap();
        assert_eq!(first.link.service_url, "https://first.example");
        state.queue_pairing(crate::connection::PairingLink {
            service_url: "https://next.example".into(),
            code: zeroize::Zeroizing::new("next-code".into()),
        });
        state.pending_pairing.as_ref().unwrap().info.id
    };
    let first =
        decode_connection(r#"{"baseUrl":"https://first.example","token":"device-token"}"#).unwrap();
    let committed = save_connection(
        app.handle(),
        &shell,
        generation,
        PairingSource::Link,
        Ok(first),
        &registrar,
        |_| Ok(()),
    )
    .await
    .unwrap();
    let mut state = shell.commit.lock().await;
    let pending = state
        .pending_pairing
        .as_ref()
        .expect("keep the next link after the first commit");
    assert_eq!(
        pending.info.connection_generation,
        committed.connection_generation
    );
    assert_eq!(pending.info.service_url, "https://next.example");
    assert!(pending.info.requires_confirmation);
    assert_ne!(
        pending.info.id, next_id,
        "reconfirm the link against the newly paired origin"
    );
    crate::connection::publish_connection(app.handle(), &mut state, None, None, &registrar).await;
    assert!(
        state.pending_pairing.is_none(),
        "disconnect clears the superseded prompt"
    );
}

#[derive(Default)]
struct TestLoginStartup(
    std::cell::RefCell<Vec<crate::agent_daemon::LoginStartup>>,
    std::cell::Cell<bool>,
);

impl crate::agent_daemon::AutostartRegistrar for TestLoginStartup {
    type Error = std::io::Error;

    fn update(&self, startup: crate::agent_daemon::LoginStartup) -> Result<(), Self::Error> {
        self.0.borrow_mut().push(startup);
        if self.1.get() {
            return Err(std::io::Error::other("login registry unavailable"));
        }
        Ok(())
    }
}

#[tokio::test]
async fn switching_remote_disables_login_startup_while_leaving_the_local_daemon_running() {
    use crate::agent_daemon::{LocalLifecycleMode, LoginStartup};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let local_address = listener.local_addr().unwrap();
    let local = crate::Connection {
        base_url: format!("http://{local_address}"),
        token: "device-token".into(),
        local_instance_id: Some(uuid::Uuid::new_v4()),
        native_credential: None,
    };
    let remote =
        decode_connection(r#"{"baseUrl":"https://daemon.example","token":"replacement"}"#).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let daemon = crate::LocalDaemon::for_desktop(
        directory.path().into(),
        None,
        local.saved_local_instance(),
    );
    let registrar = TestLoginStartup::default();
    daemon
        .set_lifecycle_mode(LocalLifecycleMode::Background, &registrar)
        .unwrap();
    let mut context = mock_context(noop_assets());
    context.config_mut().app.app_directories_override = Some(
        tauri::utils::config::AppDirectoriesOverride::Root(directory.path().into()),
    );
    let state = ShellState::new(connection_ipc::BootstrapState::initial(
        "1.2.3".into(),
        Some(&local),
        fixture_local(),
        None,
        None,
    ));
    let app = mock_builder()
        .manage(crate::CurrentProxy::new(crate::Proxy::new(
            Some(local),
            connection_ipc::ConnectionGeneration::INITIAL,
        )))
        .manage(daemon)
        .manage(crate::desktop_tools::DesktopTools::default())
        .build(context)
        .unwrap();
    tauri_specta::Builder::<MockRuntime>::new()
        .events(tauri_specta::collect_events![
            connection_ipc::ConnectionChanged
        ])
        .mount_events(&app);
    let mut state = state.commit.lock().await;
    registrar.1.set(true);
    let boot = crate::connection::publish_connection(
        app.handle(),
        &mut state,
        Some(remote),
        None,
        &registrar,
    )
    .await;
    assert_eq!(boot.base_url.as_deref(), Some("https://daemon.example"));
    assert_eq!(
        serde_json::to_value(&boot.problem).unwrap()["code"],
        "shell_local_login_autostart_failed"
    );
    assert!(
        crate::retry_login_startup_removal(app.handle(), &mut state.bootstrap, &registrar).is_err()
    );
    assert!(state.bootstrap.problem.is_some());
    registrar.1.set(false);
    let retried =
        crate::retry_login_startup_removal(app.handle(), &mut state.bootstrap, &registrar).unwrap();
    assert!(retried.problem.is_none());
    assert_eq!(retried.connection_generation, boot.connection_generation);
    assert!(std::net::TcpStream::connect(local_address).is_ok());
    crate::connection::publish_connection(app.handle(), &mut state, None, None, &registrar).await;
    assert_eq!(
        *registrar.0.borrow(),
        [
            LoginStartup::Enabled,
            LoginStartup::Disabled,
            LoginStartup::Disabled,
            LoginStartup::Disabled
        ]
    );
    assert!(std::net::TcpStream::connect(local_address).is_ok());
}

fn fixture_local() -> connection_ipc::LocalDaemonInfo {
    connection_ipc::LocalDaemonInfo {
        base_url: "http://127.0.0.1:8765".into(),
        problem: None,
        mode: Some(crate::agent_daemon::LocalLifecycleMode::Manual),
        paired: false,
        managed: false,
    }
}

#[test]
fn the_browser_opener_rejects_authenticated_browser_links() {
    let app = mock_builder()
        .invoke_handler(tauri::generate_handler![crate::open_browser])
        .build(mock_context(noop_assets()))
        .expect("build mock App");
    let window = mock_webview(&app, "main");
    let error = invoke(
        &window,
        "open_browser",
        json!({ "value": "https://example.com/docs?access_token=fixture-token" }).into(),
    )
    .expect_err("the authenticated link should be rejected before opening a browser");
    assert_eq!(error["code"], "shell_browser_link_authenticated");
    assert_eq!(error["field"], "value");
}

#[test]
fn webview_csp_only_allows_same_origin_and_tauri_ipc_connections() {
    let config: Value = serde_json::from_str(include_str!("../tauri.conf.json"))
        .expect("valid Tauri configuration");
    let csp = config["app"]["security"]["csp"]
        .as_str()
        .expect("static WebView CSP");
    assert_eq!(
        csp.split(';')
            .map(str::trim)
            .filter(|directive| directive.starts_with("connect-src"))
            .collect::<Vec<_>>(),
        ["connect-src 'self' ipc: http://ipc.localhost"],
    );
}

const UPDATE_COMMAND: &str = "UPDATE_TAURI_BINDINGS=1 cargo test --locked -p metheus tauri_bindings_match_the_checked_in_typescript";

#[test]
fn tauri_bindings_match_the_checked_in_typescript() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/lib/generated/bindings.ts");
    let directory = tempfile::tempdir().expect("create binding export directory");
    let output = directory.path().join("bindings.ts");
    connection_ipc::bindings()
        .export(
            Typescript::default().header(format!("// Regenerate with {UPDATE_COMMAND}")),
            &output,
        )
        .expect("export Tauri bindings");
    let exported = fs::read_to_string(output).expect("read generated Tauri bindings");
    let generated: String = exported
        .lines()
        .map(|line| format!("{}\n", line.trim_end()))
        .collect();
    if env::var("UPDATE_TAURI_BINDINGS").as_deref() == Ok("1") {
        fs::write(&path, &generated).expect("write generated Tauri bindings");
    }
    let checked_in = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "could not read {}: {error}. Run {UPDATE_COMMAND}",
            path.display()
        )
    });
    assert_eq!(
        checked_in.replace("\r\n", "\n"),
        generated,
        "generated Tauri bindings are stale. Run {UPDATE_COMMAND}",
    );
}

#[test]
fn main_capability_matches_all_tauri_commands() {
    let bindings = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/lib/generated/bindings.ts"),
    )
    .expect("read bindings.ts");
    let command_slugs: Vec<_> = bindings
        .split("TAURI_INVOKE(\"")
        .skip(1)
        .map(|tail| {
            let (command, _) = tail
                .split_once('"')
                .expect("command name inside TAURI_INVOKE");
            command.replace('_', "-")
        })
        .collect();

    let manifests: Value = serde_json::from_str(include_str!("../gen/schemas/acl-manifests.json"))
        .expect("parse generated Tauri ACL manifests");
    let generated: BTreeSet<_> = manifests["__app-acl__"]["permissions"]
        .as_object()
        .expect("generated app permissions")
        .keys()
        .cloned()
        .collect();
    let expected_generated: BTreeSet<_> = command_slugs
        .iter()
        .flat_map(|slug| [format!("allow-{slug}"), format!("deny-{slug}")])
        .collect();
    assert_eq!(
        generated, expected_generated,
        "generated app ACL must match bindings.ts"
    );

    let expected: BTreeSet<_> = command_slugs
        .iter()
        .map(|slug| format!("allow-{slug}"))
        .chain([
            "core:event:allow-listen".into(),
            "core:event:allow-unlisten".into(),
            "core:window:allow-start-dragging".into(),
            "core:window:allow-internal-toggle-maximize".into(),
        ])
        .collect();

    let config: Value = serde_json::from_str(
        &fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json"))
            .expect("read tauri.conf.json"),
    )
    .expect("parse tauri.conf.json");
    let capabilities = config["app"]["security"]["capabilities"]
        .as_array()
        .expect("capabilities array");
    assert_eq!(capabilities.len(), 1);
    assert_eq!(capabilities[0]["windows"], json!(["main"]));
    let actual: BTreeSet<_> = capabilities[0]["permissions"]
        .as_array()
        .expect("main capability permissions")
        .iter()
        .map(|value| value.as_str().expect("permission string").to_owned())
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn health_wire_shape_stays_frozen() {
    let value = serde_json::to_value(metheus_protocol::Health {
        service: metheus_protocol::SERVICE.into(),
        instance_id: uuid::Uuid::nil(),
        protocol_version: metheus_protocol::PROTOCOL_VERSION,
    })
    .expect("serialize Health");
    let mut keys: Vec<_> = value
        .as_object()
        .expect("Health object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["instanceId", "protocolVersion", "service"]);
}

fn invoke_bootstrap(state: connection_ipc::BootstrapState, label: &str) -> Result<Value, Value> {
    let app = mock_builder()
        .manage(ShellState::new(state))
        .invoke_handler(tauri::generate_handler![connection_ipc::bootstrap])
        .build(mock_context(noop_assets()))
        .expect("build mock App");
    invoke(&mock_webview(&app, label), "bootstrap", Default::default())
}

fn mock_webview(app: &App<MockRuntime>, label: &str) -> WebviewWindow<MockRuntime> {
    WebviewWindowBuilder::new(app, label, Default::default())
        .build()
        .expect("create mock WebView")
}

fn invoke(
    window: &WebviewWindow<MockRuntime>,
    command: &str,
    body: tauri::ipc::InvokeBody,
) -> Result<Value, Value> {
    let url = if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    get_ipc_response(
        window,
        InvokeRequest {
            cmd: command.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: url.parse().expect("valid app origin"),
            body,
            headers: Default::default(),
            invoke_key: INVOKE_KEY.into(),
        },
    )
    .map(|response| response.deserialize().expect("JSON IPC response"))
}
