use rig_harness::prelude::{Connection, TokioRuntime, Wake};
use tokio::{sync::oneshot, task::JoinHandle};
use uuid::Uuid;

use crate::store::Store;

use super::observer::Work;

const MAX_BATCHES_PER_TURN: u8 = 8;

#[derive(Default)]
pub(super) struct Job {
    pending: Option<(JoinHandle<()>, oneshot::Receiver<bool>)>,
    attempted: Option<Attempt>,
    state: JobState,
}

struct Attempt {
    turn: u64,
    batches: u8,
    reflected_through: i64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum JobState {
    #[default]
    Idle,
    Running,
    Prepared,
    Failed,
}

impl Job {
    pub(super) fn state(&mut self) -> JobState {
        if let Some((_, result)) = &mut self.pending {
            self.state = match result.try_recv() {
                Ok(true) => JobState::Prepared,
                Ok(false) | Err(oneshot::error::TryRecvError::Closed) => JobState::Failed,
                Err(oneshot::error::TryRecvError::Empty) => return JobState::Running,
            };
            self.pending = None;
        }
        self.state
    }

    pub(super) fn ready(&self, turn: u64, foreground: bool, waited: bool, state: JobState) -> bool {
        // A held request may have waited on work started by an earlier Turn.
        state != JobState::Running
            && !(waited && state == JobState::Failed)
            && self.attempted.as_ref().is_none_or(|attempt| {
                attempt.turn != turn
                    || (foreground
                        && state == JobState::Prepared
                        && attempt.batches < MAX_BATCHES_PER_TURN)
            })
    }

    pub(super) fn reflected_through(&self, turn: u64, waited: bool) -> i64 {
        self.attempted
            .as_ref()
            .filter(|attempt| attempt.turn == turn || waited)
            .map_or(0, |attempt| attempt.reflected_through)
    }

    pub(super) fn start(
        &mut self,
        turn: u64,
        work: Work,
        store: Store,
        bot: Uuid,
        model: Connection,
        worker: (&TokioRuntime, &Wake),
    ) {
        let (runtime, wake) = worker;
        let notify = WakeOnDrop(wake.clone());
        let (done, finished) = oneshot::channel();
        let batches = self
            .attempted
            .as_ref()
            .filter(|attempt| attempt.turn == turn)
            .map_or(1, |attempt| attempt.batches + 1);
        self.attempted = Some(Attempt {
            turn,
            batches,
            reflected_through: work.reflected_through(),
        });
        let task = runtime.0.spawn(async move {
            // Wake on cancellation as well as successful or failed work. Drop the
            // sender before waking so request preparation sees the final state.
            let _notify = notify;
            let done = done;
            let prepared = match work.run(&store, bot, &model).await {
                Ok(prepared) => prepared,
                Err(error) => {
                    crate::logging::failure(
                        "memory_work_failed",
                        "Observational Memory could not update its history",
                        &error,
                    );
                    false
                }
            };
            let _ = done.send(prepared);
        });
        self.pending = Some((task, finished));
    }
}

struct WakeOnDrop(Wake);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.wake();
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some((task, _)) = &self.pending {
            task.abort();
        }
    }
}
