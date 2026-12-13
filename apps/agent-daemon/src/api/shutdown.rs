use std::num::NonZeroU32;

use super::{Daemon, Local, Routes};
use axum::Json;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures::StreamExt;
use metheus_daemon_instance::{
    MANAGED_SHUTDOWN_TOKEN_HEADER, ManagedProcess, ManagedSessionIdentity,
};
use ring::digest::{self, Digest};
use subtle::ConstantTimeEq;

use metheus_daemon_core::shutdown::Shutdown;

pub(crate) struct Managed {
    pub(crate) token: Digest,
    pub(crate) session: Option<ManagedSessionIdentity>,
}

pub(super) fn routes(routes: &mut Routes<'_>, managed: Managed) {
    routes.local(
        Local::Managed(managed.token),
        "/internal/shutdown",
        post(request_shutdown),
    );
    if let Some(identity) = managed.session {
        let pid = NonZeroU32::new(std::process::id()).expect("the daemon has a nonzero PID");
        routes.local(
            Local::Managed(managed.token),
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
}

#[derive(Clone, Copy)]
pub(super) enum Admission {
    ByMethod,
    Write,
}

pub(super) async fn requests(
    State((shutdown, admission)): State<(Shutdown, Admission)>,
    request: Request,
    next: Next,
) -> Response {
    let writes = matches!(admission, Admission::Write) || !request.method().is_safe();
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

pub(super) async fn authenticate(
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

async fn request_shutdown(State(daemon): State<Daemon>) -> StatusCode {
    daemon.store.shutdown().request();
    StatusCode::ACCEPTED
}
