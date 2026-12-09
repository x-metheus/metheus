//! Native consent, execution, and lifetime for the paired desktop connection.

pub(super) mod credentials;
mod executor;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use reqwest::header::HeaderValue;
use reqwest::{Client, Method, Response, StatusCode};
use rig_core::tool::{ExitStatus, ToolContext, ToolErrorKind, ToolOutput};
use rig_tools::Seen;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{
    DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use self::credentials::{CredentialFiles, Detail, Payload, MAX_PAYLOAD_BYTES};
use self::executor::Name;
use crate::agent_daemon::{supports_protocol, LocalDaemon};
use crate::connection_ipc::ConnectionGeneration;
use crate::daemon_proxy::{require_main, CurrentProxy};
use crate::http::{https_client, read_bounded_into, SseDecoder, SseFrame};
use crate::shell_error::ShellError;
use crate::{Connection, ShellState};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const RECONNECT_DELAY: Duration = Duration::from_secs(1);
const MAX_EVENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_APPROVAL_BYTES: usize = 4096;
const UNAVAILABLE: &str = "The paired desktop tool connection is unavailable.";
const CHANNEL_PATH: &str = "/api/desktop-tools";

#[derive(Default)]
pub(super) struct DesktopTools {
    running: Mutex<Option<Running>>,
    enabled: watch::Sender<bool>,
    language: Mutex<DisplayLanguage>,
}

#[tauri::command]
#[specta::specta]
pub(super) async fn set_desktop_tools_enabled(
    webview: tauri::Webview,
    shell: tauri::State<'_, ShellState>,
    state: tauri::State<'_, DesktopTools>,
    enabled: bool,
    connection_generation: ConnectionGeneration,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    let _guard = shell
        .lock_generation(&webview.state::<CurrentProxy>(), connection_generation)
        .await?;
    state.enabled.send_replace(enabled);
    Ok(())
}

#[derive(Clone, Copy, Default, Deserialize, specta::Type)]
pub(super) enum DisplayLanguage {
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-Hans")]
    SimplifiedChinese,
    #[serde(rename = "zh-Hant")]
    TraditionalChinese,
    #[serde(rename = "ja")]
    Japanese,
}

impl DisplayLanguage {
    fn outcome_unknown_warning(self) -> &'static str {
        static MESSAGES: LazyLock<OutcomeUnknownMessages> = LazyLock::new(|| {
            serde_json::from_str(include_str!("../../src/lib/i18n/outcomeUnknown.json"))
                .expect("the shared unknown-outcome translations are valid")
        });
        match self {
            Self::English => &MESSAGES.en,
            Self::SimplifiedChinese => &MESSAGES.zh_hans,
            Self::TraditionalChinese => &MESSAGES.zh_hant,
            Self::Japanese => &MESSAGES.ja,
        }
    }
}

#[derive(Deserialize)]
struct OutcomeUnknownMessages {
    en: String,
    #[serde(rename = "zh-Hans")]
    zh_hans: String,
    #[serde(rename = "zh-Hant")]
    zh_hant: String,
    ja: String,
}

#[tauri::command]
#[specta::specta]
pub(super) fn set_native_display_language(
    webview: tauri::Webview,
    state: tauri::State<'_, DesktopTools>,
    language: DisplayLanguage,
) -> Result<(), ShellError> {
    require_main(&webview)?;
    *state
        .language
        .lock()
        .expect("desktop language lock poisoned") = language;
    Ok(())
}

struct Running {
    stop: CancellationToken,
    task: tauri::async_runtime::JoinHandle<()>,
}
impl Running {
    fn spawn<F: std::future::Future<Output = ()> + Send + 'static>(
        run: impl FnOnce(CancellationToken, Arc<tokio::sync::Mutex<()>>) -> F,
    ) -> Self {
        let stop = CancellationToken::new();
        let task = tauri::async_runtime::spawn(run(stop.clone(), Arc::default()));
        Self { stop, task }
    }
}
impl DesktopTools {
    pub(super) fn start<R: Runtime>(&self, app: AppHandle<R>, connection: Connection) {
        let mut enabled = self.enabled.subscribe();
        let running = Running::spawn(move |stopped, approval| async move {
            let Ok(client) = client() else {
                return;
            };
            let local = app.state::<LocalDaemon>();
            loop {
                tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    result = enabled.wait_for(|enabled| *enabled) => {
                        if result.is_err() { break; }
                    }
                }
                let connected = tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    _ = enabled.wait_for(|enabled| !*enabled) => continue,
                    result = Peer::connect(&client, &local, &connection, &approval) => result,
                };
                match connected {
                    Ok((peer, events)) => {
                        peer.run(events, app.clone(), &stopped, enabled.clone())
                            .await
                    }
                    Err(ConnectError::Unauthorized) => break,
                    Err(ConnectError::Unavailable) => {}
                }
                tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    _ = tokio::time::sleep(RECONNECT_DELAY) => {}
                }
            }
        });
        *self
            .running
            .lock()
            .expect("desktop connection lock poisoned") = Some(running);
    }

    pub(super) async fn stop(&self) {
        let running = self
            .running
            .lock()
            .expect("desktop connection lock poisoned")
            .take();
        if let Some(running) = &running {
            running.stop.cancel();
        }
        self.enabled.send_replace(false);
        if let Some(running) = running {
            let _ = running.task.await;
        }
    }
}

#[derive(Deserialize)]
struct Ready {
    device: Uuid,
    session: Uuid,
}

#[derive(Deserialize)]
struct Request {
    id: Uuid,
    name: Name,
    arguments: Value,
    #[serde(rename = "credentialDetail")]
    credential_detail: Option<Detail>,
    #[serde(flatten)]
    approval: ApprovalRequirement,
}

#[derive(Deserialize)]
#[serde(try_from = "WireApproval")]
enum ApprovalRequirement {
    Ordinary,
    OutcomeUnknown { confirmation: Uuid },
}

impl ApprovalRequirement {
    fn confirmation(&self) -> Option<Uuid> {
        match self {
            Self::Ordinary => None,
            Self::OutcomeUnknown { confirmation } => Some(*confirmation),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireApproval {
    #[serde(default)]
    outcome_unknown: bool,
    confirmation: Option<Uuid>,
}

impl TryFrom<WireApproval> for ApprovalRequirement {
    type Error = &'static str;

    fn try_from(wire: WireApproval) -> Result<Self, Self::Error> {
        match (wire.outcome_unknown, wire.confirmation) {
            (false, None) => Ok(Self::Ordinary),
            (true, Some(confirmation)) => Ok(Self::OutcomeUnknown { confirmation }),
            _ => Err("invalid desktop approval challenge"),
        }
    }
}

#[derive(Deserialize)]
struct Cancel {
    id: Uuid,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Execution {
    Completed { output: ToolOutput },
    Denied,
    Refused { message: String },
    Failed { message: String },
}

struct Peer {
    client: Client,
    session_path: String,
    connection: Connection,
    ready: Ready,
    approval: Arc<tokio::sync::Mutex<()>>,
    seen: Mutex<HashMap<PathBuf, Seen>>,
}

enum ConnectError {
    Unauthorized,
    Unavailable,
}

impl Peer {
    async fn connect(
        client: &Client,
        local: &LocalDaemon,
        connection: &Connection,
        approval: &Arc<tokio::sync::Mutex<()>>,
    ) -> Result<(Self, Events), ConnectError> {
        let platform = std::env::consts::OS;
        let proof = credential_proof(connection);
        let mut path = format!("{CHANNEL_PATH}?credentials={}", proof.is_some());
        if matches!(platform, "linux" | "macos" | "windows") {
            path.push_str("&platform=");
            path.push_str(platform);
        }
        let (ready, events) = tokio::time::timeout(CONNECT_TIMEOUT, async {
            if connection.local_instance_id.is_none()
                && !supports_protocol(client, &connection.base_url).await
            {
                return Err(ConnectError::Unavailable);
            }
            let response = send(
                client,
                local,
                connection,
                Method::GET,
                &path,
                None,
                ApprovalHeaders {
                    native_proof: proof,
                    confirmation: None,
                },
            )
            .await?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                return Err(ConnectError::Unauthorized);
            }
            if !status.is_success() {
                return Err(ConnectError::Unavailable);
            }
            let mut events = Events::new(response);
            let (name, data) = events.next().await.ok_or(ConnectError::Unavailable)?;
            if name != "ready" {
                return Err(ConnectError::Unavailable);
            }
            let ready =
                serde_json::from_str::<Ready>(&data).map_err(|_| ConnectError::Unavailable)?;
            Ok((ready, events))
        })
        .await
        .map_err(|_| ConnectError::Unavailable)??;
        Ok((
            Self {
                client: client.clone(),
                session_path: format!("{CHANNEL_PATH}/{}", ready.session),
                connection: connection.clone(),
                ready,
                approval: approval.clone(),
                seen: Mutex::default(),
            },
            events,
        ))
    }

    async fn run<R: Runtime>(
        self,
        mut events: Events,
        app: AppHandle<R>,
        stopped: &CancellationToken,
        enabled: watch::Receiver<bool>,
    ) {
        let peer = Arc::new(self);
        let request_enabled = enabled.clone();
        Self::run_requests(&mut events, stopped, enabled, |request| {
            let (peer, app) = (peer.clone(), app.clone());
            let enabled = request_enabled.clone();
            let stopped = stopped.clone();
            async move {
                tokio::select! {
                    biased;
                    _ = stopped.cancelled() => false,
                    submitted = async {
                        let id = request.id;
                        let result = peer.execute(request, &app, enabled, &stopped).await;
                        if stopped.is_cancelled() { return false; }
                        peer.submit(&app.state::<LocalDaemon>(), id, &result).await
                    } => submitted,
                }
            }
        })
        .await;
        drop(events);
        peer.disconnect(&app.state::<LocalDaemon>()).await;
    }

    async fn run_requests<F>(
        events: &mut Events,
        stopped: &CancellationToken,
        mut enabled: watch::Receiver<bool>,
        mut handle: impl FnMut(Request) -> F,
    ) where
        F: Future<Output = bool> + Send + 'static,
    {
        let mut accepting = true;
        let mut jobs = JoinSet::new();
        let mut requests: HashMap<_, tokio::task::AbortHandle> = HashMap::new();
        while accepting || !jobs.is_empty() {
            tokio::select! {
                biased;
                _ = stopped.cancelled() => break,
                _ = enabled.wait_for(|enabled| !*enabled), if accepting => accepting = false,
                result = jobs.join_next_with_id(), if !jobs.is_empty() => {
                    let Some(result) = result else { break; };
                    let id = match result {
                        Ok((id, true)) => id,
                        Ok((_, false)) => break,
                        Err(error) if error.is_cancelled() => error.id(),
                        Err(_) => break,
                    };
                    requests.retain(|_, job| job.id() != id);
                }
                event = tokio::time::timeout(IDLE_TIMEOUT, events.next()) => {
                    let Ok(Some((name, data))) = event else { break; };
                    match name.as_str() {
                        "request" => {
                            if !accepting { continue; }
                            let Ok(request) = serde_json::from_str::<Request>(&data) else { break; };
                            if requests.contains_key(&request.id) || requests.len() >= 16 { break; }
                            requests.insert(request.id, jobs.spawn(handle(request)));
                        }
                        "cancel" => {
                            let Ok(Cancel { id }) = serde_json::from_str(&data) else { break; };
                            if let Some(job) = requests.remove(&id) { job.abort(); }
                        }
                        "keepalive" => {}
                        _ => break,
                    }
                }
            }
        }
        jobs.shutdown().await;
    }

    async fn authorize(&self, local: &LocalDaemon, id: Uuid, confirmation: Option<Uuid>) -> bool {
        let path = format!("{}/{id}/authorize", self.session_path);
        self.update(local, Method::POST, &path, None, confirmation)
            .await
            == Some(StatusCode::NO_CONTENT)
    }

    async fn authorize_credentials(
        &self,
        local: &LocalDaemon,
        id: Uuid,
        fields: usize,
        confirmation: Option<Uuid>,
    ) -> Option<Payload> {
        let proof = credential_proof(&self.connection)?;
        let path = format!("{}/{id}/authorize", self.session_path);
        tokio::time::timeout(CONNECT_TIMEOUT, async {
            let mut response = send(
                &self.client,
                local,
                &self.connection,
                Method::POST,
                &path,
                None,
                ApprovalHeaders {
                    native_proof: Some(proof),
                    confirmation,
                },
            )
            .await
            .ok()?;
            if response.status() != StatusCode::OK || response.url().scheme() != "https" {
                return None;
            }
            let mut payload = Zeroizing::new(Vec::new());
            read_bounded_into(&mut response, &mut payload, MAX_PAYLOAD_BYTES)
                .await
                .ok()?;
            Payload::parse(payload, fields)
        })
        .await
        .ok()?
    }

    async fn submit(&self, local: &LocalDaemon, id: Uuid, result: &Execution) -> bool {
        let path = format!("{}/{id}", self.session_path);
        matches!(
            self.update(local, Method::POST, &path, Some(result), None)
                .await,
            Some(StatusCode::NO_CONTENT | StatusCode::NOT_FOUND)
        )
    }

    async fn disconnect(&self, local: &LocalDaemon) {
        let _ = self
            .update(local, Method::DELETE, &self.session_path, None, None)
            .await;
    }

    async fn update(
        &self,
        local: &LocalDaemon,
        method: Method,
        path: &str,
        result: Option<&Execution>,
        confirmation: Option<Uuid>,
    ) -> Option<StatusCode> {
        tokio::time::timeout(
            CONNECT_TIMEOUT,
            send(
                &self.client,
                local,
                &self.connection,
                method,
                path,
                result,
                ApprovalHeaders {
                    native_proof: None,
                    confirmation,
                },
            ),
        )
        .await
        .ok()?
        .ok()
        .map(|response| response.status())
    }

    async fn execute<R: Runtime>(
        &self,
        request: Request,
        app: &AppHandle<R>,
        mut enabled: watch::Receiver<bool>,
        stopped: &CancellationToken,
    ) -> Execution {
        let refused = |message: &str| Execution::Refused {
            message: message.into(),
        };
        let files = app.state::<CredentialFiles>();
        let confirmation = request.approval.confirmation();
        let mut warning = if let Some(detail) = &request.credential_detail {
            if !matches!(request.name, Name::Shell) || credential_proof(&self.connection).is_none()
            {
                return refused(
                    "Credential delivery requires a Desktop App paired over trusted HTTPS.",
                );
            }
            if !files.available() {
                return refused("The private desktop credential directory is unavailable.");
            }
            let Some(warning) = detail.warning() else {
                return refused("The credential attachment is missing its approval details.");
            };
            warning
        } else {
            String::new()
        };
        if confirmation.is_some() {
            let language = *app
                .state::<DesktopTools>()
                .language
                .lock()
                .expect("desktop language lock poisoned");
            warning.push_str("\n\n");
            warning.push_str(language.outcome_unknown_warning());
        }
        let operation = match request.name.decode(&request.arguments) {
            Ok(operation) => operation,
            Err(error) => return refused(error),
        };
        let arguments =
            serde_json::to_string_pretty(&request.arguments).expect("serialize tool arguments");
        if arguments.len() + warning.len() > MAX_APPROVAL_BYTES {
            return refused(
                "The desktop tool arguments are too long to review. Request a smaller operation.",
            );
        }
        let operation = match operation.resolve().await {
            Ok(operation) => operation,
            Err(error) => return refused(&error.to_string()),
        };
        let dialog = format!(
            "Paired device: {}\nAgent Daemon: {}\nRequested scope: {:?}\n\n{}\n{}{}{}",
            self.ready.device,
            self.connection.base_url,
            operation.scope(),
            request.name.label(),
            arguments,
            if matches!(request.name, Name::Shell) {
                "\n\nThe command runs with your desktop account’s permissions."
            } else {
                ""
            },
            warning,
        );
        let gate = tokio::select! {
            biased;
            _ = enabled.wait_for(|enabled| !*enabled) => return refused(UNAVAILABLE),
            gate = self.approval.clone().lock_owned() => gate,
        };
        if stopped.is_cancelled() {
            return Execution::Denied;
        }
        let Some(window) = app.get_webview_window("main") else {
            return Execution::Denied;
        };
        let (decision, approved) = oneshot::channel();
        // rfd 0.17.2 passes the description to GTK as a printf format string.
        #[cfg(target_os = "linux")]
        let dialog = if dialog.contains('%') {
            dialog.replace('%', "%%")
        } else {
            dialog
        };
        window
            .dialog()
            .message(dialog)
            .parent(&window)
            .title("Approve desktop tool")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Allow once".into(),
                "Deny".into(),
            ))
            .show_with_result(move |choice| {
                let _gate = gate;
                let _ = decision.send(choice == MessageDialogResult::Custom("Allow once".into()));
            });
        let approved = tokio::select! {
            biased;
            _ = enabled.wait_for(|enabled| !*enabled) => return refused(UNAVAILABLE),
            approved = approved => approved,
        };
        if stopped.is_cancelled() || approved != Ok(true) {
            return Execution::Denied;
        }
        let local = app.state::<LocalDaemon>();
        let payload = if let Some(detail) = request.credential_detail {
            let Some(payload) = self
                .authorize_credentials(&local, request.id, detail.fields(), confirmation)
                .await
            else {
                return refused(UNAVAILABLE);
            };
            Some(payload)
        } else {
            if !self.authorize(&local, request.id, confirmation).await {
                return refused(UNAVAILABLE);
            }
            None
        };
        let mut context = ToolContext::new();
        match operation
            .execute(&self.seen, &files, payload, &mut context)
            .await
        {
            Ok(output)
                if matches!(request.name, Name::Shell)
                    && !matches!(
                        context.result::<ExitStatus>(),
                        Ok(Some(ExitStatus::Exited(_)))
                    ) =>
            {
                Execution::Failed {
                    message: output.as_text().unwrap_or(UNAVAILABLE).to_owned(),
                }
            }
            Ok(output) => Execution::Completed { output },
            Err(error) if error.kind() == ToolErrorKind::PermissionDenied => {
                refused(&error.to_string())
            }
            Err(error) => Execution::Failed {
                message: error.to_string(),
            },
        }
    }
}

#[derive(Default)]
struct ApprovalHeaders<'a> {
    native_proof: Option<&'a str>,
    confirmation: Option<Uuid>,
}

async fn send(
    client: &Client,
    local: &LocalDaemon,
    connection: &Connection,
    method: Method,
    path: &str,
    result: Option<&Execution>,
    approval: ApprovalHeaders<'_>,
) -> Result<Response, ConnectError> {
    let mut request = connection
        .daemon_request(local, method, path, std::future::ready(Ok(client)))
        .await
        .map_err(|_| ConnectError::Unavailable)?;
    if let Some(native_proof) = approval.native_proof {
        let mut value =
            HeaderValue::from_str(native_proof).map_err(|_| ConnectError::Unavailable)?;
        value.set_sensitive(true);
        request = request.header("x-metheus-native-credential", value);
    }
    if let Some(confirmation) = approval.confirmation {
        let mut value = HeaderValue::from_str(&confirmation.to_string())
            .expect("UUID is an ASCII header value");
        value.set_sensitive(true);
        request = request.header("x-metheus-native-confirmation", value);
    }
    if let Some(result) = result {
        request = request.json(result);
    }
    request.send().await.map_err(|_| ConnectError::Unavailable)
}

struct Events {
    response: Response,
    decoder: SseDecoder,
    chunk: Vec<u8>,
    cursor: usize,
}

impl Events {
    fn new(response: Response) -> Self {
        Self {
            response,
            decoder: SseDecoder::new(MAX_EVENT_BYTES),
            chunk: Vec::new(),
            cursor: 0,
        }
    }

    async fn next(&mut self) -> Option<(String, String)> {
        loop {
            while self.cursor < self.chunk.len() {
                let byte = self.chunk[self.cursor];
                self.cursor += 1;
                match self.decoder.push(byte).ok()? {
                    Some(SseFrame::Keepalive) => return Some(("keepalive".into(), String::new())),
                    Some(SseFrame::Event { event, data, .. }) => return Some((event, data)),
                    None => {}
                }
            }
            self.chunk = self.response.chunk().await.ok()??.to_vec();
            self.cursor = 0;
        }
    }
}

fn client() -> Result<Client, Box<dyn std::error::Error + Send + Sync>> {
    https_client(CONNECT_TIMEOUT)
}

fn credential_proof(connection: &Connection) -> Option<&str> {
    if connection.local_instance_id.is_some() || !connection.base_url.starts_with("https://") {
        return None;
    }
    connection.native_credential.as_deref()
}
