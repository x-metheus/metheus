use std::env;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr;

use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
};

use super::{child_id, powershell, spawn_child};

pub(in crate::shell) fn command(script: &str) -> Command {
    let system_root =
        PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()));
    powershell::command(&system_root, script)
}

pub(in crate::shell) async fn wait_for_exit(child: &mut Child) -> io::Result<()> {
    // The owned job handle stays valid after Tokio caches the process exit status.
    child.wait().await.map(|_| ())
}

pub(in crate::shell) fn spawn(mut command: Command) -> io::Result<(Child, ProcessTree)> {
    // The primary thread must stay suspended until the job owns the process tree.
    command.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
    let job = ProcessTree::new()?;
    let child = spawn_child(command)?;
    let process = child
        .raw_handle()
        .ok_or_else(|| io::Error::other("missing shell process handle"))?;
    // SAFETY: both handles remain owned by live values for the call.
    check(unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), process) })?;
    resume_primary_thread(child_id(&child)?)?;
    Ok((child, job))
}

pub(in crate::shell) struct ProcessTree(OwnedHandle);

impl ProcessTree {
    fn new() -> io::Result<Self> {
        // SAFETY: null arguments request an unnamed, non-inheritable job.
        let job = Self(owned_handle(unsafe {
            CreateJobObjectW(ptr::null(), ptr::null())
        })?);
        job.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        Ok(job)
    }

    fn set_limits(&self, flags: u32) -> io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: the job is live and the initialized buffer has the size and type of the requested information class.
        check(unsafe {
            SetInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        })
    }

    pub(in crate::shell) fn stop(&mut self) -> io::Result<()> {
        // SAFETY: the job handle is live for the call.
        check(unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) })
    }

    pub(in crate::shell) fn finish(self) {
        // As on Unix, allow jobs that redirected both streams to outlive the shell.
        let _ = self.set_limits(0);
    }
}

fn resume_primary_thread(process_id: u32) -> io::Result<()> {
    // SAFETY: the system-wide thread snapshot takes no process handle or pointers.
    let snapshot = owned_handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..THREADENTRY32::default()
    };
    // SAFETY: the snapshot is live and entry is a writable buffer with its size set.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        if entry.th32OwnerProcessID == process_id {
            // SAFETY: the child is still owned and has only its suspended initial thread.
            let thread =
                owned_handle(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) })?;
            // SAFETY: the owned thread handle was opened with suspend/resume access.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // SAFETY: the snapshot is still live and entry's size is set again for this call.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        return Err(io::Error::other(
            "could not find the suspended shell thread",
        ));
    }
    Err(error)
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn owned_handle(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful call transferred ownership of a closeable handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}
