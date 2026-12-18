//! Live calls addressed to a single authenticated Target Device session.

pub mod credentials;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::{Stream, stream};
use metheus_protocol::operation::Operation;
use metheus_protocol::target_device::{
    Call, Cancel, CredentialPayload, Execution, Platform, Ready, Request,
};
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
}

struct Session {
    id: Uuid,
    platform: Option<Platform>,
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
        }
    }

    pub fn connect(
        &self,
        device: Uuid,
        platform: Option<Platform>,
        credential_delivery: bool,
    ) -> impl Stream<Item = StreamEvent> + use<> {
        let session = Uuid::new_v4();
        let (events, receiver) = mpsc::channel(32);
        events
            .try_send(event(Ready::EVENT, &Ready { device, session }))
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
            .get(&device)
            .filter(|peer| !peer.events.is_closed())
            .map(|peer| (peer.id, peer.platform))
    }

    pub fn disconnect(&self, device: Uuid, session: Uuid) -> bool {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        sessions.get(&device).is_some_and(|peer| peer.id == session)
            && sessions.remove(&device).is_some()
    }

    pub fn disconnect_device(&self, device: Uuid) {
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .remove(&device);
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
                .get_mut(&device)
                .filter(|peer| peer.id == session && !peer.events.is_closed())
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
                    .get_mut(&device)
                    .filter(|peer| peer.id == session && !peer.events.is_closed())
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
            .get_mut(&device)
            .filter(|peer| peer.id == session)
            .and_then(|peer| peer.pending.remove(&id))
        {
            pending.finish(Err(failure));
        }
    }

    pub fn result(&self, device: Uuid, session: Uuid, id: Uuid, outcome: Execution) -> bool {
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

    pub async fn execute(
        &self,
        target: &Destination,
        operation: Operation,
        consent: Consent,
        effect: Option<EffectPermit>,
    ) -> Result<Execution, DispatchFailure> {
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
                .get_mut(&target.device)
                .filter(|peer| peer.id == session && !peer.events.is_closed())
            else {
                return Err(DispatchFailure::Offline);
            };
            if matches!(consent, Consent::Credentials { .. }) && !connected.credential_delivery {
                return Err(DispatchFailure::NativeConsentRequired);
            }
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

        if let Some(connected) = sessions.get_mut(&self.device)
            && connected.id == self.session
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
