//! Bind browser responses and Settings operations to one authorization attempt.

use std::collections::HashMap;

use metheus_protocol::{Problem, ProblemBody};
use serde::Serialize;
use tokio::sync::Mutex;
use tokio::time::Instant;
use uuid::Uuid;

use crate::mcp::{Binding, SettingsError};

use super::{Callback, CallbackSource, Flow, Target};

const MAX_ATTEMPTS: usize = 32;
const MAX_COMPLETED: usize = 64;

pub(super) struct AuthorizationTarget {
    pub(super) flow_target: Target,
    pub(super) existing: Option<(Binding, i64)>,
    pub(super) device: Uuid,
    pub(super) relay: bool,
}

#[derive(Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpAuthorizationStart", rename_all = "camelCase")]
pub struct AuthorizationStart {
    pub(super) id: Uuid,
    pub(super) authorization_url: String,
}

#[derive(Clone, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "McpAuthorization", tag = "status", rename_all = "snake_case")]
pub enum AuthorizationStatus {
    Pending,
    Connected,
    Denied { problem: ProblemBody },
    Failed { problem: ProblemBody },
}

impl AuthorizationStatus {
    pub(super) fn failed(problem: Problem, message: &'static str) -> Self {
        Self::Failed {
            problem: ProblemBody::new(problem, message.into()),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Ingress<'a> {
    Browser { authority: &'a str },
    Relay { id: Uuid, device: Uuid },
}

impl Ingress<'_> {
    pub(super) fn source(self) -> CallbackSource {
        match self {
            Self::Browser { .. } => CallbackSource::Direct,
            Self::Relay { device, .. } => CallbackSource::Relay(device),
        }
    }
}

pub(super) struct PendingExchange {
    pub(super) id: Uuid,
    pub(super) target: Target,
    pub(super) existing: Option<(Binding, i64)>,
    pub(super) device: Uuid,
    pub(super) flow: Box<Flow>,
    pub(super) callback: Callback,
}

struct Attempt {
    target: AuthorizationTarget,
    expires: Instant,
    completion: Completion,
}

enum Completion {
    Awaiting(Box<Flow>),
    Exchanging,
    Finished(AuthorizationStatus),
}

/// Authorization state is only needed until the browser response is consumed.
#[derive(Default)]
pub(in crate::mcp) struct AuthorizationAttempts {
    attempts: Mutex<HashMap<Uuid, Attempt>>,
    pub(super) setup: Mutex<()>,
}

impl AuthorizationAttempts {
    pub(super) async fn check_start(
        &self,
        target: &AuthorizationTarget,
    ) -> Result<(), SettingsError> {
        let mut attempts = self.attempts.lock().await;
        let now = Instant::now();
        attempts.retain(|_, attempt| attempt.expires > now);
        let active = || {
            attempts
                .values()
                .filter(|attempt| !matches!(attempt.completion, Completion::Finished(_)))
        };
        if active().any(|attempt| {
            attempt.target.flow_target.app == target.flow_target.app
                && attempt.target.existing == target.existing
                && attempt.target.device == target.device
        }) {
            return Err(SettingsError::AuthorizationInProgress);
        }
        if active().count() >= MAX_ATTEMPTS {
            return Err(SettingsError::AuthorizationBusy);
        }
        Ok(())
    }

    pub(super) async fn insert(&self, target: AuthorizationTarget, flow: Flow) -> Uuid {
        let mut attempts = self.attempts.lock().await;
        let completed = || {
            attempts
                .iter()
                .filter(|(_, attempt)| matches!(attempt.completion, Completion::Finished(_)))
        };
        if completed().count() >= MAX_COMPLETED
            && let Some(oldest) = completed()
                .min_by_key(|(_, attempt)| attempt.expires)
                .map(|(id, _)| *id)
        {
            attempts.remove(&oldest);
        }
        let id = Uuid::new_v4();
        attempts.insert(
            id,
            Attempt {
                target,
                expires: flow.expires_at(),
                completion: Completion::Awaiting(Box::new(flow)),
            },
        );
        id
    }

    pub(super) async fn status(&self, id: Uuid, device: Uuid) -> Option<AuthorizationStatus> {
        let mut attempts = self.attempts.lock().await;
        let attempt = attempts
            .get_mut(&id)
            .filter(|attempt| attempt.target.device == device)?;
        if !matches!(attempt.completion, Completion::Finished(_))
            && attempt.expires <= Instant::now()
        {
            attempt.completion = Completion::Finished(AuthorizationStatus::failed(
                Problem::McpAuthorizationExpired,
                "Authorization expired. Start again from the MCP App Store.",
            ));
        }
        Some(match &attempt.completion {
            Completion::Finished(status) => status.clone(),
            _ => AuthorizationStatus::Pending,
        })
    }

    pub(super) async fn cancel(&self, id: Uuid, device: Uuid) -> bool {
        let mut attempts = self.attempts.lock().await;
        if !attempts
            .get(&id)
            .is_some_and(|attempt| attempt.target.device == device)
        {
            return false;
        }
        attempts.remove(&id);
        true
    }

    pub(super) async fn take(&self, query: &str, ingress: Ingress<'_>) -> Option<PendingExchange> {
        if query.len() > 8 * 1024 || query.contains(['#', '\r', '\n']) {
            return None;
        }
        let state = url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "state")?
            .1;
        let mut attempts = self.attempts.lock().await;
        let (id, attempt) = match ingress {
            Ingress::Relay { id, device } => (
                id,
                attempts
                    .get_mut(&id)
                    .filter(|attempt| attempt.target.relay && attempt.target.device == device)?,
            ),
            Ingress::Browser { .. } => {
                let (id, attempt) = attempts.iter_mut().find(|(_, attempt)| {
                    !attempt.target.relay && matches!(&attempt.completion, Completion::Awaiting(flow) if flow.state() == state)
                })?;
                (*id, attempt)
            }
        };
        if attempt.expires <= Instant::now() {
            return None;
        }
        let Completion::Awaiting(flow) = &attempt.completion else {
            return None;
        };
        if let Ingress::Browser { authority } = ingress
            && !flow
                .redirect_uri()
                .authority()
                .eq_ignore_ascii_case(authority)
        {
            return None;
        }
        let mut callback_url = flow.redirect_uri().clone();
        callback_url.set_query(Some(query));
        let callback = Callback::parse(&callback_url).ok()?;
        flow.validate(&attempt.target.flow_target, ingress.source(), &callback)
            .ok()?;
        let Completion::Awaiting(flow) =
            std::mem::replace(&mut attempt.completion, Completion::Exchanging)
        else {
            unreachable!("only an awaiting authorization can be consumed");
        };
        Some(PendingExchange {
            id,
            target: attempt.target.flow_target.clone(),
            existing: attempt.target.existing,
            device: attempt.target.device,
            flow,
            callback,
        })
    }

    pub(super) async fn finish(
        &self,
        id: Uuid,
        finalize: impl Future<Output = AuthorizationStatus>,
    ) {
        let mut attempts = self.attempts.lock().await;
        if let Some(attempt) = attempts.get_mut(&id)
            && matches!(attempt.completion, Completion::Exchanging)
            && attempt.expires > Instant::now()
        {
            // Only the Store commit runs here so cancellation and publication have a single order.
            attempt.completion = Completion::Finished(finalize.await);
        }
    }
}
