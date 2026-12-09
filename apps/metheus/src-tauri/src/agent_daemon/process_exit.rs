//! Watches a specific process even when it is a child of a previous desktop launch.

use std::io;
use std::num::NonZeroU32;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn unix_pid(pid: NonZeroU32) -> io::Result<rustix::process::Pid> {
    i32::try_from(pid.get())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid Agent Daemon PID"))
}

#[cfg(target_os = "linux")]
pub(super) fn watch(pid: NonZeroU32) -> io::Result<impl FnMut() -> io::Result<bool>> {
    use rustix::event::{poll, PollFd, PollFlags, Timespec};
    use rustix::process::{pidfd_open, PidfdFlags};

    let process = pidfd_open(unix_pid(pid)?, PidfdFlags::empty())?;
    Ok(move || {
        let mut fds = [PollFd::new(&process, PollFlags::IN)];
        poll(&mut fds, Some(&Timespec::default()))?;
        Ok(fds[0].revents().contains(PollFlags::IN))
    })
}

#[cfg(target_os = "macos")]
pub(super) fn watch(pid: NonZeroU32) -> io::Result<impl FnMut() -> io::Result<bool>> {
    use std::mem::MaybeUninit;
    use std::time::Duration;

    use rustix::event::kqueue::{kevent, kqueue, Event, EventFilter, EventFlags, ProcessEvents};
    use rustix::io::{fcntl_setfd, FdFlags};

    let queue = kqueue()?;
    fcntl_setfd(&queue, FdFlags::CLOEXEC)?;
    let exit = Event::new(
        EventFilter::Proc {
            pid: unix_pid(pid)?,
            flags: ProcessEvents::EXIT,
        },
        EventFlags::ADD | EventFlags::ONESHOT,
        std::ptr::null_mut(),
    );
    // SAFETY: The change watches a process ID and refers to no file descriptors.
    unsafe {
        kevent(
            &queue,
            &[exit],
            &mut [] as &mut [Event],
            Some(Duration::ZERO),
        )
    }?;
    Ok(move || {
        let mut events = [MaybeUninit::<Event>::uninit(); 1];
        // SAFETY: The queue contains only our process filter and this call adds no watches.
        let (events, _) = unsafe { kevent(&queue, &[], &mut events[..], Some(Duration::ZERO)) }?;
        Ok(!events.is_empty())
    })
}

#[cfg(windows)]
pub(super) fn watch(pid: NonZeroU32) -> io::Result<impl FnMut() -> io::Result<bool>> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    // SAFETY: OpenProcess takes a numeric PID and returns a new handle on success.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid.get()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The non-null handle is owned by this caller and must be closed once.
    let process = unsafe { OwnedHandle::from_raw_handle(handle) };
    Ok(move || {
        // SAFETY: The owned process handle stays valid through the nonblocking wait.
        match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(super) fn watch(_pid: NonZeroU32) -> io::Result<fn() -> io::Result<bool>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "watching the Agent Daemon process is unsupported on this platform",
    ))
}
