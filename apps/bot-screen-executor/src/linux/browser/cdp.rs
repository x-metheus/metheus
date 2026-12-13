//! One private pipe pair per browser. The worker waits for its own request
//! ID while the event reader handles downloads throughout manual Takeover.
use super::{
    Result,
    downloads::{Downloads, Pending},
};
use nix::{
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, PollTimeout, poll},
    unistd::dup2_raw,
};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, PipeReader, PipeWriter, Write},
    os::{
        fd::{AsFd, AsRawFd, IntoRawFd},
        unix::process::CommandExt,
    },
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(super) struct Cdp {
    pub pid: u32,
    messages: mpsc::Receiver<Value>,
    cancelled: Arc<AtomicBool>,
    active: Option<String>,
    world: Option<Value>,
    pub dialog: bool,
    pub dispatched: bool,
    writer: Arc<mpsc::SyncSender<Vec<u8>>>,
    pending: Arc<Pending>,
    next: u64,
    deadline: Instant,
}

fn ready(fd: &impl AsFd, flags: PollFlags, deadline: Instant) -> Result<()> {
    let mut descriptors = [PollFd::new(fd.as_fd(), flags)];
    let wait = deadline
        .checked_duration_since(Instant::now())
        .ok_or("CDP timeout")?;
    if poll(&mut descriptors, PollTimeout::try_from(wait)?)? == 0 {
        return Err("CDP timeout".into());
    }
    Ok(())
}

impl Cdp {
    pub fn spawn(mut command: Command, mut downloads: Downloads) -> Result<Self> {
        let (input, writer) = io::pipe()?;
        let (reader, output) = io::pipe()?;
        fcntl(&writer, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        // The executor already has its transport and display open. Never
        // overwrite either source descriptor when remapping the child's fds.
        if input.as_raw_fd() <= 4 || output.as_raw_fd() <= 4 {
            return Err("missing executor descriptors".into());
        }
        // SAFETY: dup2 is async-signal-safe. Only the child replaces fds 3/4,
        // which must remain open across exec. The source pipes are CLOEXEC.
        unsafe {
            command.pre_exec(move || {
                let _ = dup2_raw(&input, 3)?.into_raw_fd();
                let _ = dup2_raw(&output, 4)?.into_raw_fd();
                Ok(())
            });
        }
        // Display owns and reaps all processes in this group.
        let pid = command.spawn()?.id();
        // One writer serializes browser-level cancellations with potentially
        // multi-frame uploads. Idle downloads cannot depend on a worker job.
        let (commands, outgoing) = mpsc::sync_channel::<Vec<u8>>(16);
        thread::Builder::new()
            .name("chromium-commands".into())
            .spawn(move || {
                let mut writer = writer;
                for bytes in outgoing {
                    if write_message(&mut writer, &bytes).is_err() {
                        break;
                    }
                }
            })?;
        let writer = Arc::new(commands);
        let cancel = Arc::downgrade(&writer);
        let pending = Arc::clone(&downloads.pending);
        let (send, messages) = mpsc::sync_channel(64);
        thread::Builder::new()
            .name("chromium-events".into())
            .spawn(move || {
                let mut reader = BufReader::new(reader);
                while let Ok(message) = read_message(&mut reader) {
                    let method = message["method"].as_str().unwrap_or_default();
                    if matches!(method, "Browser.downloadWillBegin" | "Browser.downloadProgress") {
                        if let Some(guid) = downloads.event(method, &message["params"])
                            && let Some(writer) = cancel.upgrade()
                        {
                            let command = json!({"id":0,"method":"Browser.cancelDownload","params":{"guid":guid}});
                            if writer.send(format!("{command}\0").into_bytes()).is_err() {
                                break;
                            }
                        }
                        continue;
                    }
                    // Unused browser events must not fill the worker's inbox
                    // and block download progress during manual browsing.
                    let relevant = message["id"].as_u64().is_some_and(|id| id != 0)
                        || matches!(method, "Page.lifecycleEvent" | "Page.javascriptDialogOpening"
                            | "Page.fileChooserOpened" | "Target.detachedFromTarget");
                    if relevant && send.send(message).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            pid,
            messages,
            pending,
            cancelled: Arc::default(),
            active: None,
            world: None,
            dialog: false,
            dispatched: false,
            writer,
            next: 0,
            deadline: Instant::now(),
        })
    }

    pub fn begin(&mut self, cancelled: &Arc<AtomicBool>, budget: Duration) {
        self.cancelled = Arc::clone(cancelled);
        self.dialog = false;
        self.dispatched = false;
        self.deadline = Instant::now() + budget;
    }

    pub fn automate(&mut self, session: &str) -> Result<()> {
        self.active = Some(session.into());
        self.call(Some(session), "Page.enable", json!({}))?;
        self.call(
            Some(session),
            "Page.setInterceptFileChooserDialog",
            json!({"enabled":true,"cancel":true}),
        )?;
        Ok(())
    }

    // Always restore native dialog handling before yielding the desktop. The
    // cleanup itself cannot be cancelled by the request it is draining.
    pub fn finish(&mut self) -> Result<()> {
        // Revoke first, even if the target detached before cleanup. Download
        // events belong to the browser and can outlive a page session.
        let cancellation = self.pending.cancel();
        let id = self.active.clone();
        if id.is_none() && cancellation.is_none() {
            return Ok(());
        }
        let session = id.as_deref();
        let interrupted = self.cancelled.load(Ordering::Acquire) || Instant::now() >= self.deadline;
        self.cancelled = Arc::default();
        // Stop has a one-second daemon budget including a possible retry.
        self.deadline = Instant::now()
            + if interrupted {
                Duration::from_millis(400)
            } else {
                Duration::from_secs(2)
            };
        let world = self.world.clone();
        if let Some(cancel) = cancellation {
            if let Some(guid) = cancel.guid {
                self.call(None, "Browser.cancelDownload", json!({"guid":guid}))?;
            }
            if session.is_none() {
                return Ok(());
            }
            self.call(session, "Page.stopLoading", json!({}))?;
        } else if interrupted {
            if let Some(context) = world {
                self.call(session, "Runtime.callFunctionOn", json!({"executionContextId":context,"functionDeclaration":"function(){self.metheusAbort?.abort()}"}))?;
            } else {
                self.call(session, "Page.stopLoading", json!({}))?;
            }
        }
        self.call(
            session,
            "Page.setInterceptFileChooserDialog",
            json!({"enabled":false}),
        )?;
        self.call(session, "Page.disable", json!({}))?;
        self.active = None;
        self.world = None;
        Ok(())
    }

    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<u64> {
        self.next += 1;
        let mut request = json!({"id":self.next,"method":method,"params":params});
        if let Some(id) = session {
            request["sessionId"] = json!(id);
        }
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(0);
        if self.cancelled.load(Ordering::Acquire) || Instant::now() >= self.deadline {
            return Err("CDP interrupted".into());
        }
        self.writer.try_send(bytes)?;
        Ok(self.next)
    }

    pub fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        if method == "Runtime.callFunctionOn" {
            self.world = params.get("executionContextId").cloned();
        }
        let id = self.send(session, method, params)?;
        loop {
            let mut message = self.receive()?;
            if message["id"] == id && message["sessionId"].as_str() == session {
                return message
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or_else(|| "CDP command failed".into());
            }
        }
    }

    pub fn expect_download(&self, frame: String) -> Result<mpsc::Receiver<String>> {
        self.pending.expect(frame, Arc::clone(&self.cancelled))
    }

    pub fn download(&self, rx: mpsc::Receiver<String>) -> Result<String> {
        let deadline = self.deadline.min(Instant::now() + Duration::from_secs(3));
        while Instant::now() < deadline && !self.cancelled.load(Ordering::Acquire) {
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(path) => return Ok(path),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(e) => return Err(e.into()),
            }
        }
        Err("download interrupted".into())
    }

    pub fn receive(&mut self) -> Result<Value> {
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let wait = self
                .deadline
                .checked_duration_since(Instant::now())
                .ok_or("CDP timeout")?;
            let message = match self
                .messages
                .recv_timeout(wait.min(Duration::from_millis(25)))
            {
                Ok(message) => message,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(e) => return Err(e.into()),
            };
            if message["method"] == "Target.detachedFromTarget"
                && message["params"]["sessionId"].as_str() == self.active.as_deref()
            {
                self.active = None;
                self.world = None;
            }
            if message["method"] == "Page.fileChooserOpened" {
                self.dialog = true;
                continue;
            }
            if message["method"] == "Page.javascriptDialogOpening" {
                self.dialog = true;
                self.send(
                    message["sessionId"].as_str(),
                    "Page.handleJavaScriptDialog",
                    json!({"accept":false}),
                )?;
                continue;
            }
            return Ok(message);
        }
    }
}

fn write_message(writer: &mut PipeWriter, mut bytes: &[u8]) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !bytes.is_empty() {
        ready(writer, PollFlags::POLLOUT, deadline)?;
        let written = writer.write(bytes)?;
        bytes = &bytes[written..];
    }
    Ok(())
}

fn read_message(reader: &mut BufReader<PipeReader>) -> Result<Value> {
    let mut frame = Vec::new();
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() || frame.len() > 4 * 1024 * 1024 {
            return Err("broken CDP pipe".into());
        }
        if let Some(end) = bytes.iter().position(|&b| b == 0) {
            frame.extend_from_slice(&bytes[..end]);
            reader.consume(end + 1);
            return Ok(serde_json::from_slice(&frame)?);
        }
        frame.extend_from_slice(bytes);
        let count = bytes.len();
        reader.consume(count);
    }
}
