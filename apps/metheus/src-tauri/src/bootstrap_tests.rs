use std::{env, fs, path::Path, sync::Mutex};

use serde_json::{json, Value};
use specta_typescript::Typescript;
use tauri::ipc::CallbackFn;
use tauri::test::{
    get_ipc_response, mock_builder, mock_context, noop_assets, MockRuntime, INVOKE_KEY,
};
use tauri::webview::InvokeRequest;
use tauri::{App, WebviewWindow, WebviewWindowBuilder};

use crate::{connection_ipc, daemon_proxy::Proxy, decode_connection};

#[test]
fn bootstrap_returns_only_public_connection_metadata() {
    let saved = decode_connection(
        r#"{"baseUrl":"HTTPS://DAEMON.EXAMPLE:443/","token":"device-bearer","nativeCredential":"native-bearer"}"#,
    )
    .expect("valid saved connection");
    let local = connection_ipc::LocalDaemonInfo {
        base_url: "http://127.0.0.1:8765".into(),
        autostart: true,
        paired: false,
    };
    let state = connection_ipc::BootstrapState::initial(Some(&saved), local, None, None);

    let payload = invoke_bootstrap(state, "main").expect("bootstrap from the main WebView");
    assert_eq!(
        payload,
        json!({
            "paired": true,
            "baseUrl": "https://daemon.example",
            "connectionGeneration": "0",
            "localDaemon": {"baseUrl": "http://127.0.0.1:8765", "autostart": true, "paired": false},
            "protocol": {"version": metheus_daemon_instance::PROTOCOL_VERSION, "header": "x-metheus-protocol-version"},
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
        None,
        connection_ipc::LocalDaemonInfo {
            base_url: "http://127.0.0.1:8765".into(),
            autostart: true,
            paired: false,
        },
        None,
        None,
    );
    let error = invoke_bootstrap(state, "secondary").expect_err("secondary WebView access");
    assert_eq!(error["code"], "shell_command_failed");
}

#[test]
fn bootstrap_rejects_a_retired_connection_before_a_queued_frame_can_be_consumed() {
    let state = connection_ipc::BootstrapState::initial(
        None,
        connection_ipc::LocalDaemonInfo {
            base_url: "http://127.0.0.1:8765".into(),
            autostart: false,
            paired: false,
        },
        None,
        None,
    );
    let proxy = Proxy::new(None, None);
    proxy.retire();
    let error = invoke_bootstrap_with_proxy(state, "main", proxy).expect_err("retired connection");
    assert_eq!(error["code"], "shell_connection_changed");
}

#[test]
fn bootstrap_keeps_the_coded_startup_problem() {
    let problem = decode_connection("invalid saved connection")
        .err()
        .expect("invalid keychain entry");
    let state = connection_ipc::BootstrapState::initial(
        None,
        connection_ipc::LocalDaemonInfo {
            base_url: "http://127.0.0.1:8765".into(),
            autostart: true,
            paired: false,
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
        None,
        connection_ipc::LocalDaemonInfo {
            base_url: "http://127.0.0.1:8765".into(),
            autostart: true,
            paired: false,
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
fn the_main_webview_consumes_a_queued_pairing_link_once() {
    let request = crate::pairing_request(
        "metheus://pair?service=https%3A%2F%2Fdaemon.example&code=fixture-code",
    )
    .expect("valid pairing link");
    let app = mock_builder()
        .manage(crate::ShellState {
            origin: None,
            pairing_origin: Some(request.service_url.clone()),
            keychain: Mutex::new(()),
            pending_pairing: Mutex::new(Some(request)),
            restart_link: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![crate::take_pairing_request])
        .build(mock_context(noop_assets()))
        .expect("build mock App");
    let secondary = mock_webview(&app, "secondary");
    let main = mock_webview(&app, "main");

    assert_eq!(
        invoke(&secondary, "take_pairing_request", Default::default())
            .expect_err("secondary WebView cannot consume the pairing link")["code"],
        "shell_command_failed"
    );
    assert_eq!(
        invoke(&main, "take_pairing_request", Default::default()).expect("queued pairing request"),
        json!({ "serviceUrl": "https://daemon.example", "code": "fixture-code" })
    );
    assert_eq!(
        invoke(&main, "take_pairing_request", Default::default()).expect("queue has been drained"),
        Value::Null
    );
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

fn invoke_bootstrap(state: connection_ipc::BootstrapState, label: &str) -> Result<Value, Value> {
    invoke_bootstrap_with_proxy(state, label, Proxy::new(None, None))
}

fn invoke_bootstrap_with_proxy(
    state: connection_ipc::BootstrapState,
    label: &str,
    proxy: Proxy,
) -> Result<Value, Value> {
    let app = mock_builder()
        .manage(state)
        .manage(proxy)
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
