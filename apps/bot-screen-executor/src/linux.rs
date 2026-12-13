mod browser;
mod capture;
mod control;
mod dispatch;
mod display;
mod locks;
mod session;

use metheus_bot_screen_protocol::{MAX_REQUEST_BYTES, Request};
use nix::{
    sys::{prctl, signal::Signal},
    unistd::getppid,
};
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    time::Duration,
};

pub fn run() -> io::Result<()> {
    let parent = getppid();
    let stopping = Arc::new(AtomicBool::new(false));
    for signal in [SIGTERM, SIGINT, SIGHUP] {
        flag::register(signal, Arc::clone(&stopping))?;
    }
    prctl::set_pdeathsig(Signal::SIGTERM)?;
    if getppid() != parent {
        return Ok(());
    }
    prctl::set_child_subreaper(true)?;
    let mut screens = dispatch::Screens::new()?;
    locks::clean_stale();
    browser::clean_stale();
    let socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    let mut reader = BufReader::new(socket);
    let mut writer = io::stdout().lock();
    let mut line = Vec::new();
    while !stopping.load(Ordering::Relaxed) {
        let mut record = reader
            .by_ref()
            .take((MAX_REQUEST_BYTES - line.len()) as u64);
        match record.read_until(b'\n', &mut line) {
            Ok(0) => return Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                screens.maintain(&mut writer)?;
                continue;
            }
            Err(e) => return Err(e),
            Ok(_) => (),
        }
        let request = Request::decode(&line)?;
        line.clear();
        screens.maintain(&mut writer)?;
        if let Some(state) = screens.dispatch(&request) {
            writer.write_all(&request.reply(state)?)?;
        }
    }
    Ok(())
}
