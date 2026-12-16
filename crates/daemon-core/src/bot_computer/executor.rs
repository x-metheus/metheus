//! The supervisor owns the only transport. Dropping a caller cancels its request,
//! never the connection or another Bot's work.
use std::{
    collections::{HashMap, HashSet},
    env, io,
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use metheus_bot_screen_protocol::{MAX_REPLY_BYTES, Operation, Reply, Request, State};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch},
    task::JoinHandle,
    time::timeout,
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

// Leave room for the executor to report its per-Bot queue limit (128 waiting).
const CAPACITY: usize = 256;
const CLOSED: io::ErrorKind = io::ErrorKind::BrokenPipe;

pub struct Executor {
    pub(super) client: Client,
    task: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub(super) struct Client {
    send: mpsc::UnboundedSender<Dispatch>,
    slots: Arc<Semaphore>,
    stop: watch::Sender<()>,
    started: tokio::time::Instant,
}

struct Pending {
    request: Request,
    replies: mpsc::Sender<io::Result<State>>,
    slot: Option<OwnedSemaphorePermit>,
}

#[derive(Debug)]
pub(super) enum CallError {
    QueueFull,
    Transport(io::Error),
}

impl From<io::Error> for CallError {
    fn from(error: io::Error) -> Self {
        Self::Transport(error)
    }
}

enum Dispatch {
    Start(Pending),
    Drop(Uuid),
}

/// Optional settings forwarded to the executor, which owns parsing and defaults.
#[derive(Default)]
pub struct ExecutorSettings {
    pub idle_seconds: Option<std::ffi::OsString>,
}

impl Executor {
    /// Start inside the daemon runtime. A configured but missing executable is
    /// still a configured capability, and must report temporarily unavailable.
    pub fn start(binary: &Path, home: &Path, workspace: &Path) -> Self {
        Self::start_with_settings(binary, home, workspace, ExecutorSettings::default())
    }

    pub fn start_with_settings(
        binary: &Path,
        home: &Path,
        workspace: &Path,
        settings: ExecutorSettings,
    ) -> Self {
        let (client, receive) = Client::channel();
        let mut stopped = client.stop.subscribe();
        let mut command = Command::new(binary);
        command.kill_on_drop(true).env_clear().stderr(Stdio::null());
        for key in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SystemRoot",
            "TEMP",
            "TMP",
            "TMPDIR",
            "LANG",
            "LC_ALL",
        ] {
            if let Some(value) = env::var_os(key) {
                command.env(key, value);
            }
        }
        if let Some(seconds) = settings.idle_seconds {
            command.env("METHEUS_BOT_SCREEN_IDLE_SECONDS", seconds);
        }
        command
            .env("METHEUS_DAEMON_HOME", home)
            .env("METHEUS_WORKSPACE", workspace);
        let task = match spawn(command) {
            Ok((mut child, reader, writer)) => Some(tokio::spawn(async move {
                // Drop both halves before waiting. EOF asks the executor to clean
                // up its process groups even on a protocol or transport failure.
                tokio::select! {
                    _ = stopped.changed() => (),
                    _ = child.wait() => return,
                    _ = dispatch(reader, writer, receive) => (),
                }
                if timeout(Duration::from_secs(2), child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            })),
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "Bot Screen executor unavailable");
                None
            }
        };
        Self { client, task }
    }

    pub async fn shutdown(mut self) {
        self.client.stop.send_replace(());
        if let Some(task) = &mut self.task {
            let _ = task.await;
        }
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        self.client.stop.send_replace(());
        // A cancelled drain has exhausted its budget. Dropping the supervisor
        // future also drops its kill-on-drop child instead of detaching it.
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[cfg(unix)]
fn spawn(
    mut command: Command,
) -> io::Result<(Child, impl AsyncRead + Unpin, impl AsyncWrite + Unpin)> {
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    let (parent, child) = UnixStream::pair()?;
    parent.set_nonblocking(true)?;
    let (reader, writer) = tokio::net::UnixStream::from_std(parent)?.into_split();
    // std creates close-on-exec endpoints. Only the child's stdio duplicates
    // survive exec. No pathname, listener or process-wide inheritable fd.
    let child = OwnedFd::from(child);
    let process = command.stdin(child.try_clone()?).stdout(child).spawn()?;
    Ok((process, reader, writer))
}

#[cfg(not(unix))]
fn spawn(
    mut command: Command,
) -> io::Result<(Child, impl AsyncRead + Unpin, impl AsyncWrite + Unpin)> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let reader = child.stdout.take().ok_or(CLOSED)?;
    let writer = child.stdin.take().ok_or(CLOSED)?;
    Ok((child, reader, writer))
}

async fn dispatch(
    reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    mut receive: mpsc::UnboundedReceiver<Dispatch>,
) -> io::Result<()> {
    let mut reader = BufReader::new(reader);
    let mut pending = HashMap::<Uuid, Pending>::new();
    let mut deleted = HashSet::new();
    let mut line = Vec::new();
    loop {
        // read_until is cancellation safe. Charge bytes already received against
        // the same record even when an outgoing command interrupts the read.
        let mut limited = (&mut reader).take((MAX_REPLY_BYTES - line.len()) as u64);
        tokio::select! {
            bytes = limited.read_until(b'\n', &mut line) => {
                if bytes? == 0 { return Err(CLOSED.into()); }
                let size = line.len();
                let reply = Reply::decode(&line)?;
                line.clear();
                let Some(call) = pending.get_mut(&reply.id) else { continue }; // cancelled
                if size > call.request.operation.reply_limit() || !reply.matches(&call.request) {
                    let _ = call.replies.try_send(Err(io::ErrorKind::InvalidData.into()));
                    pending.remove(&reply.id);
                    continue;
                }
                let retained = matches!(call.request.operation,Operation::Retain {..}) && matches!(reply.state,State::Available {..});
                // A retained viewer stays addressable for loss and release, but its
                // request is complete as soon as the first reply arrives.
                call.slot.take();
                let _ = call.replies.try_send(Ok(reply.state));
                if !retained {pending.remove(&reply.id);}
            }
            command = receive.recv() => {
                let line = match command.ok_or(CLOSED)? {
                    Dispatch::Start(call) => {
                        // Serialize the fence with every write, including late viewer
                        // and automation requests admitted before the DB commit.
                        let bot = call.request.bot;
                        if matches!(call.request.operation, Operation::Delete {}) {
                            deleted.insert(bot);
                            pending.retain(|_, other| other.request.bot != bot);
                        } else if deleted.contains(&bot) {
                            continue;
                        }
                        let Ok(line) = call.request.encode() else {continue};
                        pending.insert(call.request.id,call);
                        line
                    }
                    Dispatch::Drop(id) => {
                        let Some(call) = pending.remove(&id) else {continue};
                        let operation = match call.request.operation {
                            Operation::Retain {revision,lease,..} => Operation::Release {revision,lease},
                            _ => Operation::Cancel {target:id},
                        };
                        Request::new(call.request.bot,operation).encode()?
                    }
                };
                timeout(Duration::from_secs(2),writer.write_all(&line)).await??;
            }
        }
    }
}

pub(super) struct Call {
    client: Client,
    id: Uuid,
    replies: mpsc::Receiver<io::Result<State>>,
}

impl Drop for Call {
    fn drop(&mut self) {
        if !self.replies.is_closed() {
            let _ = self.client.send.send(Dispatch::Drop(self.id));
        }
    }
}

impl Call {
    pub(super) async fn lost(&mut self) {
        let _ = self.replies.recv().await;
    }
}

impl Client {
    fn channel() -> (Self, mpsc::UnboundedReceiver<Dispatch>) {
        // Bound Start messages through their first reply. Every admitted call can
        // also enqueue one cancellation or lease release, even under saturation.
        let (send, receive) = mpsc::unbounded_channel();
        let (stop, _) = watch::channel(());
        (
            Self {
                send,
                stop,
                slots: Arc::new(Semaphore::new(CAPACITY)),
                started: tokio::time::Instant::now(),
            },
            receive,
        )
    }

    pub(super) async fn delete(&self, bot: Uuid) -> bool {
        if matches!(
            self.call(bot, Operation::Delete {}).await,
            Ok((State::Deleted {}, _))
        ) {
            return true;
        }
        // A silent peer might still be launching Chromium. Close the transport
        // and wait for the supervisor to reap the child before touching files.
        tracing::error!(
            error_code = "bot_screen_deletion_unconfirmed",
            "Bot Screen teardown unconfirmed, stopping executor"
        );
        self.stop.send_replace(());
        timeout(Duration::from_secs(3), self.stop.closed())
            .await
            .is_ok()
    }

    pub(super) async fn call(
        &self,
        bot: Uuid,
        operation: Operation,
    ) -> Result<(State, Call), CallError> {
        // Teardown must be admitted even if all ordinary slots are occupied.
        let slot = if matches!(operation, Operation::Delete {}) {
            None
        } else {
            Some(
                self.slots
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| CallError::QueueFull)?,
            )
        };
        let seconds = match operation {
            Operation::Browser { .. } => 20,
            Operation::Screenshot { .. } => 10,
            Operation::Open { .. } => 6,
            Operation::Delete {} => 4,
            Operation::Thumbnail { .. } | Operation::Retain { .. } => 2,
            _ => 1,
        };
        let probe = matches!(operation, Operation::Probe {});
        let request = Request::new(bot, operation);
        let id = request.id;
        let (send, replies) = mpsc::channel(2);
        self.send
            .send(Dispatch::Start(Pending {
                request,
                replies: send,
                slot,
            }))
            .map_err(|_| io::Error::from(CLOSED))?;
        let mut call = Call {
            client: self.clone(),
            id,
            replies,
        };
        // Allow the child to initialize once, including when recovering a pause
        // immediately at startup. Never extend later probes of a stalled peer.
        let mut budget = Duration::from_secs(seconds);
        if probe {
            budget = budget.max(Duration::from_secs(6).saturating_sub(self.started.elapsed()));
        }
        let state = timeout(budget, call.replies.recv())
            .await
            .map_err(io::Error::from)?
            .ok_or_else(|| io::Error::from(CLOSED))??;
        if matches!(state, State::QueueFull { .. }) {
            return Err(CallError::QueueFull);
        }
        Ok((state, call))
    }
}
