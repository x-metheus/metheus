//! A foreground tool may wait on several requests in sequence. Bind its lifetime
//! before dispatch, but publish only requests committed by the store writer.
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use tokio::sync::watch;
use uuid::Uuid;

use super::{LiveReplies, Store};
use crate::approvals::Source;
use crate::store::work::UserMessageSource;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RootWaitOwner {
    pub bot_id: Uuid,
    pub turn_id: Uuid,
    pub call_id: Uuid,
}

pub use metheus_protocol::conversation::{RootBlockerKind, RootBlockingRequest};

#[derive(Default)]
pub(super) struct RootWaits {
    // The foreground lifetime ends at settlement even if activity text survives it.
    foreground: Option<Uuid>,
    // A slot also fences a late commit after tool cancellation or turn settlement.
    calls: HashMap<RootWaitOwner, Option<RootBlockingRequest>>,
    // Only the root's own tool entities receive their frozen approval input.
    inputs: HashMap<Uuid, (Uuid, i64)>,
    changed: watch::Sender<()>,
}

impl RootWaits {
    pub(super) fn begin(&mut self, turn: Uuid) {
        if self.foreground.replace(turn) != Some(turn) {
            self.changed.send_replace(());
        }
    }

    pub(super) fn projection(&self) -> (Option<Uuid>, Vec<RootBlockingRequest>) {
        let mut turn = self.foreground;
        let mut requests = Vec::new();
        for (owner, &request) in &self.calls {
            let Some(request) = request else { continue };
            if *turn.get_or_insert(owner.turn_id) != owner.turn_id {
                // Without a recorded start, only unanimous direct owners identify
                // the foreground. Never choose between turns by HashMap order.
                if self.foreground.is_none() {
                    return (None, Vec::new());
                }
                continue;
            }
            requests.push(request);
        }
        requests.sort_unstable_by_key(|request| request.request_id);
        requests.dedup();
        (turn, requests)
    }

    pub(super) fn settle(&mut self, turn: Uuid) {
        self.inputs.retain(|_, (id, _)| *id != turn);
        let mut changed = self.foreground.take_if(|id| *id == turn).is_some();
        self.calls.retain(|owner, request| {
            if owner.turn_id != turn {
                return true;
            }
            changed |= request.is_some();
            false
        });
        if changed {
            self.changed.send_replace(());
        }
    }
}

impl Store {
    /// The live direct calls currently blocked on human action. No durable replay.
    pub fn root_waits(&self, bot: Uuid) -> HashMap<RootWaitOwner, RootBlockingRequest> {
        let bots = self.live.bots.lock().expect("live replies lock poisoned");
        let Some(replies) = bots.get(&bot) else {
            return HashMap::new();
        };
        replies
            .root_waits
            .calls
            .iter()
            .filter_map(|(&owner, &request)| Some((owner, request?)))
            .collect()
    }

    /// Subscribe before reading `root_waits`. Deleting the Bot closes the channel.
    pub fn watch_root_waits(&self, bot: Uuid) -> Option<watch::Receiver<()>> {
        let bots = self.live.bots.lock().expect("live replies lock poisoned");
        Some(bots.get(&bot)?.root_waits.changed.subscribe())
    }

    /// Reserve a unique Metheus call identity for one direct foreground tool.
    pub fn root_tool_call(&self, owner: RootWaitOwner) -> RootToolCall {
        let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
        if let Some(replies) = bots.get_mut(&owner.bot_id) {
            replies.root_waits.calls.entry(owner).or_default();
        }
        RootToolCall {
            owner,
            live: Arc::downgrade(&self.live),
        }
    }

    /// Bind the durable source carried by approval adapters to the direct tool's
    /// lifetime. Subagents do not inherit the root's frozen message input.
    pub fn root_approval_input(&self, source: UserMessageSource, turn: Uuid) -> RootApprovalInput {
        let id = Uuid::new_v4();
        let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
        if let Some(replies) = bots.get_mut(&source.bot) {
            replies
                .root_waits
                .inputs
                .insert(id, (turn, source.message_id));
        }
        RootApprovalInput {
            bot: source.bot,
            id,
            live: Arc::downgrade(&self.live),
        }
    }

    /// Each async invocation gets its own identity even for parallel calls from
    /// the same input. Preserve an explicit call scope (e.g. the browser tool).
    pub async fn with_approval_input<F: Future>(
        &self,
        source: Option<Source>,
        work: F,
    ) -> F::Output {
        let Some(Source::User(source)) = source else {
            return work.await;
        };
        if CURRENT.try_with(|_| ()).is_ok() {
            return work.await;
        }
        let call = {
            let mut bots = self.live.bots.lock().expect("live replies lock poisoned");
            bots.get_mut(&source.bot).and_then(|replies| {
                let waits = &mut replies.root_waits;
                let &(turn_id, _) = waits
                    .inputs
                    .values()
                    .find(|(_, message)| *message == source.message_id)?;
                let owner = RootWaitOwner {
                    bot_id: source.bot,
                    turn_id,
                    call_id: Uuid::new_v4(),
                };
                waits.calls.insert(owner, None);
                Some(RootToolCall {
                    owner,
                    live: Arc::downgrade(&self.live),
                })
            })
        };
        match call {
            Some(call) => call.scope(work).await,
            None => work.await,
        }
    }

    /// Capture on the calling task, then activate inside the writer after commit.
    pub(crate) fn root_wait(
        &self,
        bot: Uuid,
        kind: RootBlockerKind,
        request_id: Uuid,
    ) -> Option<RootWait> {
        CURRENT
            .try_with(|call| {
                (call.owner.bot_id == bot && call.live.ptr_eq(&Arc::downgrade(&self.live))).then(
                    || RootWait {
                        owner: call.owner,
                        live: call.live.clone(),
                        request: RootBlockingRequest { kind, request_id },
                    },
                )
            })
            .ok()
            .flatten()
    }
}

/// Withdraw the approval input when the source tool entity leaves the runtime.
pub struct RootApprovalInput {
    bot: Uuid,
    id: Uuid,
    live: Weak<LiveReplies>,
}

impl Drop for RootApprovalInput {
    fn drop(&mut self) {
        let Some(live) = self.live.upgrade() else {
            return;
        };
        let mut bots = live.bots.lock().expect("live replies lock poisoned");
        if let Some(replies) = bots.get_mut(&self.bot) {
            replies.root_waits.inputs.remove(&self.id);
        }
    }
}

tokio::task_local! {
    static CURRENT: RootToolCall;
}

/// Scopes nested approvals to this tool future. Detached tasks do not inherit it.
pub struct RootToolCall {
    owner: RootWaitOwner,
    live: Weak<LiveReplies>,
}

impl RootToolCall {
    pub async fn scope<F: Future>(self, work: F) -> F::Output {
        CURRENT.scope(self, work).await
    }
}

impl Drop for RootToolCall {
    fn drop(&mut self) {
        let Some(live) = self.live.upgrade() else {
            return;
        };
        let mut bots = live.bots.lock().expect("live replies lock poisoned");
        if let Some(replies) = bots.get_mut(&self.owner.bot_id)
            && replies
                .root_waits
                .calls
                .remove(&self.owner)
                .flatten()
                .is_some()
        {
            replies.root_waits.changed.send_replace(());
        }
    }
}

/// Held by the pending request until resolution, expiry or cancellation.
pub(crate) struct RootWait {
    owner: RootWaitOwner,
    live: Weak<LiveReplies>,
    request: RootBlockingRequest,
}

impl RootWait {
    pub(crate) fn activate(&self) {
        self.update(Some(self.request));
    }

    fn update(&self, request: Option<RootBlockingRequest>) {
        let Some(live) = self.live.upgrade() else {
            return;
        };
        let mut bots = live.bots.lock().expect("live replies lock poisoned");
        let Some(replies) = bots.get_mut(&self.owner.bot_id) else {
            return;
        };
        let Some(slot) = replies.root_waits.calls.get_mut(&self.owner) else {
            return;
        };
        if *slot != request && (request.is_some() || *slot == Some(self.request)) {
            *slot = request;
            replies.root_waits.changed.send_replace(());
        }
    }
}

impl Drop for RootWait {
    fn drop(&mut self) {
        self.update(None);
    }
}
