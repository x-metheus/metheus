//! Daemon shutdown admission, cancellation, and storage drain.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, OwnedRwLockReadGuard, RwLock, RwLockReadGuard, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Instant, timeout_at};

use crate::conversation_writer::ConversationWriter;
use crate::runtime_port::RuntimeShutdown;
use crate::store::Store;

const BUDGET: Duration = Duration::from_secs(5);

/// Running daemon tasks and storage that must be stopped in shutdown order.
pub struct Drain {
    pub runtime: Arc<dyn RuntimeShutdown>,
    pub subscriptions: AbortHandle,
    pub conversations: ConversationWriter,
    pub writer: JoinHandle<()>,
    pub store: Store,
}

#[derive(Clone)]
pub struct Shutdown(Arc<Lifecycle>);

struct Lifecycle {
    request: watch::Sender<Option<ShutdownRequest>>,
    writes: RwLock<()>,
    streams: Arc<RwLock<()>>,
    cancel_work: watch::Sender<bool>,
    work_cancelled: Notify,
    storage_closed: AtomicBool,
    exit_ready: AtomicBool,
}

#[derive(Clone, Copy)]
struct ShutdownRequest {
    deadline: Instant,
    action: ShutdownAction,
}

#[derive(Clone, Copy)]
enum ShutdownAction {
    Exit,
    Restart,
}

impl Shutdown {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Lifecycle {
            request: watch::Sender::new(None),
            writes: RwLock::new(()),
            streams: Arc::new(RwLock::new(())),
            cancel_work: watch::Sender::new(false),
            work_cancelled: Notify::new(),
            storage_closed: AtomicBool::new(false),
            exit_ready: AtomicBool::new(false),
        }))
    }

    /// Holds admission for a write that started before shutdown was requested.
    pub fn admit_write(&self) -> Option<RwLockReadGuard<'_, ()>> {
        let guard = self.0.writes.try_read().ok()?;
        (!self.requested()).then_some(guard)
    }

    /// Holds admission for the lifetime of an active stream.
    pub fn admit_stream(&self) -> Option<OwnedRwLockReadGuard<()>> {
        let guard = self.0.streams.clone().try_read_owned().ok()?;
        (!self.requested()).then_some(guard)
    }

    pub async fn wait_for_request(&self) {
        self.deadline().await;
    }

    /// Stops admission and starts the shutdown budget on the first request.
    pub fn request(&self) {
        self.request_action(ShutdownAction::Exit);
    }

    /// Drains a standalone daemon before replacing the process image.
    pub fn request_restart(&self) {
        self.request_action(ShutdownAction::Restart);
    }

    fn request_action(&self, action: ShutdownAction) {
        self.0.request.send_if_modified(|request| {
            if request.is_some() {
                return false;
            }
            *request = Some(ShutdownRequest {
                deadline: Instant::now() + BUDGET,
                action,
            });
            true
        });
    }

    pub fn requested(&self) -> bool {
        self.0.request.borrow().is_some()
    }

    pub fn restart_requested(&self) -> bool {
        self.0
            .request
            .borrow()
            .is_some_and(|request| matches!(request.action, ShutdownAction::Restart))
    }

    /// Waits for a request and drains the daemon before handing control back to its process owner.
    pub async fn drain(
        self,
        Drain {
            runtime,
            subscriptions,
            conversations,
            writer,
            store,
        }: Drain,
        close_transport: impl Future<Output = ()>,
    ) {
        let deadline = self.deadline().await;
        let writer_abort = writer.abort_handle();
        if timeout_at(deadline, async {
            self.wait_for_streams().await;
            self.request_work_cancellation(runtime.as_ref());
            subscriptions.abort();
            self.wait_for_work_and_writes().await;
            conversations.drain();
            let _ = writer.await;
            store.drain().await;
            close_transport.await;
        })
        .await
        .is_err()
        {
            tracing::warn!("Agent Daemon shutdown deadline reached");
            self.request_work_cancellation(runtime.as_ref());
            subscriptions.abort();
            self.close_storage();
            writer_abort.abort();
        }
        self.0.exit_ready.store(true, Ordering::Release);
        runtime.exit_ready();
    }

    async fn deadline(&self) -> Instant {
        let mut request = self.0.request.subscribe();
        request
            .wait_for(Option::is_some)
            .await
            .expect("shutdown still owns the request sender")
            .expect("shutdown was requested")
            .deadline
    }

    async fn wait_for_streams(&self) {
        let _closed = self.0.streams.write().await;
    }

    fn request_work_cancellation(&self, runtime: &dyn RuntimeShutdown) {
        if self
            .0
            .cancel_work
            .send_if_modified(|requested| !std::mem::replace(requested, true))
        {
            runtime.cancel_work();
        }
    }

    pub fn work_cancellation_requested(&self) -> bool {
        *self.0.cancel_work.borrow()
    }

    pub async fn wait_for_work_cancellation(&self) {
        let _ = self
            .0
            .cancel_work
            .subscribe()
            .wait_for(|cancel| *cancel)
            .await;
    }

    pub fn work_cancelled(&self) {
        self.0.work_cancelled.notify_one();
    }

    async fn wait_for_work_and_writes(&self) {
        self.0.work_cancelled.notified().await;
        // The deadline gate already rejects new writers. This waits for earlier admissions.
        let _drained = self.0.writes.write().await;
    }

    pub(crate) fn close_storage(&self) {
        self.0.storage_closed.store(true, Ordering::Release);
    }

    pub(crate) fn storage_closed(&self) -> bool {
        self.0.storage_closed.load(Ordering::Acquire)
    }

    pub fn exit_ready(&self) -> bool {
        self.0.exit_ready.load(Ordering::Acquire)
    }
}
