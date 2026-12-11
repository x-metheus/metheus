use std::num::NonZeroU32;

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

use metheus_daemon_core::shutdown::Shutdown;

/// Gates API writes and streams for both managed and standalone launches.
pub(super) fn with_admission(shutdown: Shutdown, router: Router) -> Router {
    router.layer(middleware::from_fn_with_state(shutdown, requests))
}

/// Provides the internal control routes for a launch with a managed token.
pub(crate) fn managed_routes(
    shutdown: Shutdown,
    token: Digest,
    session: Option<ManagedSessionIdentity>,
) -> Router {
    // These routes are served by the loopback listener and reject forwarding headers.
    let mut internal = Router::new()
        .route("/internal/shutdown", post(request_shutdown))
        .with_state(shutdown);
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

async fn requests(State(shutdown): State<Shutdown>, request: Request, next: Next) -> Response {
    // Desktop registration and the OAuth callback have side effects despite using GET.
    let writes = !request.method().is_safe()
        || matches!(
            request.uri().path(),
            "/api/desktop-tools" | "/mcp/oauth/callback"
        );
    let mut response = if writes {
        let Some(_admitted) = shutdown.admit_write() else {
            return super::SHUTTING_DOWN.into_response();
        };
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
        if let Some(active) = shutdown.admit_stream() {
            let events = body.into_data_stream().take_until(async move {
                let _active = active;
                shutdown.wait_for_request().await;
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
