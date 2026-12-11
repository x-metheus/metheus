use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use metheus_daemon_instance::{
    MANAGED_SHUTDOWN_TOKEN_HEADER, ManagedProcess, ManagedSessionIdentity,
};
use ring::digest::{self, Digest};
use subtle::ConstantTimeEq;
use tokio::sync::{Notify, RwLock, oneshot, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Instant, timeout_at};

use crate::conversation_writer::ConversationWriter;
use crate::runtime_port::RuntimeShutdown;
use crate::store::Store;

const BUDGET: Duration = Duration::from_secs(5);

/// Running daemon tasks and storage that must be stopped in shutdown order.
pub(crate) struct Drain {
    pub(crate) runtime: Arc<dyn RuntimeShutdown>,
    pub(crate) subscriptions: AbortHandle,
    pub(crate) conversations: ConversationWriter,
    pub(crate) writer: JoinHandle<()>,
    pub(crate) store: Store,
    pub(crate) close_http: oneshot::Sender<()>,
    pub(crate) http: JoinHandle<()>,
}

#[derive(Clone)]
pub(crate) struct Shutdown(Arc<Lifecycle>);

struct Lifecycle {
    request: watch::Sender<Option<ShutdownRequest>>,
    writes: RwLock<()>,
    streams: Arc<RwLock<()>>,
    cancel_work: watch::Sender<bool>,
    work_cancelled: Notify,
    storage_closed: AtomicBool,
    exit_ready: AtomicBool,
}

#[derive(Clone, Copy)]
struct ShutdownRequest {
    deadline: Instant,
    action: ShutdownAction,
}

#[derive(Clone, Copy)]
enum ShutdownAction {
    Exit,
    Restart,
}

impl Shutdown {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Lifecycle {
            request: watch::Sender::new(None),
            writes: RwLock::new(()),
            streams: Arc::new(RwLock::new(())),
            cancel_work: watch::Sender::new(false),
            work_cancelled: Notify::new(),
            storage_closed: AtomicBool::new(false),
            exit_ready: AtomicBool::new(false),
        }))
    }

    /// Gates API writes and streams for both managed and standalone launches.
    pub(crate) fn with_admission(&self, router: Router) -> Router {
        router.layer(middleware::from_fn_with_state(self.clone(), requests))
    }

    /// Provides the internal control routes for a launch with a managed token.
    pub(crate) fn managed_routes(
        &self,
        token: Digest,
        session: Option<ManagedSessionIdentity>,
    ) -> Router {
        // These routes are served by the loopback listener and reject forwarding headers.
        let mut internal = Router::new()
            .route("/internal/shutdown", post(request_shutdown))
            .with_state(self.clone());
        if let Some(identity) = session {
            let pid = NonZeroU32::new(std::process::id()).expect("the daemon has a nonzero PID");
            internal = internal.route(
                "/internal/managed-session",
                get(move || async move {
                    (
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(ManagedProcess {
                            identity,
                            pid: Some(pid),
                        }),
                    )
                }),
            );
        }
        internal.route_layer(middleware::from_fn_with_state(token, authenticate))
    }

    /// Stops admission and starts the shutdown budget on the first request.
    pub(crate) fn request(&self) {
        self.request_action(ShutdownAction::Exit);
    }

    /// Drains a standalone daemon before replacing the process image.
    pub(crate) fn request_restart(&self) {
        self.request_action(ShutdownAction::Restart);
    }

    fn request_action(&self, action: ShutdownAction) {
        self.0.request.send_if_modified(|request| {
            if request.is_some() {
                return false;
            }
            *request = Some(ShutdownRequest {
                deadline: Instant::now() + BUDGET,
                action,
            });
            true
        });
    }

    pub(crate) fn requested(&self) -> bool {
        self.0.request.borrow().is_some()
    }

    pub(crate) fn restart_requested(&self) -> bool {
        self.0
            .request
            .borrow()
            .is_some_and(|request| matches!(request.action, ShutdownAction::Restart))
    }

    /// Waits for a request and drains the daemon before handing control back to its process owner.
    pub(crate) async fn drain(
        self,
        Drain {
            runtime,
            subscriptions,
            conversations,
            writer,
            store,
            close_http,
            http,
        }: Drain,
    ) {
        let deadline = self.deadline().await;
        let writer_abort = writer.abort_handle();
        if timeout_at(deadline, async {
            self.wait_for_streams().await;
            self.request_work_cancellation(runtime.as_ref());
            subscriptions.abort();
            self.wait_for_work_and_writes().await;
            conversations.drain();
            let _ = writer.await;
            store.drain().await;
            let _ = close_http.send(());
            let _ = http.await;
        })
        .await
        .is_err()
        {
            tracing::warn!("Agent Daemon shutdown deadline reached");
            self.request_work_cancellation(runtime.as_ref());
            subscriptions.abort();
            self.close_storage();
            writer_abort.abort();
        }
        self.0.exit_ready.store(true, Ordering::Release);
        runtime.exit_ready();
    }

    async fn deadline(&self) -> Instant {
        let mut request = self.0.request.subscribe();
        request
            .wait_for(Option::is_some)
            .await
            .expect("shutdown still owns the request sender")
            .expect("shutdown was requested")
            .deadline
    }

    async fn wait_for_streams(&self) {
        let _closed = self.0.streams.write().await;
    }

    fn request_work_cancellation(&self, runtime: &dyn RuntimeShutdown) {
        if self
            .0
            .cancel_work
            .send_if_modified(|requested| !std::mem::replace(requested, true))
        {
            runtime.cancel_work();
        }
    }

    pub(crate) fn work_cancellation_requested(&self) -> bool {
        *self.0.cancel_work.borrow()
    }

    pub(crate) async fn wait_for_work_cancellation(&self) {
        let _ = self
            .0
            .cancel_work
            .subscribe()
            .wait_for(|cancel| *cancel)
            .await;
    }

    pub(crate) fn work_cancelled(&self) {
        self.0.work_cancelled.notify_one();
    }

    async fn wait_for_work_and_writes(&self) {
        self.0.work_cancelled.notified().await;
        // The deadline gate already rejects new writers. This waits for earlier admissions.
        let _drained = self.0.writes.write().await;
    }

    pub(crate) fn close_storage(&self) {
        self.0.storage_closed.store(true, Ordering::Release);
    }

    pub(crate) fn storage_closed(&self) -> bool {
        self.0.storage_closed.load(Ordering::Acquire)
    }

    pub(crate) fn exit_ready(&self) -> bool {
        self.0.exit_ready.load(Ordering::Acquire)
    }
}

async fn requests(State(shutdown): State<Shutdown>, request: Request, next: Next) -> Response {
    // Desktop registration and the OAuth callback have side effects despite using GET.
    let writes = !request.method().is_safe()
        || matches!(
            request.uri().path(),
            "/api/desktop-tools" | "/mcp/oauth/callback"
        );
    let mut response = if writes {
        let Ok(_admitted) = shutdown.0.writes.try_read() else {
            return super::api::SHUTTING_DOWN.into_response();
        };
        if shutdown.requested() {
            return super::api::SHUTTING_DOWN.into_response();
        }
        next.run(request).await
    } else {
        next.run(request).await
    };
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value == "text/event-stream")
    {
        let body = std::mem::take(response.body_mut());
        if let Ok(active) = shutdown.0.streams.clone().try_read_owned()
            && !shutdown.requested()
        {
            let events = body.into_data_stream().take_until(async move {
                let _active = active;
                shutdown.deadline().await;
            });
            *response.body_mut() = Body::from_stream(events);
        }
    }
    response
}

async fn authenticate(
    State(expected): State<Digest>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    check_token(&expected, request.headers())?;
    Ok(next.run(request).await)
}

fn check_token(expected: &Digest, headers: &HeaderMap) -> Result<(), StatusCode> {
    if headers.keys().any(|name| {
        let name = name.as_str();
        name == "forwarded" || name.starts_with("x-forwarded-")
    }) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut tokens = headers.get_all(MANAGED_SHUTDOWN_TOKEN_HEADER).iter();
    let token = tokens.next().ok_or(StatusCode::UNAUTHORIZED)?;
    let actual = digest::digest(&digest::SHA256, token.as_bytes());
    if tokens.next().is_some() || !bool::from(expected.as_ref().ct_eq(actual.as_ref())) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

async fn request_shutdown(State(shutdown): State<Shutdown>) -> StatusCode {
    shutdown.request();
    StatusCode::ACCEPTED
}
