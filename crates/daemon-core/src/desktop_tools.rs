//! Live calls addressed to a single authenticated Target Device session.

pub mod credentials;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures::{Stream, stream};
use metheus_local_tools::{
    Access, AccessPoint, FileTools, ReadContent, Seen, Shell, ShellExit, Target,
};
use metheus_protocol::operation::Operation;
use metheus_protocol::target_device::ContentItem;
use metheus_protocol::target_device::{
    Call, Cancel, CredentialPayload, Execution, Platform, Presence, Ready, Request,
};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use self::credentials::Proposal;
use crate::ephemeral_credentials::ephemeral_handles_current;
use crate::store::Store;
use crate::store::recovery::dispatch::{DispatchError, EffectPermit, Reservation, Settlement};
use crate::store::vault::{ProtectionError, VaultStore};
use crate::stream_event::StreamEvent;

#[derive(Clone, Debug, Default)]
pub struct DesktopApproval {
    state: Arc<Mutex<ApprovalState>>,
    author: Option<Uuid>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum ApprovalState {
    #[default]
    Pending,
    Approved,
    Cancelled,
}

impl DesktopApproval {
    /// Bind the sending pairing to this call through native release.
    pub fn with_author(mut self, author: Uuid) -> Self {
        self.author = Some(author);
        self
    }

    pub fn pairings(&self, destination: Uuid) -> impl Iterator<Item = Uuid> + use<> {
        std::iter::once(destination).chain(self.author.filter(|id| *id != destination))
    }

    fn is_pending(&self) -> bool {
        *self.state.lock().expect("desktop approval poisoned") == ApprovalState::Pending
    }

    fn approved(&self) -> bool {
        *self.state.lock().expect("desktop approval poisoned") == ApprovalState::Approved
    }

    /// Close the approval gate and report whether the desktop could have executed.
    pub fn cancel(&self) -> bool {
        let mut state = self.state.lock().expect("desktop approval poisoned");
        std::mem::replace(&mut *state, ApprovalState::Cancelled) == ApprovalState::Approved
    }
}

#[derive(Clone, Debug)]
pub struct Destination {
    pub bot: Uuid,
    pub device: Uuid,
    pub session: Option<Uuid>,
    pub approval: DesktopApproval,
}

#[derive(Clone)]
pub struct TargetDevices {
    sessions: Arc<Mutex<HashMap<Uuid, Session>>>,
    store: Store,
    local: Option<LocalTarget>,
    leases: ExecutorLeases,
}

#[derive(Clone, Debug)]
pub struct LocalTarget {
    pub id: Uuid,
    pub name: String,
    pub account: String,
    pub accessible_scope: String,
    root: PathBuf,
    seen: Arc<Mutex<Seen>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetSnapshot {
    pub id: Uuid,
    pub name: String,
    pub account: Option<String>,
    pub accessible_scope: Option<String>,
    pub enabled: bool,
    pub online: bool,
    pub platform: Option<Platform>,
    pub local: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutorOwner {
    Daemon,
    Desktop(Uuid),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaseError {
    Busy,
}

impl fmt::Display for LeaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the Target Device already has an active executor")
    }
}

impl std::error::Error for LeaseError {}

#[derive(Clone, Default)]
struct ExecutorLeases(Arc<Mutex<HashMap<Uuid, ExecutorOwner>>>);

pub struct ExecutorLease {
    leases: ExecutorLeases,
    device: Uuid,
    owner: ExecutorOwner,
}

impl Drop for ExecutorLease {
    fn drop(&mut self) {
        let mut leases = self.leases.0.lock().expect("executor leases poisoned");
        if leases
            .get(&self.device)
            .is_some_and(|owner| *owner == self.owner)
        {
            leases.remove(&self.device);
        }
    }
}

struct Session {
    device: Uuid,
    id: Uuid,
    platform: Option<Platform>,
    account: Option<String>,
    accessible_scope: Option<String>,
    credential_delivery: bool,
    events: mpsc::Sender<StreamEvent>,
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
    _lease: Option<ExecutorLease>,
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

/// Credential delivery uses native consent for each command. Repeating any
/// effect additionally requires a fresh, manual Bot approval.
pub enum Consent {
    Ordinary(crate::approvals::Authorization),
    Credentials {
        proposal: Proposal,
        repeat: Option<crate::approvals::Authorization>,
    },
}

impl Consent {
    fn authorization(&self) -> Option<crate::approvals::Authorization> {
        match self {
            Self::Ordinary(approval) => Some(*approval),
            Self::Credentials { repeat, .. } => *repeat,
        }
    }
}

pub enum AuthorizeError {
    Unavailable,
    CredentialsChanged,
    VaultProtection(ProtectionError),
}

#[derive(Debug)]
pub enum DispatchFailure {
    Offline,
    Disabled,
    Busy,
    Interrupted,
    OutcomeUnknown,
    NativeConsentRequired,
    VaultProtection(ProtectionError),
    Guard(DispatchError),
}

impl TargetDevices {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            sessions: Arc::default(),
            local: None,
            leases: ExecutorLeases::default(),
        }
    }

    pub fn with_local_device(
        store: Store,
        id: Uuid,
        name: impl Into<String>,
        account: impl Into<String>,
        accessible_scope: impl Into<String>,
    ) -> Self {
        Self::with_local_device_at(
            store,
            id,
            name,
            account,
            accessible_scope,
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        )
    }

    pub fn with_local_device_at(
        store: Store,
        id: Uuid,
        name: impl Into<String>,
        account: impl Into<String>,
        accessible_scope: impl Into<String>,
        root: PathBuf,
    ) -> Self {
        Self {
            store,
            sessions: Arc::default(),
            local: Some(LocalTarget {
                id,
                name: name.into(),
                account: account.into(),
                accessible_scope: accessible_scope.into(),
                root,
                seen: Arc::new(Mutex::new(Seen::default())),
            }),
            leases: ExecutorLeases::default(),
        }
    }

    pub fn local_device(&self) -> Option<&LocalTarget> {
        self.local.as_ref()
    }

    pub async fn operations_enabled(&self, device: Uuid) -> Result<bool, DispatchFailure> {
        self.store
            .device_operations_enabled(device)
            .await
            .map_err(|error| DispatchFailure::Guard(DispatchError::storage(error)))
    }

    pub async fn set_operations_enabled(
        &self,
        device: Uuid,
        enabled: bool,
    ) -> Result<(), DispatchFailure> {
        self.store
            .set_device_operations_enabled(device, enabled)
            .await
            .map_err(|error| DispatchFailure::Guard(DispatchError::storage(error)))
    }

    pub fn claim_executor(
        &self,
        device: Uuid,
        owner: ExecutorOwner,
    ) -> Result<ExecutorLease, LeaseError> {
        let mut leases = self.leases.0.lock().expect("executor leases poisoned");
        if leases.contains_key(&device) {
            return Err(LeaseError::Busy);
        }
        leases.insert(device, owner);
        Ok(ExecutorLease {
            leases: self.leases.clone(),
            device,
            owner,
        })
    }

    pub fn connect(
        &self,
        device: Uuid,
        platform: Option<Platform>,
        credential_delivery: bool,
    ) -> impl Stream<Item = StreamEvent> + use<> {
        self.connect_with_presence(
            device,
            Presence {
                platform,
                account: None,
                accessible_scope: None,
                credentials: credential_delivery,
            },
        )
    }

    pub fn connect_with_presence(
        &self,
        device: Uuid,
        presence: Presence,
    ) -> impl Stream<Item = StreamEvent> + use<> {
        let session = Uuid::new_v4();
        let (events, receiver) = mpsc::channel(32);
        events
            .try_send(event(Ready::EVENT, &Ready { device, session }))
            .expect("the desktop event channel is empty");
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        let stale = sessions
            .iter()
            .filter(|(_, peer)| peer.device == device && !peer.pending.is_empty())
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for stale in stale {
            sessions.remove(&stale);
        }
        sessions.insert(
            session,
            Session {
                device,
                id: session,
                platform: presence.platform,
                account: presence.account.clone(),
                accessible_scope: presence.accessible_scope.clone(),
                credential_delivery: presence.credentials,
                events,
                pending: HashMap::new(),
            },
        );
        drop(sessions);
        if (presence.account.is_some() || presence.accessible_scope.is_some())
            && !self.local.as_ref().is_some_and(|local| local.id == device)
        {
            let store = self.store.clone();
            let account = presence.account.clone();
            let accessible_scope = presence.accessible_scope.clone();
            tokio::spawn(async move {
                if let Err(error) = store
                    .update_device_disclosure(device, account, accessible_scope)
                    .await
                {
                    tracing::warn!(%error, "Could not persist Target Device account disclosure");
                }
            });
        }
        let connection = ConnectionGuard {
            desktops: self.clone(),
            device,
            session,
        };
        stream::unfold(
            (connection, receiver),
            |(connection, mut receiver)| async move {
                receiver
                    .recv()
                    .await
                    .map(|event| (event, (connection, receiver)))
            },
        )
    }

    pub(crate) fn paired_devices(&self) -> Arc<[crate::store::Device]> {
        self.store.desktop_device_snapshot()
    }

    pub fn presence(&self, device: Uuid) -> Option<(Uuid, Option<Platform>)> {
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .values()
            .find(|peer| peer.device == device && !peer.events.is_closed())
            .map(|peer| (peer.id, peer.platform))
    }

    pub fn disconnect(&self, device: Uuid, session: Uuid) -> bool {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        sessions
            .get(&session)
            .is_some_and(|peer| peer.device == device)
            && sessions.remove(&session).is_some()
    }

    pub fn disconnect_device(&self, device: Uuid) {
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .retain(|_, peer| peer.device != device);
    }

    pub fn target_snapshot(&self) -> Vec<TargetSnapshot> {
        let devices = self.store.desktop_device_snapshot();
        let sessions = self.sessions.lock().expect("desktop registry poisoned");
        let mut targets = self
            .local
            .iter()
            .map(|local| TargetSnapshot {
                id: local.id,
                name: local.name.clone(),
                account: Some(local.account.clone()),
                accessible_scope: Some(local.accessible_scope.clone()),
                enabled: true,
                online: true,
                platform: None,
                local: true,
            })
            .collect::<Vec<_>>();
        targets.extend(
            devices
                .iter()
                .filter(|device| device.revoked_at.is_none())
                .map(|device| {
                    let peer = sessions
                        .values()
                        .find(|peer| peer.device == device.id && !peer.events.is_closed());
                    TargetSnapshot {
                        id: device.id,
                        name: device.name.clone(),
                        account: peer
                            .and_then(|peer| peer.account.clone())
                            .or_else(|| device.account.clone()),
                        accessible_scope: peer
                            .and_then(|peer| peer.accessible_scope.clone())
                            .or_else(|| device.accessible_scope.clone()),
                        enabled: true,
                        online: peer.is_some(),
                        platform: peer.and_then(|peer| peer.platform),
                        local: false,
                    }
                }),
        );
        targets
    }

    pub async fn target_snapshot_with_settings(
        &self,
    ) -> Result<Vec<TargetSnapshot>, DispatchFailure> {
        let mut targets = self.target_snapshot();
        for target in &mut targets {
            target.enabled = self
                .store
                .device_operations_enabled(target.id)
                .await
                .map_err(|error| DispatchFailure::Guard(DispatchError::storage(error)))?;
        }
        Ok(targets)
    }

    pub async fn execute_local(
        &self,
        device: Uuid,
        operation: Operation,
    ) -> Result<Execution, DispatchFailure> {
        let local = self
            .local
            .as_ref()
            .filter(|local| local.id == device)
            .cloned()
            .ok_or(DispatchFailure::Offline)?;
        if !self.operations_enabled(device).await? {
            return Err(DispatchFailure::Disabled);
        }
        let _lease = self
            .claim_executor(device, ExecutorOwner::Daemon)
            .map_err(|_| DispatchFailure::Busy)?;
        let runtime = Handle::current();
        tokio::task::spawn_blocking(move || run_local_operation(&local, operation, &runtime))
            .await
            .map_err(|_| DispatchFailure::Interrupted)
    }

    pub async fn authorize(
        &self,
        device: Uuid,
        session: Uuid,
        id: Uuid,
        native_approved: bool,
    ) -> Result<Option<CredentialPayload>, AuthorizeError> {
        let (consent, effect, pairings) = {
            let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
            let peer = sessions
                .get_mut(&session)
                .filter(|peer| peer.device == device && !peer.events.is_closed())
                .ok_or(AuthorizeError::Unavailable)?;
            let pending = peer
                .pending
                .get_mut(&id)
                .filter(|pending| !pending.result.is_closed() && pending.approval.is_pending())
                .ok_or(AuthorizeError::Unavailable)?;
            if matches!(pending.consent, Some(Consent::Credentials { .. }))
                && !(peer.credential_delivery && native_approved)
            {
                return Err(AuthorizeError::Unavailable);
            }
            let consent = pending.consent.take().ok_or(AuthorizeError::Unavailable)?;
            (
                consent,
                pending.effect.take(),
                pending.approval.pairings(device),
            )
        };
        let revision = consent
            .authorization()
            .map(crate::approvals::Authorization::revision);
        let delivery = match consent {
            Consent::Ordinary(_) => None,
            Consent::Credentials { proposal, .. } => {
                match proposal.deliver(&self.store.vault()).await {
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
                }
            }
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
                for pairing in pairings {
                    let active: bool = tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM paired_devices WHERE id = ?1 AND revoked_at IS NULL)",
                        [pairing.as_bytes()],
                        |row| row.get(0),
                    )?;
                    if !active {
                        return Ok(Err(if pairing == device {
                            DispatchFailure::Interrupted
                        } else {
                            DispatchFailure::Guard(DispatchError::Stale)
                        }));
                    }
                }
                if let Some(revision) = revision
                    && crate::store::approval_revision(&tx)? != revision
                {
                    return Ok(Err(DispatchFailure::Guard(DispatchError::Stale)));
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
                    .get_mut(&session)
                    .filter(|peer| peer.device == device && !peer.events.is_closed())
                    .and_then(|peer| peer.pending.get_mut(&id))
                    .filter(|pending| !pending.result.is_closed())
                else {
                    return Ok(Err(DispatchFailure::Interrupted));
                };
                let mut approval = pending
                    .approval
                    .state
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
            .get_mut(&session)
            .filter(|peer| peer.device == device)
            .and_then(|peer| peer.pending.remove(&id))
        {
            pending.finish(Err(failure));
        }
    }

    pub fn result(&self, device: Uuid, session: Uuid, id: Uuid, outcome: Execution) -> bool {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        let Some(connected) = sessions
            .get_mut(&session)
            .filter(|peer| peer.device == device)
        else {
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

    pub async fn execute(
        &self,
        target: &Destination,
        operation: Operation,
        consent: Consent,
        effect: Option<EffectPermit>,
    ) -> Result<Execution, DispatchFailure> {
        if !self.operations_enabled(target.device).await? {
            return Err(DispatchFailure::Disabled);
        }
        if effect
            .as_ref()
            .is_some_and(EffectPermit::requires_confirmation)
            && !matches!(
                consent.authorization(),
                Some(crate::approvals::Authorization::Once(_))
            )
        {
            return Err(DispatchFailure::Guard(DispatchError::Stale));
        }
        let session = target.session.ok_or(DispatchFailure::Offline)?;
        let id = Uuid::new_v4();
        let (result, receive) = oneshot::channel();
        let needs_consent;
        {
            let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
            let devices = self.store.desktop_device_snapshot();
            if !target
                .approval
                .pairings(target.device)
                .all(|id| devices.iter().any(|d| d.id == id && d.revoked_at.is_none()))
            {
                return Err(DispatchFailure::Guard(DispatchError::Stale));
            }
            let Some(connected) = sessions
                .get_mut(&session)
                .filter(|peer| peer.device == target.device && !peer.events.is_closed())
            else {
                return Err(DispatchFailure::Offline);
            };
            if matches!(consent, Consent::Credentials { .. }) && !connected.credential_delivery {
                return Err(DispatchFailure::NativeConsentRequired);
            }
            let lease = self
                .claim_executor(target.device, ExecutorOwner::Desktop(session))
                .map_err(|_| DispatchFailure::Busy)?;
            let mut request = Call::new(id, operation);
            if let Consent::Credentials { proposal, .. } = &consent {
                request.credential_detail = Some(proposal.detail.clone());
            }
            needs_consent = request.requires_native_approval();
            if connected.pending.len() >= 16
                || connected
                    .events
                    .try_send(event(Request::EVENT, &request))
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
                    _lease: Some(lease),
                    pending_consent: if needs_consent {
                        self.store.begin_desktop_consent(target.bot)
                    } else {
                        None
                    },
                },
            );
        }
        let _call = CallGuard {
            desktops: self,
            device: target.device,
            session,
            id,
        };
        if needs_consent {
            let notification = self
                .store
                .record_desktop_approval_notification(target.bot, || {
                    let sessions = self.sessions.lock().expect("desktop registry poisoned");
                    sessions
                        .get(&session)
                        .filter(|peer| peer.device == target.device)
                        .and_then(|peer| peer.pending.get(&id))
                        .is_some_and(|pending| {
                            !pending.result.is_closed() && pending.approval.is_pending()
                        })
                });
            if let Err(error) = notification {
                tracing::warn!(%error, "Could not record desktop approval notification");
            }
        }
        let DesktopResult {
            execution,
            reservation,
        } = receive.await.map_err(|_| DispatchFailure::Interrupted)?;
        if let Some(reservation) = reservation {
            let settlement = match execution {
                Ok(Execution::Completed { .. }) => Settlement::Completed,
                Ok(Execution::Refused { .. } | Execution::Denied {}) => Settlement::Rejected,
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

fn run_local_operation(local: &LocalTarget, operation: Operation, runtime: &Handle) -> Execution {
    match operation {
        Operation::Read(args) => match run_local_file(
            local,
            metheus_local_tools::Operation::Read,
            args.path,
            |files, path| {
                let range =
                    |value: Option<u64>| value.and_then(|value| usize::try_from(value).ok());
                files.read(metheus_local_tools::ReadArgs {
                    path,
                    offset: range(args.offset),
                    limit: range(args.limit),
                })
            },
        ) {
            Ok(result) => match result.content {
                ReadContent::Text(text) => local_completed(ContentItem::Text { text: text.text }),
                ReadContent::Image(image) => local_completed(ContentItem::Image {
                    mime_type: image.mime.as_str().into(),
                    data: image.base64,
                }),
            },
            Err(execution) => execution,
        },
        Operation::Edit(args) => {
            let edits = args
                .edits
                .into_iter()
                .map(|edit| metheus_local_tools::Replacement {
                    old_text: edit.old_text,
                    new_text: edit.new_text,
                    replace_all: edit.replace_all,
                })
                .collect();
            match run_local_file(
                local,
                metheus_local_tools::Operation::Edit,
                args.path,
                |files, path| files.edit(metheus_local_tools::EditArgs { path, edits }),
            ) {
                Ok(result) => local_completed(ContentItem::Text {
                    text: format!(
                        "Edited file. Replacements applied: {}.",
                        result.replacements
                    ),
                }),
                Err(execution) => execution,
            }
        }
        Operation::Write(args) => {
            let shown = args.path.clone();
            match run_local_file(
                local,
                metheus_local_tools::Operation::Write,
                args.path,
                |files, path| {
                    files.write(metheus_local_tools::WriteArgs {
                        path,
                        content: args.content,
                    })
                },
            ) {
                Ok(result) => {
                    let action = if result.before.is_some() {
                        "Replaced"
                    } else {
                        "Created"
                    };
                    local_completed(ContentItem::Text {
                        text: format!("{action} {shown}."),
                    })
                }
                Err(execution) => execution,
            }
        }
        Operation::Shell(args) => {
            let cwd = args.cwd.as_deref().map(Path::new).unwrap_or(&local.root);
            let cwd = resolve_local_path(&local.root, cwd).map_err(|error| error.to_string());
            let Ok(cwd) = cwd else {
                return Execution::Refused {
                    message: cwd.unwrap_err(),
                };
            };
            let result = runtime.block_on(
                Shell::default()
                    .with_timeout_ceiling(std::time::Duration::from_secs(120))
                    .run(metheus_local_tools::ShellArgs {
                        command: args.command,
                        cwd: Some(cwd),
                        timeout_secs: args.timeout_secs,
                    }),
            );
            match result {
                Ok(mut output) => {
                    let status = match output.status {
                        ShellExit::Exited(code) => format!("[exit code {code}]"),
                        ShellExit::Signaled(signal) => format!("[killed by signal {signal}]"),
                        ShellExit::TimedOut => "[timed out]".into(),
                        ShellExit::Cancelled => "[cancelled]".into(),
                        ShellExit::MissingExitStatus => "[missing exit status]".into(),
                    };
                    let disclosure = format!(
                        "[account: {}; accessible scope: {}]\n",
                        local.account, local.accessible_scope
                    );
                    output.output.insert_str(0, &disclosure);
                    if !output.output.ends_with('\n') {
                        output.output.push('\n');
                    }
                    output.output.push_str(&status);
                    local_completed(ContentItem::Text {
                        text: output.output,
                    })
                }
                Err(error) => Execution::Failed {
                    message: error.to_string(),
                },
            }
        }
    }
}

fn local_completed(item: ContentItem) -> Execution {
    Execution::Completed {
        output: item.into(),
    }
}

fn run_local_file<T>(
    local: &LocalTarget,
    _operation: metheus_local_tools::Operation,
    requested: String,
    run: impl FnOnce(&FileTools<'_>, PathBuf) -> Result<T, metheus_local_tools::Error>,
) -> Result<T, Execution> {
    let path = resolve_local_path(&local.root, Path::new(&requested)).map_err(|error| {
        Execution::Refused {
            message: error.to_string(),
        }
    })?;
    let seen = local
        .seen
        .lock()
        .expect("local Target Device observations poisoned");
    let access = LocalAccess;
    run(&FileTools::new(&access, &seen), path).map_err(|error| Execution::Failed {
        message: error.to_string(),
    })
}

struct LocalAccess;

impl Access for LocalAccess {
    fn resolve(&self, requested: &Path, _: metheus_local_tools::Operation) -> io::Result<Target> {
        resolve_local_path(Path::new("/"), requested).map(Target::new)
    }

    fn recheck(
        &self,
        requested: &Path,
        operation: metheus_local_tools::Operation,
        target: &Target,
        _: AccessPoint,
    ) -> io::Result<()> {
        if self.resolve(requested, operation)?.canonical() == target.canonical() {
            Ok(())
        } else {
            Err(io::Error::other("local path changed"))
        }
    }
}

fn resolve_local_path(root: &Path, requested: &Path) -> io::Result<PathBuf> {
    let path = if requested == Path::new("~") {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.to_owned())
    } else if let Ok(relative) = requested.strip_prefix("~/") {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.to_owned())
            .join(relative)
    } else if requested.is_absolute() {
        requested.to_owned()
    } else {
        root.join(requested)
    };
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "parent traversal is not allowed",
        ));
    }
    if path.exists() {
        return path.canonicalize();
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("path has no parent"))?
        .canonicalize()?;
    Ok(parent.join(
        path.file_name()
            .ok_or_else(|| io::Error::other("path has no file name"))?,
    ))
}

struct ConnectionGuard {
    desktops: TargetDevices,
    device: Uuid,
    session: Uuid,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.desktops.disconnect(self.device, self.session);
    }
}

struct CallGuard<'a> {
    desktops: &'a TargetDevices,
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

        if let Some(connected) = sessions.get_mut(&self.session)
            && connected.device == self.device
            && connected.pending.remove(&self.id).is_some()
            && connected
                .events
                .try_send(event(Cancel::EVENT, &Cancel { id: self.id }))
                .is_err()
        {
            sessions.remove(&self.device);
        }
    }
}

fn event(name: &'static str, body: &impl serde::Serialize) -> StreamEvent {
    StreamEvent::json(name, body)
}
