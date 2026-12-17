//! A foreground tool may wait on several requests in sequence. Bind its lifetime
//! before dispatch, but publish only requests committed by the store writer.
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use tokio::sync::watch;
use uuid::Uuid;

use super::{LiveReplies, Store};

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

    /// Capture on the calling task, then activate inside the writer after commit.
    pub(crate) fn root_wait(
        &self,
        bot: Uuid,
        kind: RootBlockerKind,
        request_id: Uuid,
    ) -> Option<RootWait> {
        CURRENT
            .try_with(|current| {
                let call = current.as_ref()?;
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

tokio::task_local! {
    static CURRENT: Option<RootToolCall>;
}

/// Scopes nested approvals to this tool future. Detached tasks do not inherit it.
pub struct RootToolCall {
    owner: RootWaitOwner,
    live: Weak<LiveReplies>,
}

impl RootToolCall {
    pub async fn scope<F: Future>(self, work: F) -> F::Output {
        CURRENT.scope(Some(self), work).await
    }

    /// Suppress any enclosing foreground ownership for a background invocation.
    pub async fn non_root<F: Future>(work: F) -> F::Output {
        CURRENT.scope(None, work).await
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
