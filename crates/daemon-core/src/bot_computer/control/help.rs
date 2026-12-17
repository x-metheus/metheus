//! Waiting for a person retains the active screen without watching or controlling it.
use super::{BotComputer, ControlError, Controls, ScreenState, Status};
use crate::store::{
    Store,
    events::{RootBlockerKind, RootWait},
    timeline::{ComputerHelp, HelpReason, HelpStatus},
};
use std::time::Duration;
use tokio::sync::oneshot;
use uuid::Uuid;

#[tokio::test]
async fn help_blocks_across_takeover_until_handback() {
    use crate::store::events::{RootBlockerKind, RootBlockingRequest, RootWaitOwner};
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let owner = RootWaitOwner {
        bot_id: bot,
        turn_id: Uuid::new_v4(),
        call_id: Uuid::new_v4(),
    };
    let mut changes = store.watch_root_waits(bot).unwrap();
    let mut help = ComputerHelp {
        id: Uuid::new_v4(),
        status: HelpStatus::Pending,
        reason: HelpReason::Verification,
    };
    store
        .root_tool_call(owner)
        .scope(async {
            let wait = begin_help(&store, bot, &help).await.unwrap();
            let request = RootBlockingRequest {
                kind: RootBlockerKind::ComputerHelp,
                request_id: help.id,
            };
            assert_eq!(store.root_waits(bot)[&owner], request);
            changes.borrow_and_update();
            help.status = HelpStatus::WaitingForHandback;
            assert!(publish(store.clone(), bot, help.clone(), None).await);
            assert_eq!(store.root_waits(bot)[&owner], request);
            assert!(!changes.has_changed().unwrap());
            help.status = HelpStatus::HandedBack;
            drop(wait);
            assert!(publish(store.clone(), bot, help.clone(), None).await);
            assert!(changes.has_changed().unwrap());
            assert!(store.root_waits(bot).is_empty());
        })
        .await;
}

pub(super) struct Pending {
    control: Uuid,
    revision: Uuid,
    answer: oneshot::Sender<Decision>,
}

enum Decision {
    Cancel(oneshot::Sender<()>),
    Takeover,
}

impl Pending {
    pub(super) fn matches(&self, control: Uuid, revision: Uuid) -> bool {
        self.control == control && self.revision == revision && !self.answer.is_closed()
    }

    pub(super) fn takeover(self) {
        let _ = self.answer.send(Decision::Takeover);
    }
}

struct Waiting<'a> {
    bot: Uuid,
    controls: &'a Controls,
    help: ComputerHelp,
}

async fn begin_help(
    store: &Store,
    bot: Uuid,
    help: &ComputerHelp,
) -> anyhow::Result<Option<RootWait>> {
    let wait = store.root_wait(bot, RootBlockerKind::ComputerHelp, help.id);
    anyhow::ensure!(
        store.computer_help(bot, help.clone()).await?,
        "Computer Help request expired"
    );
    if let Some(wait) = &wait {
        wait.activate();
    }
    Ok(wait)
}

// After consuming a decision the original request cannot be answered again.
// Keep its update alive across a disconnected caller and transient store errors.
async fn publish(
    store: Store,
    bot: Uuid,
    help: ComputerHelp,
    mut ack: Option<oneshot::Sender<()>>,
) -> bool {
    let mut delay = Duration::from_millis(100);
    while !store.shutdown().storage_closed() {
        if let Ok(updated) = store.computer_help(bot, help.clone()).await {
            if !updated {
                return false;
            }
            if let Some(ack) = ack {
                let _ = ack.send(());
            }
            return true;
        }
        // Report the first failed cancellation write as unavailable immediately.
        drop(ack.take());
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(5));
    }
    false
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.controls
            .screen(self.bot, |screen| screen.help.remove(&self.help.id));
        if matches!(
            self.help.status,
            HelpStatus::Pending | HelpStatus::WaitingForHandback
        ) {
            let store = self.controls.store.clone();
            let bot = self.bot;
            let mut help = self.help.clone();
            help.status = HelpStatus::Stale;
            tokio::spawn(publish(store, bot, help, None));
        }
    }
}

impl BotComputer {
    pub async fn request_help(
        &self,
        bot: Uuid,
        control: Uuid,
        revision: Uuid,
        reason: HelpReason,
    ) -> HelpStatus {
        let Some(controls) = self.controls() else {
            return HelpStatus::Stale;
        };
        let store = &controls.store;
        let Some(lost) = self.retain_help(bot, revision).await else {
            return HelpStatus::Stale;
        };
        tokio::pin!(lost);
        let id = Uuid::new_v4();
        let (answer, mut receive) = oneshot::channel();
        let admitted = controls.screen(bot, |screen| {
            let state = screen.state.borrow();
            if state.status != Status::Running || state.revision != control {
                return false;
            }
            screen.help.insert(
                id,
                Pending {
                    control,
                    revision,
                    answer,
                },
            );
            true
        });
        if !admitted {
            return HelpStatus::Stale;
        }
        let mut waiting = Waiting {
            bot,
            controls,
            help: ComputerHelp {
                id,
                reason,
                status: HelpStatus::Pending,
            },
        };
        let Ok(root_wait) = begin_help(store, bot, &waiting.help).await else {
            return HelpStatus::Stale;
        };
        let decision = tokio::select! {
            biased;
            // Takeover invalidates the lease itself. Honor an already accepted
            // decision even when the executor closes the socket in the same poll.
            decision = &mut receive => decision,
            () = &mut lost => {
                // A decision can win the lock between polling receive and EOF.
                if controls.screen(bot, |screen| screen.help.remove(&id)).is_some() {
                    return HelpStatus::Stale;
                }
                receive.await
            },
        };
        let ack = match decision {
            Ok(Decision::Takeover) => {
                waiting.help.status = HelpStatus::WaitingForHandback;
                if !publish(store.clone(), bot, waiting.help.clone(), None).await {
                    return HelpStatus::Stale;
                }
                self.wait_for_handback(bot).await;
                waiting.help.status = HelpStatus::HandedBack;
                None
            }
            Ok(Decision::Cancel(ack)) => {
                waiting.help.status = HelpStatus::Cancelled;
                Some(ack)
            }
            Err(_) => return HelpStatus::Stale,
        };
        // A consumed decision is no longer actionable, even while the final write retries.
        drop(root_wait);
        let update = publish(store.clone(), bot, waiting.help.clone(), ack);
        if matches!(tokio::spawn(update).await, Ok(true)) {
            waiting.help.status
        } else {
            HelpStatus::Stale
        }
    }

    pub async fn cancel_help(&self, bot: Uuid, request: Uuid) -> Result<(), ControlError> {
        let controls = self.controls().ok_or(ControlError::Unavailable)?;
        if !controls.screen(bot, |screen| screen.help.contains_key(&request)) {
            return Err(ControlError::Conflict);
        }
        let Ok((target, Some(ScreenState::Active))) = self.screen_state(bot).await else {
            return Err(ControlError::Unavailable);
        };
        let (ack, receive) = oneshot::channel();
        controls.screen(bot, |screen| {
            let state = *screen.state.borrow();
            let std::collections::hash_map::Entry::Occupied(entry) = screen.help.entry(request)
            else {
                return Err(ControlError::Conflict);
            };
            if state.status != Status::Running || !entry.get().matches(state.revision, target) {
                return Err(ControlError::Conflict);
            }
            entry
                .remove()
                .answer
                .send(Decision::Cancel(ack))
                .map_err(|_| ControlError::Conflict)
        })?;
        receive.await.map_err(|_| ControlError::Unavailable)
    }
}
