use rig_harness::prelude::{Connection, TokioRuntime, Wake};
use tokio::{sync::oneshot, task::JoinHandle};
use uuid::Uuid;

use crate::store::Store;

use super::observer::Work;

#[derive(Default)]
pub(super) struct Job {
    pending: Option<(JoinHandle<()>, oneshot::Receiver<()>)>,
    attempted: Option<u64>,
}

impl Job {
    pub(super) fn ready(&self, turn: u64) -> bool {
        self.attempted != Some(turn) && !self.running()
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
        let wake = wake.clone();
        let (done, finished) = oneshot::channel();
        self.attempted = Some(turn);
        let task = runtime.0.spawn(async move {
            if let Err(error) = work.run(&store, bot, &model).await {
                crate::logging::failure(
                    "memory_work_failed",
                    "Observational Memory could not update its history",
                    &error,
                );
            }
            let _ = done.send(());
            wake.wake();
        });
        self.pending = Some((task, finished));
    }

    pub(super) fn running(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|(task, finished)| finished.is_empty() && !task.is_finished())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some((task, _)) = &self.pending {
            task.abort();
        }
    }
}
