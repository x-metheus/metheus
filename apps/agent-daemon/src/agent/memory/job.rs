use std::sync::{Mutex, mpsc};

use rig_harness::prelude::Connection;
use uuid::Uuid;

use crate::store::Store;

use super::observer::Work;

#[derive(Default)]
pub(super) struct Job {
    pending: Option<PendingWork>,
    attempted: Option<u64>,
}

struct PendingWork {
    done: Mutex<mpsc::Receiver<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for PendingWork {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Job {
    pub(super) fn ready(&mut self, turn: u64) -> bool {
        if self.attempted == Some(turn)
            || self
                .pending
                .as_ref()
                .is_some_and(|work| !work.task.is_finished())
        {
            return false;
        }
        self.pending = None;
        true
    }

    pub(super) fn start(
        &mut self,
        turn: u64,
        work: Work,
        store: Store,
        bot: Uuid,
        model: Connection,
        runtime: &tokio::runtime::Handle,
    ) {
        let (send, done) = mpsc::channel();
        self.attempted = Some(turn);
        let task = runtime.spawn(async move {
            if let Err(error) = work.run(&store, bot, &model).await {
                crate::logging::failure(
                    "memory_work_failed",
                    "Observational Memory could not update its history",
                    &error,
                );
            }
            let _ = send.send(());
        });
        self.pending = Some(PendingWork {
            done: Mutex::new(done),
            task,
        });
    }

    pub(super) fn running(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|work| !work.task.is_finished())
    }

    pub(super) fn wait(&mut self, until: std::time::Instant) {
        if let Some(pending) = &mut self.pending {
            let remaining = until.saturating_duration_since(std::time::Instant::now());
            let _ = pending
                .done
                .get_mut()
                .expect("memory wait lock poisoned")
                .recv_timeout(remaining);
        }
    }
}
