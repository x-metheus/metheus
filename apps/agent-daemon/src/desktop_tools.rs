//! Live calls addressed to a single authenticated desktop connection.

mod credentials;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use futures::{Stream, stream};
use rig_basics::subagents::{MESSAGE, TASK};
use rig_core::completion::prompt::Section;
use rig_core::effect::{Answered, EffectKind, HandlerDescriptor, family};
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::message::{ToolFunction, ToolName, ToolResultContent};
use rig_core::serve::{Dispatch, ErasedHandler, Reply, Serve};
use rig_core::tool::{Scope, Tool, ToolExecutionError, ToolOutput, ToolResult, tool_definition};
use rig_ecs::effects::Handler;
use rig_harness::prelude::*;
use rig_harness::rig_tools::{Edit, Read, Shell, Write};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use self::credentials::{AttachmentRequest, Proposal};
use crate::agent::AbortOnDrop;
use crate::agent::conversation::{ModelUserInput, UserMessageSource};
use crate::agent::credential_scopes::CredentialScopes;
use crate::agent::effect_owners::EffectOwners;
use crate::agent::execution_permissions::ExecutionScopes;
use crate::agent::reply_images::NAME as ATTACH_IMAGES;
use crate::agent::tool_errors::dispatch_reply;
use crate::ephemeral_credentials::{CredentialScope, ephemeral_handles_current};
use crate::host_tools::{NAMES, WorkspaceRoot};
use crate::store::recovery::dispatch::{DispatchError, EffectPermit, Reservation, Settlement};
use crate::store::recovery::{EffectScope, ReceiptOwner};
use crate::store::vault::{ProtectionError, VaultStore};
use crate::store::{Device, Store};

pub(crate) const DESKTOP_SHELL: &str = "desktop_shell";
const DESKTOP_TOOLS: [(&str, &str); 4] = [
    ("desktop_read", Read::NAME),
    ("desktop_edit", Edit::NAME),
    ("desktop_write", Write::NAME),
    (DESKTOP_SHELL, Shell::NAME),
];

/// Names of the desktop file and shell tools.
pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    DESKTOP_TOOLS.into_iter().map(|(name, _)| name)
}

const GUIDANCE: &str = "Route each file or shell operation using the request and Conversation. \
    For a named desktop use desktop_read, desktop_edit, desktop_write or desktop_shell. Set device \
    to its name or alias, or 'this computer' ('这台电脑') for the sender. '在 Mac mini 上读取合同' \
    names Mac mini. Give an explicit path or cwd: absolute, ~/..., or a named folder such as \
    Documents, Desktop or Downloads. Search folders with desktop_shell using PowerShell on Windows \
    and POSIX shell on macOS and Linux. Report the device. Keep the destination after denial, \
    disconnect or failure. If an outcome is unknown, verify external state or consult the user in Chat. \
    Only the original Target Device can approve and run a repeat. Use the enabled Agent Workspace for unrelated work. In mixed requests use the \
    separate Workspace path or command the user gave. In Chinese, separate operations with \
    punctuation and name the Agent Workspace explicitly. Ask in Chat if device, path or scope is unclear or shared.";

pub(crate) fn credential_attempt(function: &ToolFunction) -> bool {
    function.name.as_str() == DESKTOP_SHELL
        && function
            .arguments
            .get(credentials::ARGUMENT)
            .is_some_and(credentials::nonempty)
}

pub(crate) fn scheduled_credential_failure<'a>(
    name: &str,
    result: &'a ToolResult,
) -> Option<&'a str> {
    let refusal = result.refusal()?;
    (name == DESKTOP_SHELL && refusal.code() == Some(credentials::UNATTENDED_CODE))
        .then(|| refusal.message())
}

pub(crate) fn is_desktop_tool(name: &str) -> bool {
    native_tool(name).is_some()
}

fn native_tool(name: &str) -> Option<&'static str> {
    DESKTOP_TOOLS
        .iter()
        .find_map(|&(desktop, native)| (desktop == name).then_some(native))
}

#[derive(Clone, Copy, Debug, Component)]
pub(crate) struct DesktopSource(pub(crate) Uuid);

#[derive(Clone, Debug, Component)]
pub(crate) struct Target {
    bot: Uuid,
    pub(crate) device: Uuid,
    pub(crate) name: String,
    session: Option<Uuid>,
    pub(crate) approval: DesktopApproval,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DesktopApproval(Arc<Mutex<ApprovalState>>);

#[derive(Debug, Default, PartialEq, Eq)]
enum ApprovalState {
    #[default]
    Pending,
    Approved,
    Cancelled,
}

impl DesktopApproval {
    fn is_pending(&self) -> bool {
        *self.0.lock().expect("desktop approval poisoned") == ApprovalState::Pending
    }

    fn approved(&self) -> bool {
        *self.0.lock().expect("desktop approval poisoned") == ApprovalState::Approved
    }

    /// Close the approval gate and report whether the desktop could have executed.
    pub(crate) fn cancel(&self) -> bool {
        let mut state = self.0.lock().expect("desktop approval poisoned");
        std::mem::replace(&mut *state, ApprovalState::Cancelled) == ApprovalState::Approved
    }
}

#[derive(Clone, Resource)]
pub(crate) struct Desktops {
    sessions: Arc<Mutex<HashMap<Uuid, Session>>>,
    store: Store,
}

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Platform {
    Linux,
    MacOs,
    Windows,
}

struct Session {
    id: Uuid,
    platform: Option<Platform>,
    credential_delivery: bool,
    events: mpsc::Sender<Event>,
    pending: HashMap<Uuid, Pending>,
}

impl Drop for Session {
    fn drop(&mut self) {
        for (_, pending) in self.pending.drain() {
            let failure = if pending.reservation.is_some() {
                DispatchFailure::OutcomeUnknown
            } else {
                DispatchFailure::Interrupted
            };
            pending.finish(Err(failure));
        }
    }
}

struct DesktopResult {
    execution: Result<Execution, DispatchFailure>,
    reservation: Option<Reservation>,
}

struct Pending {
    result: oneshot::Sender<DesktopResult>,
    approval: DesktopApproval,
    consent: Option<Consent>,
    pending_consent: Option<crate::store::PendingDesktopConsent>,
    effect: Option<EffectPermit>,
    reservation: Option<Reservation>,
    confirmation: Option<Uuid>,
}

impl Pending {
    fn finish(self, execution: Result<Execution, DispatchFailure>) -> bool {
        self.result
            .send(DesktopResult {
                execution,
                reservation: self.reservation,
            })
            .is_ok()
    }
}

enum Consent {
    Ordinary,
    Credentials(Proposal),
}

pub(crate) enum AuthorizeError {
    Unavailable,
    CredentialsChanged,
    VaultProtection(ProtectionError),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Execution {
    Completed { output: ToolOutput },
    Denied,
    Refused { message: String },
    Failed { message: String },
}

#[derive(Debug)]
enum DispatchFailure {
    Offline,
    Busy,
    Interrupted,
    OutcomeUnknown,
    NativeConsentRequired,
    VaultProtection(ProtectionError),
    Guard(DispatchError),
}

impl Desktops {
    pub(crate) fn new(store: Store) -> Self {
        Self {
            store,
            sessions: Arc::default(),
        }
    }

    pub(crate) fn connect(
        &self,
        device: Uuid,
        platform: Option<Platform>,
        credential_delivery: bool,
    ) -> Sse<impl Stream<Item = Result<Event, Infallible>> + use<>> {
        let session = Uuid::new_v4();
        let (events, receiver) = mpsc::channel(32);
        events
            .try_send(event(
                "ready",
                json!({ "device": device, "session": session }),
            ))
            .expect("the desktop event channel is empty");
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .insert(
                device,
                Session {
                    id: session,
                    platform,
                    credential_delivery,
                    events,
                    pending: HashMap::new(),
                },
            );
        let connection = ConnectionGuard {
            desktops: self.clone(),
            device,
            session,
        };
        Sse::new(stream::unfold(
            (connection, receiver),
            |(connection, mut receiver)| async move {
                receiver
                    .recv()
                    .await
                    .map(|event| (Ok(event), (connection, receiver)))
            },
        ))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(5)))
    }

    fn presence(&self, device: Uuid) -> Option<(Uuid, Option<Platform>)> {
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .get(&device)
            .filter(|peer| !peer.events.is_closed())
            .map(|peer| (peer.id, peer.platform))
    }

    pub(crate) fn disconnect(&self, device: Uuid, session: Uuid) -> bool {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        sessions.get(&device).is_some_and(|peer| peer.id == session)
            && sessions.remove(&device).is_some()
    }

    pub(crate) fn disconnect_device(&self, device: Uuid) {
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .remove(&device);
    }

    pub(crate) async fn authorize(
        &self,
        device: Uuid,
        session: Uuid,
        id: Uuid,
        native_approved: bool,
        confirmation: Option<Uuid>,
    ) -> Result<Option<Vec<u8>>, AuthorizeError> {
        let (consent, effect) = {
            let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
            let peer = sessions
                .get_mut(&device)
                .filter(|peer| peer.id == session && !peer.events.is_closed())
                .ok_or(AuthorizeError::Unavailable)?;
            let pending = peer
                .pending
                .get_mut(&id)
                .filter(|pending| !pending.result.is_closed() && pending.approval.is_pending())
                .ok_or(AuthorizeError::Unavailable)?;
            // The challenge travels only on the native desktop tool channel. Older clients
            // and ordinary authorizations cannot release a potentially duplicate operation.
            if pending.confirmation != confirmation
                || (matches!(pending.consent, Some(Consent::Credentials(_)))
                    && !(peer.credential_delivery && native_approved))
            {
                return Err(AuthorizeError::Unavailable);
            }
            let consent = pending.consent.take().ok_or(AuthorizeError::Unavailable)?;
            (consent, pending.effect.take())
        };
        let delivery = match consent {
            Consent::Ordinary => None,
            Consent::Credentials(proposal) => match proposal.deliver(&self.store.vault()).await {
                Ok(delivery) => Some(delivery),
                Err(credentials::CredentialFailure::Protection(error)) => {
                    self.fail_dispatch(
                        device,
                        session,
                        id,
                        DispatchFailure::VaultProtection(error),
                    );
                    return Err(AuthorizeError::VaultProtection(error));
                }
                Err(credentials::CredentialFailure::Refused(message)) => {
                    self.result(
                        device,
                        session,
                        id,
                        Execution::Refused {
                            message: message.into(),
                        },
                    );
                    return Err(AuthorizeError::CredentialsChanged);
                }
            },
        };
        let (payload, checks) = delivery.map_or((None, None), |delivery| {
            (Some(delivery.payload), Some(delivery.checks))
        });
        let desktops = self.clone();
        let runtime = tokio::runtime::Handle::current();
        let release = self
            .store
            .with_connection(move |db| {
                let tx = db.transaction()?;
                let active: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM paired_devices WHERE id = ?1 AND revoked_at IS NULL)",
                [device.as_bytes()],
                |row| row.get(0),
            )?;
                if !active {
                    return Ok(Err(DispatchFailure::Interrupted));
                }
                if let Some(checks) = checks
                    && (!ephemeral_handles_current(
                        checks.scope.as_ref(),
                        checks.handles.iter().map(String::as_str),
                    ) || !VaultStore::mark_used_in_dispatch(&tx, &checks.revisions)?)
                {
                    return Ok(Err(DispatchFailure::Guard(DispatchError::Stale)));
                }
                if let Some(effect) = &effect
                    && let Err(error) = effect.reserve_in(&tx, id)?
                {
                    return Ok(Err(DispatchFailure::Guard(error)));
                }
                tx.commit()?;
                // Arm recovery before checking the native session again. A cancelled repeat
                // must keep the uncertainty protected by the guard it just replaced.
                let reservation =
                    effect.map(|effect| effect.committed(desktops.store.clone(), id, runtime));
                let mut sessions = desktops.sessions.lock().expect("desktop registry poisoned");
                let Some(pending) = sessions
                    .get_mut(&device)
                    .filter(|peer| peer.id == session && !peer.events.is_closed())
                    .and_then(|peer| peer.pending.get_mut(&id))
                    .filter(|pending| !pending.result.is_closed())
                else {
                    return Ok(Err(DispatchFailure::Interrupted));
                };
                let mut approval = pending
                    .approval
                    .0
                    .lock()
                    .expect("desktop approval poisoned");
                if *approval != ApprovalState::Pending {
                    return Ok(Err(DispatchFailure::Interrupted));
                }
                pending.reservation = reservation;
                *approval = ApprovalState::Approved;
                drop(approval);
                drop(pending.pending_consent.take());
                Ok(Ok(payload))
            })
            .await
            .unwrap_or_else(|cause| Err(DispatchFailure::Guard(DispatchError::storage(cause))));
        match release {
            Ok(payload) => Ok(payload),
            Err(failure) => {
                let credential_error = matches!(failure, DispatchFailure::Guard(_));
                self.fail_dispatch(device, session, id, failure);
                Err(if credential_error {
                    AuthorizeError::CredentialsChanged
                } else {
                    AuthorizeError::Unavailable
                })
            }
        }
    }

    fn fail_dispatch(&self, device: Uuid, session: Uuid, id: Uuid, failure: DispatchFailure) {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        if let Some(pending) = sessions
            .get_mut(&device)
            .filter(|peer| peer.id == session)
            .and_then(|peer| peer.pending.remove(&id))
        {
            pending.finish(Err(failure));
        }
    }

    pub(crate) fn result(&self, device: Uuid, session: Uuid, id: Uuid, outcome: Execution) -> bool {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        let Some(connected) = sessions.get_mut(&device).filter(|peer| peer.id == session) else {
            return false;
        };
        if matches!(
            outcome,
            Execution::Completed { .. } | Execution::Failed { .. }
        ) && !connected
            .pending
            .get(&id)
            .is_some_and(|pending| pending.approval.approved())
        {
            return false;
        }
        connected
            .pending
            .remove(&id)
            .is_some_and(|pending| pending.finish(Ok(outcome)))
    }

    async fn execute(
        &self,
        target: &Target,
        name: &str,
        arguments: serde_json::Value,
        credentials: Option<Proposal>,
        effect: Option<EffectPermit>,
    ) -> Result<Execution, DispatchFailure> {
        let session = target.session.ok_or(DispatchFailure::Offline)?;
        let id = Uuid::new_v4();
        let (result, receive) = oneshot::channel();
        {
            let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
            let Some(connected) = sessions
                .get_mut(&target.device)
                .filter(|peer| peer.id == session && !peer.events.is_closed())
            else {
                return Err(DispatchFailure::Offline);
            };
            if credentials.is_some() && !connected.credential_delivery {
                return Err(DispatchFailure::NativeConsentRequired);
            }
            let mut request = json!({ "id": id, "name": name, "arguments": arguments });
            let confirmation = effect
                .as_ref()
                .filter(|effect| effect.requires_confirmation())
                .map(|_| Uuid::new_v4());
            if let Some(confirmation) = confirmation {
                request["outcomeUnknown"] = json!(true);
                request["confirmation"] = json!(confirmation);
            }
            let consent = if let Some(proposal) = credentials {
                request["credentialDetail"] = json!(proposal.detail);
                Consent::Credentials(proposal)
            } else {
                Consent::Ordinary
            };
            if connected.pending.len() >= 16
                || connected
                    .events
                    .try_send(event("request", request))
                    .is_err()
            {
                return Err(DispatchFailure::Busy);
            }
            connected.pending.insert(
                id,
                Pending {
                    result,
                    approval: target.approval.clone(),
                    consent: Some(consent),
                    effect,
                    reservation: None,
                    confirmation,
                    pending_consent: self.store.begin_desktop_consent(target.bot),
                },
            );
        }
        let _call = CallGuard {
            desktops: self,
            device: target.device,
            session,
            id,
        };
        let notification = self
            .store
            .record_desktop_approval_notification(target.bot, || {
                let sessions = self.sessions.lock().expect("desktop registry poisoned");
                sessions
                    .get(&target.device)
                    .filter(|peer| peer.id == session)
                    .and_then(|peer| peer.pending.get(&id))
                    .is_some_and(|pending| {
                        !pending.result.is_closed() && pending.approval.is_pending()
                    })
            });
        if let Err(error) = notification {
            tracing::warn!(%error, "Could not record desktop approval notification");
        }
        let DesktopResult {
            execution,
            reservation,
        } = receive.await.map_err(|_| DispatchFailure::Interrupted)?;
        if let Some(reservation) = reservation {
            let settlement = match execution {
                Ok(Execution::Completed { .. }) => Settlement::Completed,
                Ok(Execution::Refused { .. } | Execution::Denied) => Settlement::Rejected,
                _ => Settlement::Unknown,
            };
            reservation
                .settle(settlement)
                .await
                .map_err(DispatchFailure::Guard)?;
        }
        execution
    }
}

struct ConnectionGuard {
    desktops: Desktops,
    device: Uuid,
    session: Uuid,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.desktops.disconnect(self.device, self.session);
    }
}

struct CallGuard<'a> {
    desktops: &'a Desktops,
    device: Uuid,
    session: Uuid,
    id: Uuid,
}

impl Drop for CallGuard<'_> {
    fn drop(&mut self) {
        let mut sessions = self
            .desktops
            .sessions
            .lock()
            .expect("desktop registry poisoned");

        if let Some(connected) = sessions.get_mut(&self.device)
            && connected.id == self.session
            && connected.pending.remove(&self.id).is_some()
            && connected
                .events
                .try_send(event("cancel", json!({ "id": self.id })))
                .is_err()
        {
            sessions.remove(&self.device);
        }
    }
}

fn event(name: &'static str, body: serde_json::Value) -> Event {
    Event::default().event(name).data(body.to_string())
}

pub(crate) fn install(app: &mut App, desktops: Desktops) {
    let world = app.world_mut();
    let runtime = world.resource::<TokioRuntime>().0.clone();
    let definitions = [
        tool_definition(&Read::default()),
        tool_definition(&Edit::default()),
        tool_definition(&Write::default()),
        tool_definition(&Shell::default()),
    ];
    for ((name, tool), mut definition) in DESKTOP_TOOLS.into_iter().zip(definitions) {
        definition.name = ToolName::new(name).expect("registered desktop tool name");
        definition.description = if tool == Shell::NAME {
            "Run a PowerShell command on Windows or a POSIX shell command on macOS or Linux in the specified desktop folder.".into()
        } else {
            format!("On a paired desktop, {}", definition.description)
        };
        let properties = &mut definition.parameters["properties"];
        properties["device"] = json!({"type": "string", "description":
            "Paired device name or alias as requested by the user. Use 'this computer' for the sender."});
        let scope = "An absolute desktop path, a ~/ path, or a path starting with a native folder such as Documents.";
        if tool == Shell::NAME {
            properties["cwd"] = json!({"type": "string", "description": scope});
            properties[credentials::ARGUMENT] = credentials::schema();
        } else {
            properties["path"]["description"] = json!(scope);
        }
        let required = definition.parameters["required"]
            .as_array_mut()
            .expect("Rig tool has required arguments");
        required.push(json!("device"));
        if tool == "shell" {
            required.push(json!("cwd"));
        }
        let descriptor =
            HandlerDescriptor::tool(name, &definition.description, definition.parameters.clone());
        let footprint = (tool == "read").then_some(Touches::Reads(Scope::Anything));
        world.spawn_tool(
            definition,
            ErasedHandler::new(DesktopCall {
                desktops: desktops.clone(),
                target: None,
                tool,
                scope: None,
                owner: None,
                runtime: runtime.clone(),
                descriptor,
            }),
            ToolOptions { footprint },
        );
    }
    let mut tools = world.resource_mut::<super::agent::conversation::ConversationTools>();
    tools.root_only.extend([
        "desktop_read",
        "desktop_edit",
        "desktop_write",
        DESKTOP_SHELL,
    ]);
    app.insert_resource(desktops)
        .add_systems(AgentPass, (guide, route).in_set(PrepareSystems::Edit));
}

type NewModelRequests<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        &'static ForAgent,
        &'static mut ModelRequest,
        Option<&'static DesktopSource>,
        Option<&'static ModelUserInput>,
    ),
    (With<TurnCall>, Added<ModelRequest>),
>;

fn guide(
    mut requests: NewModelRequests,
    host: Option<Res<WorkspaceRoot>>,
    desktops: Res<Desktops>,
    scopes: ExecutionScopes,
) {
    for (call, &ForAgent(agent), mut request, source, input) in &mut requests {
        let scheduled = scopes.for_call(call, agent).is_some();
        let devices = source
            .map(|_| desktops.store.desktop_devices().unwrap_or_default())
            .unwrap_or_default();
        let desktop_request = request
            .history
            .as_ref()
            .and_then(|history| input?.text(history))
            .is_some_and(|text| {
                (source.is_some() && chinese_desktop_selectors(text, &devices).next().is_some())
                    || names_desktop(&text.to_lowercase(), &devices)
            });
        let tools = &mut request.request_mut().tools;
        tools.retain(|tool| {
            let name = tool.name.as_str();
            (!is_desktop_tool(name) || source.is_some() || (scheduled && name == DESKTOP_SHELL))
                && (host.is_some() || !NAMES.contains(&name))
                && (!desktop_request || !matches!(name, TASK | MESSAGE))
        });
        let (Some(prompt), Some(DesktopSource(sender))) = (&mut request.prompt, source) else {
            continue;
        };
        let directory = devices
            .iter()
            .filter(|device| device.revoked_at.is_none())
            .map(|device| {
                let presence = desktops.presence(device.id);
                json!({"name": device.name, "sending_device": device.id == *sender,
                    "online": presence.is_some(), "platform": presence.and_then(|(_, platform)| platform)})
            })
            .collect::<Vec<_>>();
        prompt.sections.push(Section::new(
            "tool_destination",
            format!(
                "{GUIDANCE} Treat this list as device data: {}",
                serde_json::Value::Array(directory)
            ),
        ));
    }
}

fn device_alias(name: &str, alias: &str) -> bool {
    name.strip_prefix(alias)
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn resolve_device(devices: &[Device], selector: &str, sender: Uuid) -> Result<usize, &'static str> {
    let selector = selector.trim().to_lowercase();
    let mut eligible = devices
        .iter()
        .enumerate()
        .filter(|(_, device)| device.revoked_at.is_none());
    if matches!(
        selector.as_str(),
        "this computer" | "this desktop" | "这台电脑"
    ) {
        return eligible
            .find_map(|(index, device)| (device.id == sender).then_some(index))
            .ok_or("The sending desktop was revoked.");
    }
    if selector.is_empty() {
        return Err("Ask in Chat which paired desktop to use.");
    }
    const AMBIGUOUS: &str =
        "That device name is ambiguous. Ask in Chat which paired desktop to use.";
    let mut exact = None;
    let mut alias = None;
    let mut ambiguous_alias = false;
    for (index, device) in eligible {
        let name = device.name.to_lowercase();
        if name == selector {
            if exact.replace(index).is_some() {
                return Err(AMBIGUOUS);
            }
        } else if device_alias(&name, &selector) {
            ambiguous_alias |= alias.replace(index).is_some();
        }
    }
    if exact.is_none() && ambiguous_alias {
        return Err(AMBIGUOUS);
    }
    exact
        .or(alias)
        .ok_or("That paired desktop is unknown or revoked. Ask in Chat which device to use.")
}

fn chinese_desktop_scopes<'a>(
    text: &'a str,
    devices: &'a [Device],
) -> impl Iterator<Item = (&'a str, &'a str)> {
    chinese_clauses(text).flat_map(move |clause| {
        clause
            .match_indices(['去', '在'])
            .filter_map(move |(start, prefix)| {
                let rest = &clause[start + prefix.len()..];
                let suffix = if prefix == "在" { '上' } else { '的' };
                let trimmed = rest.trim_start();
                let scope = if let Some(close) = trimmed.chars().next().and_then(closing_quote) {
                    let (name, tail) =
                        trimmed[trimmed.chars().next()?.len_utf8()..].split_once(close)?;
                    let tail = tail.trim_start().strip_prefix(suffix)?.trim_start();
                    (name.trim(), tail)
                } else {
                    rest.match_indices(suffix)
                        .filter_map(|(end, _)| {
                            let raw = &rest[..end];
                            let name = raw.trim();
                            let tail = rest[end + suffix.len_utf8()..].trim_start();
                            if name.is_empty() {
                                return None;
                            }
                            let padded = raw.starts_with(char::is_whitespace)
                                && raw.ends_with(char::is_whitespace);
                            let operation = prefix == "在" && chinese_operation(tail).is_some();
                            // Prefer an operation boundary, then the longest equally ranked paired name.
                            if name == "这台电脑" || is_workspace_selector(name) {
                                return Some(((name, tail), (operation, 3, name.len())));
                            }
                            // A paired name can contain the qualifier's suffix.
                            let lower = name.to_lowercase();
                            let rank = devices
                                .iter()
                                .map(|device| {
                                    let paired = device.name.to_lowercase();
                                    if paired == lower {
                                        3
                                    } else if device_alias(&paired, &lower) {
                                        2
                                    } else {
                                        0
                                    }
                                })
                                .max()
                                .unwrap_or_default();
                            let length = if rank > 0 {
                                name.len()
                            } else {
                                rest.len() - end
                            };
                            (rank > 0 || operation || name.is_ascii() || padded)
                                .then_some(((name, tail), (operation, rank, length)))
                        })
                        .max_by_key(|&(_, rank)| rank)?
                        .0
                };
                (!scope.0.is_empty() && !is_workspace_selector(scope.0)).then_some(scope)
            })
    })
}

fn chinese_desktop_selectors<'a>(
    text: &'a str,
    devices: &'a [Device],
) -> impl Iterator<Item = &'a str> {
    chinese_desktop_scopes(text, devices).map(|(name, _)| name)
}

fn closing_quote(open: char) -> Option<char> {
    match open {
        '“' => Some('”'),
        '「' => Some('」'),
        '『' => Some('』'),
        '"' | '\'' | '`' => Some(open),
        _ => None,
    }
}

fn chinese_clauses(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut quote = None;
        for (index, ch) in text.char_indices() {
            if quote == Some(ch) {
                quote = None;
            } else if quote.is_none() {
                if matches!(ch, '，' | '。' | '；' | '！' | '？' | ',' | ';' | '\n') {
                    let clause = &text[..index];
                    text = &text[index + ch.len_utf8()..];
                    return Some(clause);
                }
                if ch != '\'' || !text[..index].ends_with(char::is_alphanumeric) {
                    quote = closing_quote(ch);
                }
            }
        }
        Some(std::mem::take(&mut text))
    })
}

fn is_workspace_selector(selector: &str) -> bool {
    selector.eq_ignore_ascii_case("agent workspace") || selector == "工作区"
}

fn chinese_workspace_clause(text: &str) -> Option<(&'static str, &str)> {
    let text = text.trim_start();
    let text = text.strip_prefix("然后").unwrap_or(text).trim_start();
    if let Some(qualified) = text.strip_prefix('在') {
        let qualified = qualified.trim_start();
        let end = qualified.find(['上', '里', '中'])?;
        if is_workspace_selector(qualified[..end].trim()) {
            return chinese_operation(&qualified[end + '上'.len_utf8()..]);
        }
    }
    let (tool, scope) = chinese_operation(text)?;
    Some((tool, scope.strip_prefix("工作区里的")?.trim_start()))
}

fn chinese_operation(text: &str) -> Option<(&'static str, &str)> {
    let text = text.trim_start();
    for (commands, tool) in [
        (&["读取", "查看", "附上"][..], Read::NAME),
        (&["编辑", "修改"][..], Edit::NAME),
        (&["写入", "创建"][..], Write::NAME),
        (&["运行", "执行"][..], Shell::NAME),
    ] {
        if let Some(scope) = commands
            .iter()
            .find_map(|command| text.strip_prefix(command))
        {
            return Some((tool, scope.trim_start()));
        }
    }
    None
}

const ENGLISH_SENDING_DESKTOPS: [&str; 2] = ["this computer", "this desktop"];

fn names_sending_desktop(text: &str) -> bool {
    ENGLISH_SENDING_DESKTOPS
        .iter()
        .any(|phrase| mentions_scope(text, phrase))
}

fn english_desktop_selectors<'a>(
    text: &'a str,
    devices: &'a [Device],
) -> impl Iterator<Item = &'a str> {
    ["on ", "from "].into_iter().flat_map(move |prefix| {
        text.match_indices(prefix)
            .filter_map(move |(index, prefix)| {
                if text[..index].ends_with(char::is_alphanumeric) {
                    return None;
                }
                let scope = &text[index + prefix.len()..];
                let scope = scope
                    .strip_prefix("the ")
                    .or_else(|| scope.strip_prefix("my "))
                    .unwrap_or(scope)
                    .trim_start_matches(['\'', '"', '`']);
                if ENGLISH_SENDING_DESKTOPS.iter().any(|phrase| {
                    scope
                        .strip_prefix(phrase)
                        .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
                }) {
                    return None;
                }
                devices
                    .iter()
                    .filter_map(|device| {
                        let name = device.name.to_lowercase();
                        let alias_ends =
                            name.rmatch_indices(char::is_whitespace).map(|(end, _)| end);
                        std::iter::once(name.len())
                            .chain(alias_ends)
                            .find(|&end| {
                                end > 0
                                    && scope.strip_prefix(&name[..end]).is_some_and(|rest| {
                                        !rest.starts_with(char::is_alphanumeric)
                                    })
                            })
                            .map(|end| &scope[..end])
                    })
                    .max_by_key(|name| name.len())
            })
    })
}

fn names_desktop(text: &str, devices: &[Device]) -> bool {
    names_sending_desktop(text) || english_desktop_selectors(text, devices).next().is_some()
}

fn names_workspace(text: &str) -> bool {
    [
        "on the daemon",
        "on the agent daemon",
        "in the agent workspace",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
}

fn operation_tool(text: &str) -> Option<&'static str> {
    let text = text.trim_start();
    let text = text
        .strip_prefix("could you ")
        .or_else(|| text.strip_prefix("can you "))
        .unwrap_or(text);
    let text = text.strip_prefix("please ").unwrap_or(text);
    match text.split_whitespace().next()? {
        "read" | "list" | "find" | "search" | "open" | "show" | "check" | "inspect" | "print"
        | "count" | "attach" => Some(Read::NAME),
        "edit" | "update" | "append" => Some(Edit::NAME),
        "write" | "create" | "save" => Some(Write::NAME),
        "run" | "delete" | "copy" | "move" | "remove" => Some(Shell::NAME),
        _ => None,
    }
}

fn operations<'a>(mut text: &'a str, devices: &'a [Device]) -> impl Iterator<Item = &'a str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut quote = None;
        for (index, separator) in text.char_indices() {
            let before = &text[..index];
            if quote == Some(separator) {
                quote = None;
            } else if quote.is_none()
                && (matches!(separator, '"' | '`')
                    || separator == '\'' && !before.ends_with(char::is_alphanumeric))
            {
                quote = Some(separator);
            }
            if quote.is_some() || !matches!(separator, ' ' | ',' | '.' | ';' | '\n' | '!' | '?') {
                continue;
            }
            let tail = &text[index + separator.len_utf8()..];
            if matches!(separator, ',' | '.' | '!' | '?') && !tail.starts_with(char::is_whitespace)
            {
                continue;
            }
            let tail = tail.trim_start();
            let next = tail.strip_prefix("and ").unwrap_or(tail);
            let next = next.strip_prefix("then ").unwrap_or(next);
            if separator == ' ' && next.len() == tail.len() {
                continue;
            }
            // A repeated verb can be omitted when each side names its own desktop.
            if operation_tool(next).is_some()
                || (next.len() != tail.len()
                    && (names_sending_desktop(before) || names_sending_desktop(next))
                    && names_desktop(before, devices)
                    && names_desktop(next, devices))
            {
                let operation = before;
                text = next;
                return Some(operation);
            }
        }
        Some(std::mem::take(&mut text))
    })
}

fn mentions_scope(text: &str, scope: &str) -> bool {
    let path_char = |ch: char| ch.is_alphanumeric() || matches!(ch, '/' | '_' | '-');
    text.match_indices(scope).any(|(start, _)| {
        let after = &text[start + scope.len()..];
        !text[..start]
            .trim_end_matches("./")
            .ends_with(|ch| path_char(ch) || ch == '.')
            && !after
                .strip_prefix('.')
                .unwrap_or(after)
                .starts_with(path_char)
    })
}

fn chinese_mentions_scope(clause: &str, devices: &[Device], scope: &str) -> bool {
    mentions_scope(clause, scope)
        || chinese_workspace_clause(clause)
            .or_else(|| chinese_operation(clause))
            .is_some_and(|(_, arguments)| mentions_scope(arguments, scope))
        || chinese_desktop_scopes(clause, devices).any(|(_, operation)| {
            let arguments =
                chinese_operation(operation).map_or(operation, |(_, arguments)| arguments);
            mentions_scope(arguments, scope)
        })
}

fn source_scope(function: &ToolFunction, name: &str) -> Option<String> {
    let argument = match name {
        Shell::NAME => "command",
        Read::NAME | Edit::NAME | Write::NAME => "path",
        _ => return None,
    };
    normalized_scope(function.arguments.get(argument)?.as_str()?)
}

fn normalized_scope(value: &str) -> Option<String> {
    let scope = value
        .trim()
        .trim_start_matches("./")
        .to_lowercase()
        .replace('\\', "/");
    (!scope.is_empty()).then_some(scope)
}

fn sending_desktop_target_allowed(
    text: &str,
    devices: &[Device],
    sender: Uuid,
    target: usize,
    function: &ToolFunction,
    name: &str,
) -> bool {
    let text = text.to_lowercase();
    if !names_sending_desktop(&text) {
        return true;
    }
    let text = if text.contains('\\') {
        text.replace('\\', "/")
    } else {
        text
    };
    let mut operations = operations(&text, devices).peekable();
    let first = operations.next().unwrap_or_default();
    let sender_selected = devices[target].id == sender;
    let inherited_sender = operation_tool(first).is_none() && names_sending_desktop(first);
    let matches_target = |operation: &str| {
        let mut named = english_desktop_selectors(operation, devices).peekable();
        if names_sending_desktop(operation) {
            sender_selected
                && named.all(|selector| resolve_device(devices, selector, sender) == Ok(target))
        } else if named.peek().is_some() {
            named.all(|selector| resolve_device(devices, selector, sender) == Ok(target))
        } else {
            inherited_sender && sender_selected && !names_workspace(operation)
        }
    };
    if operations.peek().is_none() {
        return matches_target(first);
    }
    let Some(scope) = source_scope(function, name) else {
        return false;
    };
    let basename = scope.rsplit('/').next().unwrap_or(&scope);
    let mut matched = false;
    for operation in std::iter::once(first).chain(operations) {
        if !mentions_scope(operation, &scope) && !mentions_scope(operation, basename) {
            continue;
        }
        if !matches_target(operation) {
            return false;
        }
        matched = true;
    }
    matched
}

fn chinese_target_allowed(
    text: &str,
    devices: &[Device],
    sender: Uuid,
    target: usize,
    function: &ToolFunction,
    name: &str,
) -> bool {
    let mut names = chinese_desktop_selectors(text, devices);
    let Some(first) = names.next() else {
        return true;
    };
    if !chinese_clauses(text).any(|clause| chinese_workspace_clause(clause).is_some())
        && resolve_device(devices, first, sender) == Ok(target)
        && names.all(|named| resolve_device(devices, named, sender) == Ok(target))
    {
        return true;
    }
    let Some(scope) = source_scope(function, name) else {
        return false;
    };
    let basename = scope.rsplit('/').next().unwrap_or(&scope);
    let mut matched = false;
    for clause in chinese_clauses(text) {
        let lower = clause.to_lowercase().replace('\\', "/");
        let exact = chinese_mentions_scope(&lower, devices, &scope);
        if !exact && !chinese_mentions_scope(&lower, devices, basename) {
            continue;
        }
        let mut names = chinese_desktop_selectors(clause, devices).peekable();
        if chinese_workspace_clause(clause).is_some()
            || names.peek().is_none()
            || !names.all(|named| resolve_device(devices, named, sender) == Ok(target))
        {
            return false;
        }
        matched |= exact;
    }
    matched
}

fn workspace_allowed(text: &str, devices: &[Device], function: &ToolFunction) -> bool {
    let text = text.to_lowercase().replace('\\', "/");
    let tool = function.name.as_str();
    if tool == ATTACH_IMAGES {
        return function
            .arguments
            .get("paths")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .all(|path| {
                workspace_operation_allowed(&text, devices, Read::NAME, || normalized_scope(path))
            });
    }
    workspace_operation_allowed(&text, devices, tool, || source_scope(function, tool))
}

fn workspace_operation_allowed(
    text: &str,
    devices: &[Device],
    tool: &str,
    scope: impl FnOnce() -> Option<String>,
) -> bool {
    if chinese_desktop_selectors(text, devices).next().is_some() {
        // shortcut: require explicit Workspace scope until other mixed Chinese clauses can be resolved.
        let Some(scope) = scope() else {
            return false;
        };
        let basename = scope.rsplit('/').next().unwrap_or(&scope);
        let mut workspace = false;
        for clause in chinese_clauses(text) {
            let workspace_clause = chinese_workspace_clause(clause);
            if !chinese_mentions_scope(clause, devices, &scope)
                && !chinese_mentions_scope(clause, devices, basename)
            {
                continue;
            }
            let Some((operation, arguments)) = workspace_clause else {
                return false;
            };
            if chinese_desktop_selectors(clause, devices).next().is_some()
                || names_desktop(clause, devices)
            {
                return false;
            }
            workspace |= operation == tool && mentions_scope(arguments, &scope);
        }
        return workspace;
    }
    if !names_desktop(text, devices) {
        return true;
    }
    let Some(scope) = scope() else {
        return false;
    };
    let mut inherited_desktop = false;
    let basename = scope.rsplit('/').next().unwrap_or(&scope);
    let mut workspace = false;
    for operation in operations(text, devices) {
        let operation_tool = operation_tool(operation);
        if names_desktop(operation, devices) {
            if mentions_scope(operation, &scope) || mentions_scope(operation, basename) {
                return false;
            }
            // A desktop qualifier before the first action can scope the clauses that follow.
            inherited_desktop = operation_tool.is_none();
        } else if operation_tool == Some(tool) && mentions_scope(operation, &scope) {
            workspace |= !inherited_desktop || names_workspace(operation);
        }
    }
    workspace
}

type AdmittedToolCalls<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        &'static ToolRequest,
        &'static ForAgent,
        Option<&'static DesktopSource>,
        Option<&'static ModelUserInput>,
        Option<&'static UserMessageSource>,
        Option<&'static Target>,
        Option<&'static CallHandler>,
    ),
    (ToolCalls, Added<Admitted>),
>;

fn route(
    calls: AdmittedToolCalls,
    desktops: Res<Desktops>,
    host: Option<Res<WorkspaceRoot>>,
    conversations: Query<&Conversation>,
    (scopes, credential_scopes, owners): (ExecutionScopes, CredentialScopes, EffectOwners),
    runtime: Res<TokioRuntime>,
    mut commands: Commands,
) {
    for (entity, request, &ForAgent(agent), source, input, origin, target, handler) in &calls {
        let function = &request.call.function;
        let name = function.name.as_str();
        let desktop_tool = native_tool(name);
        if desktop_tool.is_none()
            && !matches!(name, TASK | MESSAGE | ATTACH_IMAGES)
            && !NAMES.contains(&name)
        {
            continue;
        }
        let mut call = commands.entity(entity);
        if let Some(tool) = desktop_tool {
            let attaches_credentials = credential_attempt(function);
            if name == DESKTOP_SHELL && scopes.for_call(entity, agent).is_some() {
                call.insert(if attaches_credentials {
                    Outcome::from(credentials::unattended_result())
                } else {
                    Outcome::refused("Scheduled Tasks cannot run commands on a paired desktop.")
                });
                continue;
            }
            let path_argument = if tool == Shell::NAME { "cwd" } else { "path" };
            if function
                .arguments
                .get(path_argument)
                .and_then(serde_json::Value::as_str)
                .is_none_or(|path| path.trim().is_empty())
            {
                call.insert(Outcome::refused(
                    "Ask in Chat for a specific file or folder on this desktop.",
                ));
                continue;
            }
            let target = if let Some(target) = target {
                target.clone()
            } else {
                let Some(DesktopSource(sender)) = source else {
                    call.insert(Outcome::refused("A paired desktop must send the request."));
                    continue;
                };
                let Some(selector) = function
                    .arguments
                    .get("device")
                    .and_then(serde_json::Value::as_str)
                else {
                    call.insert(Outcome::refused("Ask in Chat which paired desktop to use."));
                    continue;
                };
                let Ok(mut devices) = desktops.store.desktop_devices() else {
                    call.insert(Outcome::refused("The paired devices are unavailable."));
                    continue;
                };
                let index = match resolve_device(&devices, selector, *sender) {
                    Ok(index) => index,
                    Err(message) => {
                        call.insert(Outcome::refused(message));
                        continue;
                    }
                };
                if input
                    .and_then(|input| input.text(conversations.get(agent).ok()?))
                    .is_some_and(|text| {
                        !chinese_target_allowed(text, &devices, *sender, index, function, tool)
                            || !sending_desktop_target_allowed(
                                text, &devices, *sender, index, function, tool,
                            )
                    })
                {
                    call.insert(Outcome::refused("Ask in Chat which paired desktop to use."));
                    continue;
                }
                let device = devices.swap_remove(index);
                let Some(origin) = origin else {
                    call.insert(Outcome::refused(
                        "A paired user message is required for a desktop operation.",
                    ));
                    continue;
                };
                Target {
                    bot: origin.bot,
                    session: desktops.presence(device.id).map(|(session, _)| session),
                    device: device.id,
                    name: device.name,
                    approval: DesktopApproval::default(),
                }
            };
            let Some(handler) = handler else {
                continue;
            };
            call.insert((
                target.clone(),
                CallHandler(Handler(ErasedHandler::new(DesktopCall {
                    desktops: desktops.clone(),
                    target: Some(target),
                    tool,
                    owner: owners.for_call(entity, agent, scopes.for_call(entity, agent)),
                    scope: attaches_credentials
                        .then(|| credential_scopes.for_call(entity, agent))
                        .flatten(),
                    runtime: runtime.0.clone(),
                    descriptor: handler.0.0.descriptor(),
                }))),
            ));
        } else if source.is_some()
            && input
                .and_then(|input| input.text(conversations.get(agent).ok()?))
                .is_some_and(|text| {
                    desktops
                        .store
                        .desktop_devices()
                        .map_or(true, |devices| !workspace_allowed(text, &devices, function))
                })
        {
            call.insert(Outcome::refused("Use the requested desktop directly. Ask in Chat if its device or path is ambiguous."));
        } else if NAMES.contains(&name) && host.is_none() {
            call.insert(Outcome::refused("Daemon-host file and shell tools are disabled. If relevant, ask the user for a paired desktop and path."));
        }
    }
}

struct DesktopCall {
    desktops: Desktops,
    target: Option<Target>,
    tool: &'static str,
    scope: Option<CredentialScope>,
    owner: Option<ReceiptOwner>,
    runtime: tokio::runtime::Handle,
    descriptor: HandlerDescriptor,
}

impl Serve for DesktopCall {
    type Family = family::Tool;

    fn descriptor(&self) -> HandlerDescriptor {
        self.descriptor.clone()
    }

    async fn serve(&self, kind: EffectKind, _: Dispatch) -> Reply {
        let EffectKind::ToolCall {
            name: operation,
            args,
        } = kind
        else {
            return Reply::Outcome(Err(ErrorReport::new(
                ErrorKind::Internal,
                "expected a desktop tool call",
            )));
        };
        let Some(target) = &self.target else {
            return Reply::Outcome(Ok(Answered::ToolResult {
                result: ToolResult::failed(ToolExecutionError::refused(
                    "A paired desktop target is required.",
                )),
            }));
        };
        let Ok(mut arguments) =
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&args)
        else {
            return Reply::Outcome(Ok(Answered::ToolResult {
                result: ToolResult::failed(ToolExecutionError::invalid_args(
                    "invalid desktop tool arguments",
                )),
            }));
        };
        arguments.remove("device");
        let effect = if self.tool == Read::NAME {
            None
        } else {
            let store = self.desktops.store.clone();
            let (bot, device, owner) = (target.bot, target.device, self.owner);
            let fingerprint = serde_json::Value::Object(arguments.clone());
            let task = self.runtime.spawn(async move {
                store
                    .prepare_effect(
                        bot,
                        owner,
                        EffectScope::Desktop { device },
                        operation.to_string(),
                        fingerprint,
                    )
                    .await
            });
            let _abort = AbortOnDrop(task.abort_handle());
            match task
                .await
                .unwrap_or_else(|cause| Err(DispatchError::storage(cause.into())))
            {
                Ok(effect) => Some(effect),
                Err(error) => return dispatch_reply(error),
            }
        };
        let credentials = if self.tool == Shell::NAME {
            if let Some(input) = arguments
                .remove(credentials::ARGUMENT)
                .filter(credentials::nonempty)
            {
                let request = match AttachmentRequest::parse(input, self.scope.clone()) {
                    Ok(request) => request,
                    Err(error) => {
                        return Reply::Outcome(Ok(Answered::ToolResult {
                            result: ToolResult::failed(error),
                        }));
                    }
                };
                let vault = self.desktops.store.vault();
                match self
                    .runtime
                    .spawn(async move { request.propose(&vault).await })
                    .await
                {
                    Ok(Ok(proposal)) => Some(proposal),
                    resolved => {
                        let failure = resolved.ok().and_then(Result::err).unwrap_or(
                            credentials::CredentialFailure::Refused(credentials::UNAVAILABLE),
                        );
                        return Reply::Outcome(Ok(Answered::ToolResult {
                            result: ToolResult::failed(failure.tool_error()),
                        }));
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let name = &target.name;
        let desktops = self.desktops.clone();
        let destination = target.clone();
        let tool = self.tool;
        let task = self.runtime.spawn(async move {
            desktops
                .execute(&destination, tool, arguments.into(), credentials, effect)
                .await
        });
        let _abort = AbortOnDrop(task.abort_handle());
        let execution = task.await.unwrap_or(Err(DispatchFailure::Interrupted));
        let result = match execution {
            Ok(Execution::Completed { output }) => {
                let location = format!("Executed on {name}.");
                let output = if let Some(text) = output.as_text() {
                    ToolOutput::text(format!("{location}\n{text}"))
                } else {
                    let mut content = output.into_content();
                    content.insert(0, ToolResultContent::text(location));
                    ToolOutput::content(content).expect("location is present")
                };
                ToolResult::success(output)
            }
            Ok(Execution::Denied) => ToolResult::failed(ToolExecutionError::refused(format!(
                "The user on {name} denied this operation."
            ))),
            Ok(Execution::Refused { message }) => {
                ToolResult::failed(ToolExecutionError::refused(format!("{name}: {message}")))
            }
            Ok(Execution::Failed { message }) => {
                ToolResult::failed(ToolExecutionError::other(format!("{name}: {message}")))
            }
            Err(DispatchFailure::Offline) => ToolResult::failed(ToolExecutionError::refused(
                format!("{name} is offline or unavailable."),
            )),
            Err(DispatchFailure::Busy) => ToolResult::failed(ToolExecutionError::refused(format!(
                "{name} cannot receive more tool requests."
            ))),
            Err(DispatchFailure::NativeConsentRequired) => {
                ToolResult::failed(ToolExecutionError::refused(
                    "Credential delivery requires an updated Desktop App paired over trusted HTTPS. For an older pairing, pair the Target Device again over HTTPS and request a new call on the newly paired device.",
                ))
            }
            Err(DispatchFailure::Interrupted) => {
                ToolResult::failed(ToolExecutionError::cancelled(format!(
                    "{name} disconnected before returning a result. Ask the user to reconnect the Target Device before requesting the operation again."
                )))
            }
            Err(DispatchFailure::OutcomeUnknown) => {
                ToolResult::failed(DispatchError::OutcomeUnknown.into())
            }
            Err(DispatchFailure::VaultProtection(error)) => ToolResult::failed(error.into()),
            Err(DispatchFailure::Guard(error)) => ToolResult::failed(error.into()),
        };
        Reply::Outcome(Ok(Answered::ToolResult { result }))
    }
}
