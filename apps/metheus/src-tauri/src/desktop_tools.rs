//! Native consent, execution, and lifetime for the paired desktop connection.

mod executor;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::{Bytes, Incoming};
use hyper::{header, Method, StatusCode};
use reqwest::Client;
use rig_core::tool::{ToolErrorKind, ToolOutput};
use rig_tools::Seen;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{
    DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use uuid::Uuid;

use self::executor::Name;
use crate::agent_daemon::LocalDaemon;
use crate::Connection;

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
}

struct Running {
    stop: watch::Sender<()>,
    task: tauri::async_runtime::JoinHandle<()>,
}
impl DesktopTools {
    pub(super) fn start(&self, app: AppHandle, connection: Connection) {
        let (stop, mut stopped) = watch::channel(());
        let task = tauri::async_runtime::spawn(async move {
            let Ok(client) = client() else {
                return;
            };
            let approval = Arc::new(tokio::sync::Mutex::new(()));
            let local = app.state::<LocalDaemon>();
            loop {
                let connected = tokio::select! {
                    biased;
                    _ = stopped.changed() => break,
                    result = Peer::connect(&client, &local, &connection, &approval) => result,
                };
                match connected {
                    Ok((peer, events)) => peer.run(events, app.clone(), stopped.clone()).await,
                    Err(ConnectError::Unauthorized) => break,
                    Err(ConnectError::Unavailable) => {}
                }
                tokio::select! {
                    biased;
                    _ = stopped.changed() => break,
                    _ = tokio::time::sleep(RECONNECT_DELAY) => {}
                }
            }
        });
        *self
            .running
            .lock()
            .expect("desktop connection lock poisoned") = Some(Running { stop, task });
    }

    pub(super) fn stop(&self) {
        let running = self
            .running
            .lock()
            .expect("desktop connection lock poisoned")
            .take();
        if let Some(running) = running {
            drop(running.stop);
            let _ = tauri::async_runtime::block_on(running.task);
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
        let path = if matches!(std::env::consts::OS, "linux" | "macos" | "windows") {
            format!("{CHANNEL_PATH}?platform={}", std::env::consts::OS)
        } else {
            CHANNEL_PATH.into()
        };
        let (ready, events) = tokio::time::timeout(CONNECT_TIMEOUT, async {
            let response = send(client, local, connection, Method::GET, &path, None).await?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                return Err(ConnectError::Unauthorized);
            }
            if !status.is_success() {
                return Err(ConnectError::Unavailable);
            }
            let mut events = Events {
                response,
                buffer: Vec::new(),
            };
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

    async fn run(self, mut events: Events, app: AppHandle, mut stopped: watch::Receiver<()>) {
        let peer = Arc::new(self);
        let mut jobs = JoinSet::new();
        let mut requests: HashMap<_, tokio::task::AbortHandle> = HashMap::new();
        loop {
            tokio::select! {
                biased;
                _ = stopped.changed() => break,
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
                            let Ok(request) = serde_json::from_str::<Request>(&data) else { break; };
                            if requests.contains_key(&request.id) || requests.len() >= 16 { break; }
                            let id = request.id;
                            let (peer, app) = (peer.clone(), app.clone());
                            let job = jobs.spawn(async move {
                                let result = peer.execute(request, &app).await;
                                peer.submit(&app.state::<LocalDaemon>(), id, &result).await
                            });
                            requests.insert(id, job);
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
        drop(events);
        peer.disconnect(&app.state::<LocalDaemon>()).await;
    }

    async fn authorize(&self, local: &LocalDaemon, id: Uuid) -> bool {
        let path = format!("{}/{id}/authorize", self.session_path);
        self.update(local, Method::POST, &path, None).await == Some(StatusCode::NO_CONTENT)
    }

    async fn submit(&self, local: &LocalDaemon, id: Uuid, result: &Execution) -> bool {
        let path = format!("{}/{id}", self.session_path);
        matches!(
            self.update(local, Method::POST, &path, Some(result)).await,
            Some(StatusCode::NO_CONTENT | StatusCode::NOT_FOUND)
        )
    }

    async fn disconnect(&self, local: &LocalDaemon) {
        let _ = self
            .update(local, Method::DELETE, &self.session_path, None)
            .await;
    }

    async fn update(
        &self,
        local: &LocalDaemon,
        method: Method,
        path: &str,
        result: Option<&Execution>,
    ) -> Option<StatusCode> {
        tokio::time::timeout(
            CONNECT_TIMEOUT,
            send(&self.client, local, &self.connection, method, path, result),
        )
        .await
        .ok()?
        .ok()
        .map(|response| response.status())
    }

    async fn execute(&self, request: Request, app: &AppHandle) -> Execution {
        let refused = |message: &str| Execution::Refused {
            message: message.into(),
        };
        let operation = match request.name.decode(&request.arguments) {
            Ok(operation) => operation,
            Err(error) => return refused(error),
        };
        let arguments =
            serde_json::to_string_pretty(&request.arguments).expect("serialize tool arguments");
        if arguments.len() > MAX_APPROVAL_BYTES {
            return refused(
                "The desktop tool arguments are too long to review. Request a smaller operation.",
            );
        }
        let operation = match operation.resolve().await {
            Ok(operation) => operation,
            Err(error) => return refused(&error.to_string()),
        };
        let dialog = format!(
            "Paired device: {}\nAgent Daemon: {}\nRequested scope: {:?}\n\n{}\n{}{}",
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
        );
        let gate = self.approval.clone().lock_owned().await;
        let Some(window) = app.get_webview_window("main") else {
            return Execution::Denied;
        };
        let (decision, approved) = oneshot::channel();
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
        if approved.await != Ok(true) {
            return Execution::Denied;
        }
        if !self
            .authorize(&app.state::<LocalDaemon>(), request.id)
            .await
        {
            return refused(UNAVAILABLE);
        }
        match operation.execute(&self.seen).await {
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

async fn send(
    client: &Client,
    local: &LocalDaemon,
    connection: &Connection,
    method: Method,
    path: &str,
    result: Option<&Execution>,
) -> Result<Response, ConnectError> {
    if let Some(id) = connection.local_instance_id {
        // A new local socket must prove ownership before it can carry the device bearer.
        let mut session = local
            .connect_saved_listener(id, &connection.base_url)
            .await
            .map_err(|_| ConnectError::Unavailable)?;
        let mut authorization =
            header::HeaderValue::from_str(&format!("Bearer {}", connection.token))
                .map_err(|_| ConnectError::Unavailable)?;
        authorization.set_sensitive(true);
        let mut request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, authorization);
        let mut body = Bytes::new();
        if let Some(result) = result {
            request = request.header(header::CONTENT_TYPE, "application/json");
            body = serde_json::to_vec(result)
                .map_err(|_| ConnectError::Unavailable)?
                .into();
        }
        return session
            .send(request, body)
            .await
            .map(Response::Local)
            .map_err(|_| ConnectError::Unavailable);
    }

    let mut request = client
        .request(method, format!("{}{path}", connection.base_url))
        .bearer_auth(&connection.token);
    if let Some(result) = result {
        request = request.json(result);
    }
    request
        .send()
        .await
        .map(Response::Remote)
        .map_err(|_| ConnectError::Unavailable)
}

enum Response {
    Local(hyper::Response<Incoming>),
    Remote(reqwest::Response),
}

impl Response {
    fn status(&self) -> StatusCode {
        match self {
            Self::Local(response) => response.status(),
            Self::Remote(response) => response.status(),
        }
    }

    async fn chunk(&mut self) -> Option<Bytes> {
        match self {
            Self::Local(response) => {
                while let Some(frame) = response.body_mut().frame().await {
                    if let Ok(bytes) = frame.ok()?.into_data() {
                        return Some(bytes);
                    }
                }
                None
            }
            Self::Remote(response) => response.chunk().await.ok()?,
        }
    }
}

struct Events {
    response: Response,
    buffer: Vec<u8>,
}

impl Events {
    async fn next(&mut self) -> Option<(String, String)> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|bytes| bytes == b"\n\n") {
                let frame: Vec<_> = self.buffer.drain(..end + 2).collect();
                let frame = std::str::from_utf8(&frame).ok()?;
                if frame.starts_with(':') {
                    return Some(("keepalive".into(), String::new()));
                }
                let name = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("event: "))?;
                let data = frame.lines().find_map(|line| line.strip_prefix("data: "))?;
                return Some((name.into(), data.into()));
            }
            let chunk = self.response.chunk().await?;
            if self.buffer.len() + chunk.len() > MAX_EVENT_BYTES {
                return None;
            }
            self.buffer.extend_from_slice(&chunk);
        }
    }
}

fn client() -> Result<Client, Box<dyn std::error::Error + Send + Sync>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Client::builder()
        .tls_backend_preconfigured(tls)
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .build()?)
}
