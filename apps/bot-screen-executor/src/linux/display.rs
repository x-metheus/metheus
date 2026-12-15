//! Own one X server, its private cookie and all clients launched in its process group.
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::{
        signal::{Signal, killpg},
        wait::{WaitPidFlag, WaitStatus, waitpid},
    },
    unistd::{Pid, gethostname, getpid, getppid},
};
use std::{
    fs,
    io::{self, Read},
    os::{
        fd::AsFd,
        unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use x11rb::rust_connection::{DefaultStream, RustConnection};

const AUTH: &[u8] = b"MIT-MAGIC-COOKIE-1";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn authority(path: &Path, number: &[u8], cookie: &[u8]) -> io::Result<()> {
    let hostname = gethostname()?;
    let mut record = 256u16.to_be_bytes().to_vec(); // Xauthority FamilyLocal
    for field in [hostname.as_encoded_bytes(), number, AUTH, cookie] {
        record.extend((field.len() as u16).to_be_bytes());
        record.extend(field);
    }
    fs::write(path, record)
}

struct Group(Pid);

impl Drop for Group {
    fn drop(&mut self) {
        let children = Pid::from_raw(-self.0.as_raw());
        let _ = killpg(self.0, Signal::SIGTERM);
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            match waitpid(children, Some(WaitPidFlag::WNOHANG)) {
                Err(Errno::EINTR) => continue,
                Err(_) => return,
                Ok(WaitStatus::StillAlive) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5))
                }
                Ok(WaitStatus::StillAlive) => break,
                Ok(_) => (),
            }
        }
        let _ = killpg(self.0, Signal::SIGKILL);
        while matches!(waitpid(children, None), Ok(_) | Err(Errno::EINTR)) {}
    }
}

pub(super) struct Display {
    pub clients: Clients,
    server: Child,
    manager: Child,
    pub connection: RustConnection,
}

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    // A forced executor exit bypasses Group::drop. Arm each service separately,
    // since Linux clears the parent's death signal on fork.
    let executor = getpid();
    // SAFETY: only Linux prctl/getppid syscalls and stack values between fork
    // and exec. Check parentage after prctl to cover death during spawn.
    unsafe {
        command.pre_exec(move || {
            nix::sys::prctl::set_pdeathsig(Signal::SIGKILL)?;
            if getppid() != executor {
                return Err(io::Error::from_raw_os_error(nix::libc::ESRCH));
            }
            Ok(())
        });
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

// Share one deadline below the daemon's six-second Open timeout. Also poll
// the daemon socket for a hangup, even when startup hasn't produced a byte.
fn startup(
    child: &mut Child,
    deadline: Instant,
    marker: &[u8],
    cancelled: &AtomicBool,
) -> Result<Vec<u8>> {
    let output = child.stdout.as_mut().ok_or("missing startup pipe")?;
    let socket = io::stdin();
    let mut bytes = vec![0; 4096];
    let mut used = 0;
    while !bytes[..used].ends_with(marker) {
        let mut descriptors = [
            PollFd::new(output.as_fd(), PollFlags::POLLIN),
            PollFd::new(socket.as_fd(), PollFlags::empty()),
        ];
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || cancelled.load(Ordering::Acquire) {
            return Err("desktop startup interrupted".into());
        }
        let timeout = PollTimeout::try_from(remaining.min(Duration::from_millis(20)))?;
        if poll(&mut descriptors, timeout)? == 0 {
            continue;
        }
        if descriptors[1].any() != Some(false) {
            return Err("daemon disconnected".into());
        }
        let count = output.read(&mut bytes[used..])?;
        if count == 0 {
            return Err("desktop startup failed".into());
        }
        used += count;
    }
    bytes.truncate(used);
    Ok(bytes)
}

impl Display {
    pub fn start(cancelled: &AtomicBool) -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(5);
        // Restrict access before creating the X cookie or binding the RFB socket.
        let runtime = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let auth = runtime.path().join("Xauthority");
        let mut cookie = vec![0; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut cookie)?;
        authority(&auth, b"", &cookie)?;
        let mut server = command("Xtigervnc")
            .process_group(0)
            .args([
                "-displayfd",
                "1",
                "-nolisten",
                "tcp",
                "-noreset",
                "-geometry",
                "1280x800",
                "-depth",
                "24",
                // RFB has a separate TCP listener. Only the daemon user can
                // reach the Unix socket, so no VNC password is needed.
                "-rfbport",
                "-1",
                "-SecurityTypes",
                "None",
                "-rfbunixmode",
                "0600",
                "-rfbunixpath",
            ])
            .arg(runtime.path().join("rfb.sock"))
            .arg("-auth")
            .arg(&auth)
            .stdout(Stdio::piped())
            .spawn()?;
        let group = Group(Pid::from_raw(server.id() as i32));
        let buf = startup(&mut server, deadline, b"\n", cancelled)?;
        let number: u16 = str::from_utf8(&buf)?.trim().parse()?;
        authority(&auth, number.to_string().as_bytes(), &cookie)?;
        let socket = UnixStream::connect(format!("/tmp/.X11-unix/X{number}"))?;
        let connection = RustConnection::connect_to_stream_with_auth_info(
            DefaultStream::from_unix_stream(socket)?.0,
            0,
            AUTH.to_vec(),
            cookie,
        )?;
        // Openbox publishes _NET_SUPPORTING_WM_CHECK before it manages windows.
        // Wait for its startup callback before allowing the first client to map.
        let clients = Clients {
            group,
            runtime,
            number,
        };
        let mut manager = clients
            .command("openbox")
            .args(["--startup", "/usr/bin/echo ready"])
            .stdout(Stdio::piped())
            .spawn()?;
        startup(&mut manager, deadline, b"ready\n", cancelled)?;
        Ok(Self {
            clients,
            server,
            manager,
            connection,
        })
    }

    pub fn group(&self) -> Pid {
        self.clients.group.0
    }

    pub fn rfb_socket(&self) -> std::path::PathBuf {
        self.clients.runtime.path().join("rfb.sock")
    }

    pub fn alive(&mut self, mut client_exited: impl FnMut(u32)) -> bool {
        // Reap adopted descendants as they exit. Only this group belongs to us.
        let group = Pid::from_raw(-self.clients.group.0.as_raw());
        loop {
            match waitpid(group, Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::StillAlive) => return true,
                Err(Errno::EINTR) => continue,
                Err(_) => return false,
                Ok(status) => {
                    if let Some(pid) = status.pid() {
                        let pid = pid.as_raw() as u32;
                        if [self.server.id(), self.manager.id()].contains(&pid) {
                            return false;
                        }
                        client_exited(pid);
                    }
                }
            }
        }
    }
}

pub(super) struct Clients {
    group: Group,
    runtime: TempDir,
    number: u16,
}

impl Clients {
    /// Attach each client to this display and its cleanup group without
    /// exposing the executor's inherited transport or mutating process env.
    pub fn command(&self, program: &str) -> Command {
        let mut cmd = command(program);
        cmd.process_group(self.group.0.as_raw())
            .env("DISPLAY", format!(":{}", self.number))
            .env("XAUTHORITY", self.runtime.path().join("Xauthority"));
        cmd
    }
}
