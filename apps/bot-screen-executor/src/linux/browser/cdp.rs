//! One pipe pair per browser. Only one command is outstanding on a pipe.
use super::Result;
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
    time::{Duration, Instant},
};

pub(super) struct Cdp {
    pub pid: u32,
    reader: BufReader<PipeReader>,
    writer: PipeWriter,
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
    pub fn spawn(mut command: Command) -> Result<Self> {
        let (input, writer) = io::pipe()?;
        let (reader, output) = io::pipe()?;
        for fd in [writer.as_fd(), reader.as_fd()] {
            fcntl(fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        }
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
        Ok(Self {
            pid,
            reader: BufReader::new(reader),
            writer,
            next: 0,
            deadline: Instant::now(),
        })
    }

    pub fn begin(&mut self) {
        // The daemon allows 20s, including up to 5s for a cold display.
        self.deadline = Instant::now() + Duration::from_secs(14);
    }

    pub fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let mut request = json!({"id":self.next,"method":method,"params":params});
        if let Some(id) = session {
            request["sessionId"] = json!(id);
        }
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(0);
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            ready(&self.writer, PollFlags::POLLOUT, self.deadline)?;
            let written = self.writer.write(rest)?;
            rest = &rest[written..];
        }
        loop {
            let mut message = self.receive()?;
            if message["id"] == self.next && message["sessionId"].as_str() == session {
                return message
                    .get_mut("result")
                    .map(Value::take)
                    .ok_or_else(|| "CDP command failed".into());
            }
        }
    }

    pub fn receive(&mut self) -> Result<Value> {
        let mut frame = Vec::new();
        loop {
            if self.reader.buffer().is_empty() {
                ready(self.reader.get_ref(), PollFlags::POLLIN, self.deadline)?;
            }
            let bytes = self.reader.fill_buf()?;
            if bytes.is_empty() || frame.len() > 4 * 1024 * 1024 {
                return Err("broken CDP pipe".into());
            }
            if let Some(end) = bytes.iter().position(|&b| b == 0) {
                frame.extend_from_slice(&bytes[..end]);
                self.reader.consume(end + 1);
                return Ok(serde_json::from_slice(&frame)?);
            }
            frame.extend_from_slice(bytes);
            let count = bytes.len();
            self.reader.consume(count);
        }
    }
}
