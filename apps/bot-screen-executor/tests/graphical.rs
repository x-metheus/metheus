#![cfg(target_os = "linux")]

#[path = "graphical/takeover.rs"]
mod takeover;

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use metheus_bot_screen_protocol::{
    LeaseKind, Observation, Operation, Reply, Request, ScreenState, State,
};
use uuid::Uuid;

#[path = "graphical/chromium.rs"]
mod chromium;

struct Executor {
    child: Child,
    wire: BufReader<UnixStream>,
}

impl Executor {
    fn start() -> Self {
        Self::configured(900)
    }

    fn configured(idle: u32) -> Self {
        Self::launch(
            Command::new(env!("CARGO_BIN_EXE_metheus-bot-screen-executor"))
                .env("METHEUS_BOT_SCREEN_IDLE_SECONDS", idle.to_string()),
        )
    }

    fn launch(command: &mut Command) -> Self {
        let (client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let server = OwnedFd::from(server);
        let child = command
            .stdin(server.try_clone().unwrap())
            .stdout(server)
            .spawn()
            .unwrap();
        Self {
            child,
            wire: BufReader::new(client),
        }
    }

    fn send(&mut self, bot: Uuid, op: Operation) -> Request {
        let request = Request::new(bot, op);
        self.wire
            .get_mut()
            .write_all(&request.encode().unwrap())
            .unwrap();
        request
    }

    fn next_reply(&mut self) -> Reply {
        let mut line = Vec::new();
        self.wire.read_until(b'\n', &mut line).unwrap();
        Reply::decode(&line).unwrap()
    }

    fn receive(&mut self, request: &Request) -> State {
        let reply = self.next_reply();
        assert!(reply.matches(request));
        reply.state
    }

    fn call(&mut self, bot: Uuid, op: Operation) -> State {
        let request = self.send(bot, op);
        self.receive(&request)
    }

    fn observe(&mut self, bot: Uuid, op: Operation) -> Observation {
        let State::Available { observation, .. } = self.call(bot, op) else {
            panic!("observation unavailable")
        };
        observation
    }

    fn probe(&mut self, bot: Uuid, expected: ScreenState) -> Uuid {
        let State::Available {
            revision,
            observation,
        } = self.call(bot, Operation::Probe {})
        else {
            panic!("probe unavailable")
        };
        assert_eq!(observation.screen, Some(expected));
        assert!(observation.screenshots);
        revision
    }

    fn open(&mut self, bot: Uuid) -> Uuid {
        let revision = self.probe(bot, ScreenState::Idle);
        assert!(matches!(
            self.call(bot, Operation::Open { revision }),
            State::Available { .. }
        ));
        assert_eq!(self.probe(bot, ScreenState::Active), revision);
        revision
    }

    fn children(&self) -> Vec<i32> {
        Self::children_of(self.child.id())
    }

    fn children_of(pid: u32) -> Vec<i32> {
        let parent = format!("PPid:\t{pid}");
        fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse().ok()?;
                let status = fs::read_to_string(entry.path().join("status")).ok()?;
                status.lines().any(|line| line == parent).then_some(pid)
            })
            .collect()
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        let _ = self.wire.get_mut().shutdown(Shutdown::Both);
        let _ = self.child.wait();
    }
}

#[test]
fn startup_removes_only_dead_pid_x_locks_and_stale_sockets() {
    use std::{os::unix::net::UnixListener, path::PathBuf};
    fs::create_dir_all("/tmp/.X11-unix").unwrap();
    let mut dead = Command::new("true").spawn().unwrap();
    dead.wait().unwrap();
    let make = |pid: u32| {
        let number = 20000 + Uuid::new_v4().as_u128() % 40000;
        let lock = PathBuf::from(format!("/tmp/.X{number}-lock"));
        let socket = PathBuf::from(format!("/tmp/.X11-unix/X{number}"));
        drop(UnixListener::bind(&socket).unwrap());
        writeln!(fs::File::create_new(&lock).unwrap(), "{pid:10}").unwrap();
        (lock, socket)
    };
    let stale = make(dead.id());
    let live = make(std::process::id());
    let mut executor = Executor::start();
    executor.probe(Uuid::new_v4(), ScreenState::Idle);
    let removed = !stale.0.exists() && !stale.1.exists();
    assert!(live.0.exists() && live.1.exists());
    for path in [stale.0, stale.1, live.0, live.1] {
        let _ = fs::remove_file(path);
    }
    assert!(removed);
}

#[test]
fn shutdown_interrupts_an_unready_server() {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let server = bin.path().join("Xtigervnc");
    fs::write(&server, "#!/bin/sh\nexec sleep 30\n").unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    let mut executor = Executor::launch(
        Command::new(env!("CARGO_BIN_EXE_metheus-bot-screen-executor"))
            .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display())),
    );
    let bot = Uuid::new_v4();
    let revision = executor.probe(bot, ScreenState::Idle);
    executor.send(bot, Operation::Open { revision });
    for _ in 0..50 {
        if !executor.children().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = executor.children()[0];
    let now = std::time::Instant::now();
    drop(executor);
    assert!(now.elapsed() < Duration::from_millis(750));
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
}

#[test]
fn eof_reaps_every_group_including_adopted_grandchildren() {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let wrapper = bin.path().join("openbox");
    // Fork a client that outlives its intermediate parent and ignores TERM.
    fs::write(
        &wrapper,
        "#!/bin/sh\n( trap '' TERM; sleep 30 & )\nexec /usr/bin/openbox \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let mut executor = Executor::launch(
        Command::new(env!("CARGO_BIN_EXE_metheus-bot-screen-executor"))
            .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display())),
    );
    executor.open(Uuid::new_v4());
    executor.open(Uuid::new_v4());
    let children = executor.children();
    drop(executor);
    assert_eq!(children.len(), 6);
    for pid in children {
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    }
}

#[test]
fn forced_executor_death_does_not_leave_running_desktop_services() {
    use nix::{
        sys::{
            prctl,
            signal::{Signal, kill},
            wait::{WaitPidFlag, WaitStatus, waitpid},
        },
        unistd::Pid,
    };
    // Act as init so we can verify and reap both orphaned services ourselves.
    prctl::set_child_subreaper(true).unwrap();
    let mut executor = Executor::start();
    executor.open(Uuid::new_v4());
    let mut services = executor.children();
    assert_eq!(services.len(), 2);
    executor.child.kill().unwrap();
    executor.child.wait().unwrap();
    for _ in 0..100 {
        services.retain(|pid| {
            !matches!(
                waitpid(Pid::from_raw(*pid), Some(WaitPidFlag::WNOHANG)),
                Ok(WaitStatus::Exited(..) | WaitStatus::Signaled(..))
            )
        });
        if services.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    for pid in &services {
        let pid = Pid::from_raw(*pid);
        let _ = kill(pid, Signal::SIGKILL);
        let _ = waitpid(pid, None);
    }
    Executor::start().probe(Uuid::new_v4(), ScreenState::Idle);
    assert!(
        services.is_empty(),
        "orphaned desktop services {services:?}"
    );
}

#[test]
fn parent_death_shuts_down_both_groups_even_with_an_open_socket() {
    use nix::{
        sys::{
            prctl,
            wait::{WaitPidFlag, WaitStatus, waitpid},
        },
        unistd::Pid,
    };
    prctl::set_child_subreaper(true).unwrap();
    let mut daemon = Executor::launch(Command::new("sh").args([
        "-c",
        "exec 3<&0; \"$1\" <&3 3<&- & wait",
        "daemon",
        env!("CARGO_BIN_EXE_metheus-bot-screen-executor"),
    ]));
    daemon.open(Uuid::new_v4());
    daemon.open(Uuid::new_v4());
    let pid = daemon.children()[0];
    let children = Executor::children_of(pid as u32);
    assert_eq!(children.len(), 4);
    daemon.child.kill().unwrap();
    daemon.child.wait().unwrap();
    for _ in 0..100 {
        if matches!(
            waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG)),
            Ok(WaitStatus::Exited(_, 0))
        ) {
            for pid in children {
                assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("executor survived parent death or exited abnormally");
}

#[test]
fn probe_is_stable_and_does_not_start_a_desktop() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.probe(bot, ScreenState::Idle);
    assert_eq!(executor.probe(bot, ScreenState::Idle), revision);
    assert_ne!(executor.probe(Uuid::new_v4(), ScreenState::Idle), revision);
    assert!(executor.children().is_empty());
}

#[test]
fn each_screen_serves_rfb_only_on_its_own_private_socket_until_close() {
    use std::{
        io::Read,
        os::unix::fs::{FileTypeExt, MetadataExt},
        path::Path,
    };

    let root = tempfile::tempdir().unwrap();
    let mut executor = Executor::launch(
        Command::new(env!("CARGO_BIN_EXE_metheus-bot-screen-executor")).env("TMPDIR", root.path()),
    );
    let open_socket = |previous: Option<&Path>| {
        let socket = fs::read_dir(root.path())
            .unwrap()
            .map(|dir| dir.unwrap().path())
            .filter(|dir| dir.is_dir())
            .flat_map(|dir| fs::read_dir(dir).unwrap())
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.metadata().unwrap().file_type().is_socket() && Some(path.as_path()) != previous
            })
            .expect("screen has a dedicated RFB socket");
        for (path, mode) in [(socket.parent().unwrap(), 0o700), (socket.as_path(), 0o600)] {
            let metadata = path.metadata().unwrap();
            assert_eq!(metadata.uid(), nix::unistd::geteuid().as_raw());
            assert_eq!(metadata.mode() & 0o777, mode);
        }
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut greeting = [0; 12];
        stream.read_exact(&mut greeting).unwrap();
        assert_eq!(&greeting, b"RFB 003.008\n");
        socket
    };
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let first = open_socket(None);
    executor.open(Uuid::new_v4());
    let second = open_socket(Some(&first));

    assert_no_tcp_listeners(&executor);
    executor.observe(bot, Operation::Close { revision });
    assert!(!first.exists());
    assert!(UnixStream::connect(&second).is_ok());
    drop(executor);
    assert!(!second.exists());
}

// Match TCP listeners by inode so other services in the same network namespace are ignored.
fn assert_no_tcp_listeners(executor: &Executor) {
    use std::{io::ErrorKind, path::Path};

    let mut listeners = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if !Path::new(table).exists() {
            continue;
        }
        for line in fs::read_to_string(table).unwrap().lines().skip(1) {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields[3] == "0A" {
                listeners.push(format!("socket:[{}]", fields[9]));
            }
        }
    }
    for pid in executor.children() {
        for fd in fs::read_dir(format!("/proc/{pid}/fd")).unwrap() {
            let target = match fd.unwrap().path().read_link() {
                Err(err) if err.kind() == ErrorKind::NotFound => continue, // already closed
                result => result.unwrap(),
            };
            assert!(
                !listeners.iter().any(|socket| target == Path::new(socket)),
                "desktop process {pid} listens on TCP"
            );
        }
    }
}

#[test]
fn desktops_have_independent_process_groups_and_close_rotates_only_one_revision() {
    use nix::unistd::{Pid, getpgid};
    let mut executor = Executor::start();
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let revision = executor.open(a);
    let first = executor.children();
    assert_eq!(first.len(), 2);
    let group = |pid: i32| getpgid(Some(Pid::from_raw(pid))).unwrap();
    assert_eq!(group(first[0]), group(first[1]));
    let other = executor.open(b);
    let both = executor.children();
    assert_eq!(both.len(), 4);
    assert!(
        both.iter()
            .filter(|pid| !first.contains(pid))
            .all(|pid| group(*pid) != group(first[0]))
    );
    assert!(matches!(
        executor.call(a, Operation::Close { revision }),
        State::Available { .. }
    ));
    assert!(executor.children().iter().all(|pid| !first.contains(pid)));
    assert_ne!(executor.probe(a, ScreenState::Idle), revision);
    assert!(matches!(
        executor.call(a, Operation::Open { revision }),
        State::TemporarilyUnavailable { .. }
    ));
    assert_eq!(executor.probe(b, ScreenState::Active), other);
}

#[test]
fn three_bots_open_concurrently_without_evicting_each_other() {
    let mut executor = Executor::start();
    let screens = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()]
        .map(|bot| (bot, executor.probe(bot, ScreenState::Idle)));
    let mut pending = screens
        .map(|(bot, revision)| executor.send(bot, Operation::Open { revision }))
        .to_vec();
    while !pending.is_empty() {
        let reply = executor.next_reply();
        let index = pending
            .iter()
            .position(|request| reply.matches(request))
            .unwrap();
        pending.swap_remove(index);
        assert!(matches!(reply.state, State::Available { .. }));
    }
    for (bot, revision) in screens {
        assert_eq!(executor.probe(bot, ScreenState::Active), revision);
    }
}

#[test]
fn leases_prevent_close_and_idle_reclamation_until_release() {
    let mut executor = Executor::configured(1);
    let a = Uuid::new_v4();
    let revision = executor.open(a);
    let lease = Uuid::new_v4();
    assert!(matches!(
        executor.call(
            a,
            Operation::Retain {
                revision,
                lease,
                kind: LeaseKind::Help
            }
        ),
        State::Available { .. }
    ));
    assert!(matches!(
        executor.call(a, Operation::Close { revision }),
        State::Pinned { .. }
    ));
    std::thread::sleep(Duration::from_millis(1250));
    assert_eq!(executor.probe(a, ScreenState::Active), revision);
    executor.send(a, Operation::Release { revision, lease });
    std::thread::sleep(Duration::from_millis(1500));
    assert!(executor.children().is_empty());
    assert_ne!(executor.probe(a, ScreenState::Idle), revision);
}

fn assert_jpeg(data: String, dimensions: (u16, u16), limit: usize) {
    let bytes = STANDARD.decode(data).unwrap();
    assert!(bytes.len() <= limit);
    let mut decoder = jpeg_decoder::Decoder::new(&bytes[..]);
    decoder.read_info().unwrap();
    let info = decoder.info().unwrap();
    assert_eq!((info.width, info.height), dimensions);
}

#[test]
fn captures_real_windows_only_on_their_own_display() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.probe(bot, ScreenState::Idle);
    let titles = |executor: &mut Executor| {
        executor
            .observe(bot, Operation::Windows { revision })
            .windows
            .unwrap()
    };
    assert!(titles(&mut executor).is_empty());
    let mut client = Command::new("xmessage");
    for pid in executor.children() {
        let env = fs::read(format!("/proc/{pid}/environ")).unwrap();
        for line in env.split(|b| *b == 0) {
            if let Some((key @ ("DISPLAY" | "XAUTHORITY"), value)) =
                str::from_utf8(line).unwrap().split_once('=')
            {
                client.env(key, value);
            }
        }
    }
    let mut window = client
        .args([
            "-title",
            "Only Bot A",
            "-bg",
            "red",
            "-geometry",
            "500x400",
            "Testing",
        ])
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if !titles(&mut executor).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(titles(&mut executor), ["Only Bot A"]);
    let other = Uuid::new_v4();
    let next = executor.open(other);
    assert!(
        executor
            .observe(other, Operation::Windows { revision: next })
            .windows
            .unwrap()
            .is_empty()
    );
    let thumb = executor
        .observe(bot, Operation::Thumbnail { revision })
        .jpeg
        .unwrap();
    assert_jpeg(thumb, (320, 200), 45 * 1024);
    let png = executor
        .observe(bot, Operation::Screenshot { revision })
        .screenshot
        .unwrap();
    let mut decoder = png::Decoder::new(std::io::Cursor::new(STANDARD.decode(png).unwrap()))
        .read_info()
        .unwrap();
    let mut data = vec![0; decoder.output_buffer_size().unwrap()];
    let info = decoder.next_frame(&mut data).unwrap();
    assert_eq!((info.width, info.height), (1280, 800));
    assert!(data.chunks_exact(3).any(|rgb| rgb == [255, 0, 0]));
    window.kill().unwrap();
    window.wait().unwrap();
}

#[test]
fn only_viewer_leases_receive_the_private_xvnc_socket() {
    use std::{io::Read, os::unix::fs::PermissionsExt};

    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    for kind in [LeaseKind::Help, LeaseKind::Viewer] {
        let lease = Uuid::new_v4();
        let observation = executor.observe(
            bot,
            Operation::Retain {
                revision,
                lease,
                kind,
            },
        );
        match kind {
            LeaseKind::Help => assert!(observation.rfb_socket.is_none()),
            LeaseKind::Viewer => {
                let path = observation.rfb_socket.unwrap();
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                let mut stream = UnixStream::connect(path).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut version = [0; 12];
                stream.read_exact(&mut version).unwrap();
                assert_eq!(&version, b"RFB 003.008\n");
            }
        }
        executor.send(bot, Operation::Release { revision, lease });
    }
}

#[test]
fn frames_require_the_exact_live_viewer_lease() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    for kind in [LeaseKind::Help, LeaseKind::Viewer] {
        let lease = Uuid::new_v4();
        let frame = Operation::Frame { revision, lease };
        executor.observe(
            bot,
            Operation::Retain {
                revision,
                lease,
                kind,
            },
        );
        assert!(matches!(
            executor.call(
                bot,
                Operation::Frame {
                    revision,
                    lease: Uuid::new_v4()
                }
            ),
            State::TemporarilyUnavailable { .. }
        ));
        match kind {
            LeaseKind::Help => assert!(matches!(
                executor.call(bot, frame.clone()),
                State::TemporarilyUnavailable { .. }
            )),
            LeaseKind::Viewer => assert_jpeg(
                executor.observe(bot, frame.clone()).jpeg.unwrap(),
                (1280, 800),
                1024 * 1024,
            ),
        }
        executor.send(bot, Operation::Release { revision, lease });
        assert!(matches!(
            executor.call(bot, frame),
            State::TemporarilyUnavailable { .. }
        ));
    }
}

#[test]
fn manager_loss_releases_viewer_and_requires_explicit_reopen() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let lease = Uuid::new_v4();
    let retain = executor.send(
        bot,
        Operation::Retain {
            revision,
            lease,
            kind: LeaseKind::Viewer,
        },
    );
    assert!(matches!(executor.receive(&retain), State::Available { .. }));
    let manager = executor
        .children()
        .into_iter()
        .find(|pid| {
            fs::read_to_string(format!("/proc/{pid}/comm"))
                .unwrap()
                .trim()
                == "openbox"
        })
        .unwrap();
    kill(Pid::from_raw(manager), Signal::SIGKILL).unwrap();
    assert!(matches!(executor.receive(&retain), State::Released { .. }));
    let next = executor.probe(bot, ScreenState::Lost);
    assert_ne!(next, revision);
    assert!(executor.children().is_empty());
    assert!(matches!(
        executor.call(bot, Operation::Screenshot { revision: next }),
        State::TemporarilyUnavailable { .. }
    ));
    assert!(matches!(
        executor.call(bot, Operation::Open { revision: next }),
        State::Available { .. }
    ));
}
