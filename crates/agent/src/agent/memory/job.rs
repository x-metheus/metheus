use std::ops::Range;

use rig_harness::prelude::{Connection, TokioRuntime, Wake};
use tokio::{sync::oneshot, task::JoinHandle};
use uuid::Uuid;

use metheus_daemon_core::store::Store;

use super::observer::{Work, WorkOutcome};

const MAX_BATCHES_PER_TURN: u8 = 8;

#[derive(Default)]
pub(super) struct Job {
    pending: Option<(JoinHandle<()>, oneshot::Receiver<JobState>)>,
    attempted: Option<Attempt>,
    state: JobState,
}

struct Attempt {
    turn: u64,
    batches: u8,
    ranges: Vec<Range<i64>>,
}

#[derive(Clone, Copy)]
pub(super) struct JobRequest {
    pub(super) turn: u64,
    pub(super) waited: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Urgency {
    Background,
    Backstop,
    Fit,
}

impl Urgency {
    pub(super) fn foreground(self) -> bool {
        self != Self::Background
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum JobState {
    #[default]
    Idle,
    Running,
    Prepared,
    Unchanged,
    Failed,
}

impl Job {
    pub(super) fn state(&mut self) -> JobState {
        if let Some((_, result)) = &mut self.pending {
            self.state = match result.try_recv() {
                Ok(state) => state,
                Err(oneshot::error::TryRecvError::Closed) => JobState::Failed,
                Err(oneshot::error::TryRecvError::Empty) => return JobState::Running,
            };
            self.pending = None;
        }
        self.state
    }

    pub(super) fn ready(&self, request: JobRequest, urgency: Urgency, state: JobState) -> bool {
        let can_continue = match state {
            JobState::Prepared => true,
            JobState::Unchanged => urgency == Urgency::Fit,
            _ => false,
        };
        state != JobState::Running
            && (!request.waited || can_continue)
            && self.attempted.as_ref().is_none_or(|attempt| {
                attempt.turn != request.turn
                    || (urgency.foreground()
                        && can_continue
                        && attempt.batches < MAX_BATCHES_PER_TURN)
            })
    }

    pub(super) fn attempted_ranges(&self, request: JobRequest) -> &[Range<i64>] {
        match &self.attempted {
            Some(attempt) if attempt.turn == request.turn => &attempt.ranges,
            // A held request may have waited on the previous Turn's last job.
            Some(attempt) if request.waited => {
                attempt.ranges.last().map_or(&[], std::slice::from_ref)
            }
            _ => &[],
        }
    }

    pub(super) fn start(
        &mut self,
        request: JobRequest,
        work: Work,
        store: Store,
        bot: Uuid,
        model: Connection,
        worker: (&TokioRuntime, &Wake),
    ) {
        let (runtime, wake) = worker;
        let notify = WakeOnDrop(wake.clone());
        let (done, finished) = oneshot::channel();
        let mut attempt = match self.attempted.take() {
            Some(attempt) if attempt.turn == request.turn => attempt,
            previous => Attempt {
                turn: request.turn,
                batches: 0,
                ranges: previous
                    .filter(|_| request.waited)
                    .and_then(|mut attempt| attempt.ranges.pop())
                    .into_iter()
                    .collect(),
            },
        };
        attempt.batches += 1;
        attempt.ranges.extend(work.reflection_range());
        self.attempted = Some(attempt);
        let task = runtime.0.spawn(async move {
            // Wake on cancellation as well as successful or failed work. Drop the
            // sender before waking so request preparation sees the final state.
            let _notify = notify;
            let done = done;
            let result = work.run(&store, bot, &model).await;
            let state = match &result {
                Ok(WorkOutcome::Prepared) => JobState::Prepared,
                Ok(WorkOutcome::Unchanged) => JobState::Unchanged,
                Ok(WorkOutcome::Discarded) | Err(_) => JobState::Failed,
            };
            // A turn started after the failure diagnostic must see a completed job.
            let _ = done.send(state);
            if let Err(error) = result {
                metheus_daemon_core::logging::failure(
                    "memory_work_failed",
                    "Observational Memory could not update its history",
                    &error,
                );
            }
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
