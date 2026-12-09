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
use bevy_ecs::resource::Resource;
use futures::StreamExt;
use metheus_daemon_instance::{MANAGED_SHUTDOWN_TOKEN_HEADER, ManagedSessionIdentity};
use ring::digest::{self, Digest};
use serde::Serialize;
use subtle::ConstantTimeEq;
use tokio::sync::{Notify, RwLock, watch};
use tokio::time::Instant;

const BUDGET: Duration = Duration::from_secs(5);

#[derive(Serialize)]
struct ManagedProcess {
    #[serde(flatten)]
    identity: ManagedSessionIdentity,
    pid: u32,
}

#[derive(Clone, Resource)]
pub(crate) struct Shutdown(Arc<Lifecycle>);

struct Lifecycle {
    deadline: watch::Sender<Option<Instant>>,
    writes: RwLock<()>,
    streams: Arc<RwLock<()>>,
    cancel_work: watch::Sender<bool>,
    work_cancelled: Notify,
    storage_closed: AtomicBool,
    exit_ready: AtomicBool,
}

impl Shutdown {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Lifecycle {
            deadline: watch::Sender::new(None),
            writes: RwLock::new(()),
            streams: Arc::new(RwLock::new(())),
            cancel_work: watch::Sender::new(false),
            work_cancelled: Notify::new(),
            storage_closed: AtomicBool::new(false),
            exit_ready: AtomicBool::new(false),
        }))
    }

    pub(crate) fn mount(
        &self,
        router: Router,
        token: Digest,
        session: Option<ManagedSessionIdentity>,
    ) -> Router {
        // These routes are served by the loopback listener and reject forwarding headers.
        let mut internal = Router::new()
            .route("/internal/shutdown", post(request_shutdown))
            .with_state(self.clone());
        if let Some(identity) = session {
            internal = internal.route(
                "/internal/managed-session",
                get(move || async move {
                    (
                        [(header::CACHE_CONTROL, "no-store")],
                        Json(ManagedProcess {
                            identity,
                            pid: std::process::id(),
                        }),
                    )
                }),
            );
        }
        router
            .layer(middleware::from_fn_with_state(self.clone(), requests))
            .merge(internal.route_layer(middleware::from_fn_with_state(token, authenticate)))
    }

    pub(crate) fn requested(&self) -> bool {
        self.0.deadline.borrow().is_some()
    }

    pub(crate) async fn deadline(&self) -> Instant {
        let mut deadline = self.0.deadline.subscribe();
        deadline
            .wait_for(Option::is_some)
            .await
            .expect("shutdown still owns the deadline sender")
            .expect("shutdown deadline was set")
    }

    pub(crate) async fn wait_for_streams(&self) {
        let _closed = self.0.streams.write().await;
    }

    pub(crate) fn request_work_cancellation(&self) {
        self.0.cancel_work.send_replace(true);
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

    pub(crate) async fn wait_for_work_and_writes(&self) {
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

    pub(crate) fn allow_exit(&self) {
        self.0.exit_ready.store(true, Ordering::Release);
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
    shutdown.0.deadline.send_if_modified(|deadline| {
        if deadline.is_some() {
            return false;
        }
        *deadline = Some(Instant::now() + BUDGET);
        true
    });
    StatusCode::ACCEPTED
}
