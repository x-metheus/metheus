//! An operation can reach the remote listener only via `both`. The listener selects
//! the audience, never the request headers or the peer's address.

use axum::{
    Router,
    extract::Request,
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::MethodRouter,
};
use ring::digest::Digest;

use super::{
    Access, Daemon, pairing,
    shutdown::{self, Admission},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Audience {
    Local,
    Remote,
}

pub(super) enum Shared {
    Health,
    PairingExchange,
    Conversation,
    Settings,
    Device,
    DesktopRegistration,
    UpdateStatus,
    OAuthCallback,
    TaskWebhook,
}

pub(super) enum Local {
    Operator,
    UpdateInstall,
    Managed(Digest),
}

pub(super) struct Routes<'a> {
    audience: Audience,
    daemon: &'a Daemon,
    router: Router<Daemon>,
}

impl<'a> Routes<'a> {
    pub(super) fn new(audience: Audience, daemon: &'a Daemon) -> Self {
        Self {
            audience,
            daemon,
            router: Router::new(),
        }
    }

    pub(super) fn both(&mut self, policy: Shared, path: &str, methods: MethodRouter<Daemon>) {
        let pairing = &self.daemon.pairing;
        let methods = match policy {
            Shared::Health | Shared::PairingExchange => {
                methods.route_layer(middleware::from_fn(pairing::no_store))
            }
            // The handlers validate the OAuth state or task-scoped bearer respectively.
            Shared::OAuthCallback | Shared::TaskWebhook => methods,
            Shared::Conversation if self.audience == Audience::Local => {
                pairing.protect(methods, Access::Conversation)
            }
            Shared::Settings if self.audience == Audience::Local => {
                pairing.protect(methods, Access::Settings)
            }
            Shared::Conversation
            | Shared::Settings
            | Shared::Device
            | Shared::DesktopRegistration => pairing.protect(methods, Access::Device),
            Shared::UpdateStatus => pairing.protect(methods, Access::Update),
        };
        let methods = match policy {
            Shared::UpdateStatus => methods,
            // Both operations have side effects despite using GET.
            Shared::OAuthCallback | Shared::DesktopRegistration => {
                self.admit(methods, Admission::Write)
            }
            _ => self.admit(methods, Admission::ByMethod),
        };
        self.add(path, methods);
    }

    pub(super) fn local(&mut self, policy: Local, path: &str, methods: MethodRouter<Daemon>) {
        if self.audience == Audience::Remote {
            return;
        }
        let pairing = &self.daemon.pairing;
        let methods = match policy {
            Local::Operator => self.admit(
                pairing.protect(methods, Access::Operator),
                Admission::ByMethod,
            ),
            // The install claim gates update writes even during an ordinary write drain.
            Local::UpdateInstall => pairing.protect(methods, Access::Update),
            Local::Managed(token) => methods.route_layer(middleware::from_fn_with_state(
                token,
                shutdown::authenticate,
            )),
        };
        self.add(path, methods);
    }

    fn admit(&self, methods: MethodRouter<Daemon>, admission: Admission) -> MethodRouter<Daemon> {
        methods.route_layer(middleware::from_fn_with_state(
            (self.daemon.store.shutdown().clone(), admission),
            shutdown::requests,
        ))
    }

    fn add(&mut self, path: &str, methods: MethodRouter<Daemon>) {
        self.router = std::mem::take(&mut self.router).route(path, methods);
    }

    pub(super) fn finish(self) -> Router {
        let router = self.router.with_state(self.daemon.clone());
        match self.audience {
            Audience::Local => router,
            Audience::Remote => router.route_layer(middleware::from_fn(explicit_methods)),
        }
    }
}

// Axum implicitly dispatches HEAD to GET, including handlers with side effects.
async fn explicit_methods(request: Request, next: Next) -> Result<Response, StatusCode> {
    if request.method() == Method::HEAD {
        Err(StatusCode::METHOD_NOT_ALLOWED)
    } else {
        Ok(next.run(request).await)
    }
}
