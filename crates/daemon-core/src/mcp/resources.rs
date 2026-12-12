//! Discover resources under a selected MCP Connection and deliver live Scheduled Task Triggers.

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use uuid::Uuid;

use super::authorization::Grant;
use super::client::{Error, Resource, ResourceSession, valid_resource_uri};
use super::{Authentication, Binding, Entry, Permission, Registry, Status};
use crate::ephemeral_credentials::SecretValue;
use crate::runtime_port::{RuntimeCommand, RuntimeSubmit};
use crate::store::scheduled_tasks::events::{Event, EventData, EventTrigger, Registration};

// Reconcile task controls and long-lived credential expiry even when the stream is idle.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const RESOURCE_UNAVAILABLE: &str = "The selected MCP Connection could not list subscribable resources. Check its authorization and resource subscription support.";

/// Identifies the exact configuration and credential used to open a subscription.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Authorization {
    binding: Binding,
    revision: i64,
    scope_revision: i64,
    token: Option<SecretValue>,
}

impl Authorization {
    pub(crate) fn connection(&self) -> Uuid {
        self.binding.connection
    }

    pub fn scope_revision(&self) -> i64 {
        self.scope_revision
    }

    pub(crate) fn matches(&self, entry: &Entry, credential: Option<SecretValue>) -> bool {
        entry.configuration.permission != Permission::Blocked
            && self.binding == entry.binding
            && self.revision == entry.revision
            && self.scope_revision == entry.retry_scope_start()
            && current_token(entry, credential).is_ok_and(|token| self.token == token)
    }

    /// An accepted update can outlive its stream. Recheck the saved account
    /// and endpoint against the current grant without reopening the session.
    pub(crate) fn can_resume(
        entry: &Entry,
        credential: Option<SecretValue>,
        scope_revision: i64,
        uri: &str,
    ) -> bool {
        entry.configuration.permission != Permission::Blocked
            && entry.retry_scope_start() == scope_revision
            && current_token(entry, credential).is_ok_and(|token| allowed_uri(uri, token.as_ref()))
    }

    fn allows_uri(&self, uri: &str) -> bool {
        allowed_uri(uri, self.token.as_ref())
    }
}

fn allowed_uri(uri: &str, token: Option<&SecretValue>) -> bool {
    valid_resource_uri(uri) && token.is_none_or(|token| !uri.contains(token.expose()))
}

fn current_token(
    entry: &Entry,
    credential: Option<SecretValue>,
) -> Result<Option<SecretValue>, Error> {
    if entry.metadata.status == Status::AuthorizationRequired || entry.metadata.oauth_token_rejected
    {
        return Err(Error::Authorization);
    }
    match entry.configuration.authentication {
        Authentication::None => Ok(None),
        Authentication::Bearer => credential
            .filter(|token| !token.expose().is_empty())
            .map(Some)
            .ok_or(Error::Authorization),
        Authentication::OAuth => {
            let credential = credential
                .filter(|_| entry.metadata.oauth_grant)
                .ok_or(Error::Authorization)?;
            let grant: Grant =
                serde_json::from_str(credential.expose()).map_err(|_| Error::Authorization)?;
            if grant.is_expired()? {
                return Err(Error::Authorization);
            }
            Ok(Some(SecretValue::from(grant.access_token().to_owned())))
        }
    }
}

impl Registry {
    /// List registered connections, or the resources for exactly one selected connection.
    pub async fn list_task_resources(
        &self,
        connection: Option<Uuid>,
    ) -> Result<Value, &'static str> {
        if let Some(connection) = connection {
            let (access, session) = self
                .open_resources(connection, None)
                .await
                .map_err(|_| RESOURCE_UNAVAILABLE)?;
            let resources = self
                .discover_task_resources(&access, &session)
                .await
                .map_err(|_| RESOURCE_UNAVAILABLE)?;
            return Ok(json!({ "connection": connection, "resources": resources }));
        }
        let entries = self
            .store()
            .mcp_summaries()
            .await
            .map_err(|_| RESOURCE_UNAVAILABLE)?;
        let connections: Vec<_> = entries
            .into_iter()
            .filter(|entry| entry.configuration.permission != Permission::Blocked)
            .filter(|entry| match entry.configuration.authentication {
                Authentication::None => true,
                Authentication::Bearer => {
                    entry.has_credential && entry.metadata.status != Status::AuthorizationRequired
                }
                Authentication::OAuth => entry.metadata.oauth_grant && entry.has_credential,
            })
            .map(|entry| {
                json!({
                    "id": entry.binding.connection,
                    "app": entry.configuration.name,
                    "account": entry.configuration.account,
                })
            })
            .collect();
        Ok(json!({ "connections": connections }))
    }

    /// Bind a selection to the authorization that listed its resource.
    pub async fn select_task_resource(
        &self,
        connection: Uuid,
        uri: &str,
    ) -> Result<Authorization, &'static str> {
        if !valid_resource_uri(uri) {
            return Err("Select an MCP resource URI from the chosen MCP Connection.");
        }
        let (access, mut session) = self
            .open_resources(connection, None)
            .await
            .map_err(|_| RESOURCE_UNAVAILABLE)?;
        let resources = self
            .discover_task_resources(&access, &session)
            .await
            .map_err(|_| RESOURCE_UNAVAILABLE)?;
        if !resources.iter().any(|resource| resource.uri == uri) {
            return Err("Select an available resource from the chosen MCP Connection.");
        }
        // In particular, modern resource discovery and subscription support can differ.
        let subscription = match session.subscribe(uri).await {
            Ok(subscription) => subscription,
            Err(error) => {
                self.resource_transport_failed(&access, error).await;
                return Err("The MCP Connection could not subscribe to the selected resource.");
            }
        };
        if !self
            .resource_authorized(&access)
            .await
            .map_err(|_| RESOURCE_UNAVAILABLE)?
        {
            return Err("The MCP Connection changed. Select the resource again.");
        }
        session.unsubscribe(subscription).await;
        Ok(access)
    }

    async fn discover_task_resources(
        &self,
        access: &Authorization,
        session: &ResourceSession,
    ) -> Result<Vec<Resource>, Error> {
        let mut resources = match session.list().await {
            Ok(resources) => resources,
            Err(error) => {
                self.resource_transport_failed(access, error).await;
                return Err(error);
            }
        };
        if !self.resource_authorized(access).await? {
            return Err(Error::Authorization);
        }
        resources.retain(|resource| access.allows_uri(&resource.uri));
        if let Some(token) = &access.token {
            let token = token.expose();
            for resource in &mut resources {
                resource.name = super::registry::redact_text(&resource.name, token);
            }
        }
        Ok(resources)
    }

    async fn open_resources(
        &self,
        connection: Uuid,
        scope_revision: Option<i64>,
    ) -> Result<(Authorization, ResourceSession), Error> {
        let (entry, credential) = self
            .store()
            .mcp_snapshot(connection)
            .await
            .map_err(|_| Error::Unavailable)?
            .ok_or(Error::Authorization)?;
        // The registry preserves this scope across reauthorization of the same account and endpoint.
        let scope = entry.retry_scope_start();
        if entry.configuration.permission == Permission::Blocked
            || scope_revision.is_some_and(|expected| expected != scope)
        {
            return Err(Error::Authorization);
        }
        let token = if entry.configuration.authentication == Authentication::OAuth {
            let registry = self.clone();
            // Token rotation must finish even when a subscription worker is cancelled.
            let binding = entry.binding;
            tokio::spawn(async move {
                let _refresh = registry.refreshes().lock(connection).await;
                let entry = registry
                    .store()
                    .mcp_entry(connection)
                    .await
                    .map_err(|_| Error::Unavailable)?
                    .filter(|current| {
                        current.binding == binding
                            && current.configuration.permission != Permission::Blocked
                    })
                    .ok_or(Error::Authorization)?;
                registry.oauth_access(&entry).await.map(Some)
            })
            .await
            .map_err(|_| Error::Unavailable)??
        } else {
            current_token(&entry, credential)?
        };
        let access = Authorization {
            binding: entry.binding,
            revision: entry.revision,
            scope_revision: scope,
            token,
        };
        if !self.resource_authorized(&access).await? {
            return Err(Error::Authorization);
        }
        let session = ResourceSession::connect(
            &entry.configuration.endpoint,
            access.token.as_ref().map(SecretValue::expose),
        )
        .await;
        match session {
            Ok(session) => Ok((access, session)),
            Err(error) => {
                self.resource_transport_failed(&access, error).await;
                Err(error)
            }
        }
    }

    async fn resource_authorized(&self, access: &Authorization) -> Result<bool, Error> {
        self.store()
            .mcp_resource_authorized(access.clone())
            .await
            .map_err(|_| Error::Unavailable)
    }

    async fn resource_transport_failed(&self, access: &Authorization, error: Error) {
        if error == Error::TokenRejected {
            // Avoid letting a delayed rejection from a discarded stream invalidate its replacement.
            let _refresh = self.refreshes().lock(access.connection()).await;
            if matches!(
                self.store().reject_mcp_resource_token(access.clone()).await,
                Ok(true)
            ) {
                self.discard_transport(access.binding);
            }
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Selection {
    connection: Uuid,
    scope_revision: i64,
    uri: String,
}

impl Selection {
    fn from_registration(registration: &Registration) -> Option<Self> {
        match &registration.trigger {
            EventTrigger::McpResource {
                connection,
                uri,
                scope_revision: Some(scope_revision),
            } => Some(Self {
                connection: *connection,
                scope_revision: *scope_revision,
                uri: uri.clone(),
            }),
            _ => None,
        }
    }
}

struct Worker {
    registrations: Vec<Registration>,
    // Closing the sender asks the subscription to stop before sending another event.
    stop: oneshot::Sender<()>,
}

/// Start the subscription supervisor. Each distinct selected resource has one live subscription.
/// SQLite rechecks registration and authorization in the Run admission transaction.
pub async fn watch(registry: Registry, runtime: Arc<dyn RuntimeSubmit>) {
    let mut active = HashMap::<Selection, Worker>::new();
    let mut workers = JoinSet::new();
    let mut poll = tokio::time::interval(SAMPLE_INTERVAL);
    loop {
        tokio::select! {
            _ = poll.tick() => {},
            _ = workers.join_next(), if !workers.is_empty() => continue,
            _ = runtime.closed() => break,
        }
        let Ok(plans) = registry.store().scheduled_plans(None).await else {
            // Admission also fails closed if the database cannot verify an update.
            active.clear();
            continue;
        };
        let mut desired = HashMap::<Selection, Vec<Registration>>::new();
        for registration in plans.iter().filter_map(|plan| plan.registration()) {
            if let Some(selection) = Selection::from_registration(&registration) {
                desired.entry(selection).or_default().push(registration);
            }
        }
        for registrations in desired.values_mut() {
            registrations.sort_unstable_by_key(|registration| registration.task);
        }
        active.retain(|selection, worker| {
            desired.get(selection) == Some(&worker.registrations) && !worker.stop.is_closed()
        });
        for (selection, registrations) in desired {
            active.entry(selection.clone()).or_insert_with(|| {
                let (stop, stopped) = oneshot::channel();
                let source = Source {
                    registry: registry.clone(),
                    runtime: runtime.clone(),
                    selection,
                    registrations: registrations.clone(),
                };
                workers.spawn(source.run(stopped));
                Worker {
                    registrations,
                    stop,
                }
            });
        }
    }
    drop(active);
    while workers.join_next().await.is_some() {}
}

struct Source {
    registry: Registry,
    runtime: Arc<dyn RuntimeSubmit>,
    selection: Selection,
    registrations: Vec<Registration>,
}

impl Source {
    async fn run(self, mut stopped: oneshot::Receiver<()>) {
        loop {
            let attempt = tokio::select! {
                biased;
                _ = &mut stopped => break,
                result = self.registry.open_resources(self.selection.connection, Some(self.selection.scope_revision)) => result,
            };
            if let Ok((access, mut session)) = attempt
                && access.allows_uri(&self.selection.uri)
            {
                let subscription = tokio::select! {
                    biased;
                    _ = &mut stopped => break,
                    result = session.subscribe(&self.selection.uri) => result,
                };
                match subscription {
                    Ok(mut subscription) => {
                        let live = Arc::new(());
                        let mut check = tokio::time::interval(SAMPLE_INTERVAL);
                        let error = loop {
                            tokio::select! {
                                biased;
                                _ = &mut stopped => {
                                    drop(live);
                                    if matches!(self.registry.resource_authorized(&access).await, Ok(true)) {
                                        session.unsubscribe(subscription).await;
                                    }
                                    return;
                                },
                                _ = check.tick() => {
                                    if !matches!(self.registry.resource_authorized(&access).await, Ok(true)) {
                                        break None;
                                    }
                                },
                                result = session.next_update(&mut subscription) => match result {
                                    Ok(Some(uri)) => self.update(&access, &live, &uri).await,
                                    Ok(None) => break None,
                                    Err(error) => break Some(error),
                                },
                            }
                        };
                        drop(live);
                        if let Some(error) = error {
                            self.registry
                                .resource_transport_failed(&access, error)
                                .await;
                        }
                        // A revoked or replaced credential should see no further requests.
                        if matches!(self.registry.resource_authorized(&access).await, Ok(true)) {
                            session.unsubscribe(subscription).await;
                        }
                    }
                    Err(error) => {
                        self.registry
                            .resource_transport_failed(&access, error)
                            .await
                    }
                }
            }
            tokio::select! {
                biased;
                _ = &mut stopped => break,
                () = tokio::time::sleep(RETRY_INTERVAL) => {},
            }
        }
    }

    async fn update(&self, authorization: &Authorization, live: &Arc<()>, uri: &str) {
        let events = route_update(
            &self.registrations,
            authorization,
            Arc::downgrade(live),
            uri,
        );
        if events.is_empty() {
            return;
        }
        let (observed, done) = oneshot::channel();
        if self
            .runtime
            .submit(RuntimeCommand::ScheduledEvents { events, observed })
            .is_ok()
        {
            let _ = done.await;
        }
    }
}

fn route_update(
    registrations: &[Registration],
    authorization: &Authorization,
    live: Weak<()>,
    uri: &str,
) -> Vec<Event> {
    registrations
        .iter()
        .filter_map(|registration| match &registration.trigger {
            EventTrigger::McpResource {
                connection,
                scope_revision: Some(scope),
                uri: selected,
            } if *connection == authorization.connection()
                && *scope == authorization.scope_revision()
                && selected == uri =>
            {
                Some(Event {
                    registration: registration.clone(),
                    data: EventData::McpResource {
                        connection: *connection,
                        uri: uri.to_owned(),
                        authorization: authorization.clone(),
                        live: live.clone(),
                    },
                })
            }
            _ => None,
        })
        .collect()
}
