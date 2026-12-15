use super::chromium::wait_for;
use super::*;
use std::io::Read;
use x11rb::protocol::xproto::KeyButMask;
use x11rb::{
    connection::Connection,
    protocol::xproto::{ConnectionExt, CreateWindowAux, EventMask, WindowClass},
    rust_connection::{DefaultStream, RustConnection},
};

// Install a real client on the newly opened display. Reading Openbox's environment
// is test setup only. Agent-path isolation doesn't isolate same-OS-user processes.
fn client(executor: &Executor, previous: &[i32]) -> (RustConnection, u32) {
    let pid = executor
        .children()
        .into_iter()
        .find(|pid| {
            !previous.contains(pid)
                && fs::read_to_string(format!("/proc/{pid}/comm"))
                    .unwrap()
                    .trim()
                    == "openbox"
        })
        .unwrap();
    let env = fs::read(format!("/proc/{pid}/environ")).unwrap();
    let value = |key: &str| {
        env.split(|b| *b == 0)
            .find_map(|line| str::from_utf8(line).ok()?.strip_prefix(key))
            .unwrap()
    };
    let socket = UnixStream::connect(format!("/tmp/.X11-unix/X{}", value("DISPLAY=:"))).unwrap();
    let auth = fs::read(value("XAUTHORITY=")).unwrap();
    let conn = RustConnection::connect_to_stream_with_auth_info(
        DefaultStream::from_unix_stream(socket).unwrap().0,
        0,
        b"MIT-MAGIC-COOKIE-1".to_vec(),
        auth[auth.len() - 16..].to_vec(),
    )
    .unwrap();
    let window = conn.generate_id().unwrap();
    let events = EventMask::KEY_PRESS
        | EventMask::KEY_RELEASE
        | EventMask::BUTTON_PRESS
        | EventMask::BUTTON_RELEASE
        | EventMask::POINTER_MOTION;
    conn.create_window(
        0,
        window,
        conn.setup().roots[0].root,
        0,
        0,
        900,
        600,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new().event_mask(events),
    )
    .unwrap()
    .check()
    .unwrap();
    conn.map_window(window).unwrap().check().unwrap();
    let active = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    for _ in 0..100 {
        let top = conn
            .get_property(
                false,
                conn.setup().roots[0].root,
                active,
                x11rb::protocol::xproto::AtomEnum::WINDOW,
                0,
                1,
            )
            .unwrap()
            .reply()
            .unwrap();
        if top.value32().and_then(|mut ids| ids.next()) == Some(window)
            && conn.get_input_focus().unwrap().reply().unwrap().focus == window
        {
            return (conn, window);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("Openbox did not focus the test window");
}

pub(super) fn stop(executor: &mut Executor, bot: Uuid, revision: Uuid) -> Uuid {
    let next_revision = Uuid::new_v4();
    assert!(
        matches!(executor.call(bot, Operation::Stop {revision, next_revision}), State::Stopped(ack) if ack.confirms(next_revision))
    );
    next_revision
}

pub(super) fn controller(executor: &mut Executor, bot: Uuid, revision: Uuid) -> UnixStream {
    let lease = Uuid::new_v4();
    let observation = executor.observe(
        bot,
        Operation::Retain {
            revision,
            lease,
            kind: LeaseKind::Controller,
        },
    );
    let mut stream = UnixStream::connect(observation.rfb_socket.unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut version = [0; 12];
    stream.read_exact(&mut version).unwrap();
    assert_eq!(&version, b"RFB 003.008\n");
    stream.write_all(&version).unwrap();
    let mut count = [0];
    stream.read_exact(&mut count).unwrap();
    let mut types = vec![0; usize::from(count[0])];
    stream.read_exact(&mut types).unwrap();
    assert!(types.contains(&1));
    stream.write_all(&[1]).unwrap();
    let mut result = [0; 4];
    stream.read_exact(&mut result).unwrap();
    assert_eq!(result, [0; 4]);
    stream.write_all(&[1]).unwrap();
    let mut init = [0; 24];
    stream.read_exact(&mut init).unwrap();
    assert_eq!(&init[..4], &[5, 0, 3, 32]);
    executor.send(bot, Operation::Release { revision, lease });
    stream
}

#[test]
fn rfb_cut_text_reaches_the_stopped_screens_clipboard() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (conn, window) = client(&executor, &[]);
    let grant = stop(&mut executor, bot, revision);
    let mut stream = controller(&mut executor, bot, grant);
    let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let clipboard = atom(b"CLIPBOARD");
    let property = atom(b"TEST_PASTE");
    let utf8 = atom(b"UTF8_STRING");
    stream.write_all(b"\x06\0\0\0\0\0\0\x04caf\xe9").unwrap();
    wait_for(|| {
        conn.get_selection_owner(clipboard)
            .unwrap()
            .reply()
            .unwrap()
            .owner
            != x11rb::NONE
    });
    conn.convert_selection(window, clipboard, utf8, property, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    wait_for(|| {
        matches!(
            conn.poll_for_event().unwrap(),
            Some(x11rb::protocol::Event::SelectionNotify(_))
        )
    });
    let result = conn
        .get_property(true, window, property, utf8, 0, 64)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(result.value, "café".as_bytes());
}

#[test]
fn rfb_input_and_release_stay_on_the_owning_stopped_screen() {
    let mut executor = Executor::start();
    let [a, b] = [Uuid::new_v4(), Uuid::new_v4()];
    let revision = executor.open(a);
    let (first, window) = client(&executor, &[]);
    let previous = executor.children();
    let other = executor.open(b);
    let (second, _) = client(&executor, &previous);
    let grant = stop(&mut executor, a, revision);
    let other = stop(&mut executor, b, other);
    let mut left = controller(&mut executor, a, grant);
    let mut right = controller(&mut executor, b, other);
    let shift =
        |conn: &RustConnection| conn.query_keymap().unwrap().reply().unwrap().keys[6] & 4 != 0;
    let pointer = || first.query_pointer(window).unwrap().reply().unwrap();
    let key = [4, 1, 0, 0, 0, 0, 0xff, 0xe1];
    left.write_all(&key).unwrap();
    left.write_all(&[5, 1, 2, 138, 1, 154]).unwrap();
    right.write_all(&key).unwrap();
    wait_for(|| shift(&first) && shift(&second) && pointer().mask.contains(KeyButMask::BUTTON1));
    assert_eq!((pointer().root_x, pointer().root_y), (650, 410));
    // A handback must fail closed if the relay hasn't released its input.
    assert!(matches!(
        executor.call(
            a,
            Operation::Resume {
                revision: grant,
                next_revision: Uuid::new_v4()
            }
        ),
        State::TemporarilyUnavailable { .. }
    ));
    left.write_all(&[4, 0, 0, 0, 0, 0, 0xff, 0xe1, 5, 0, 2, 138, 1, 154])
        .unwrap();
    wait_for(|| !shift(&first) && !pointer().mask.contains(KeyButMask::BUTTON1));
    drop(left);
    let grant = stop(&mut executor, a, grant);
    executor.observe(
        a,
        Operation::Resume {
            revision: grant,
            next_revision: Uuid::new_v4(),
        },
    );
    assert!(shift(&second));
    drop(right);
    wait_for(|| !shift(&second));
}

#[test]
fn cancel_and_stop_interrupt_only_the_matching_bots_in_flight_observation() {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let server = bin.path().join("Xtigervnc");
    fs::write(&server, "#!/bin/sh\nexec sleep 30\n").unwrap();
    fs::set_permissions(&server, fs::Permissions::from_mode(0o700)).unwrap();
    let mut executor = Executor::launch(
        Command::new(env!("CARGO_BIN_EXE_metheus-bot-screen-executor"))
            .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display())),
    );
    let [a, b] = [Uuid::new_v4(), Uuid::new_v4()];
    let revision = executor.probe(a, ScreenState::Idle);
    let other = executor.probe(b, ScreenState::Idle);
    for explicit in [true, false] {
        let observation = executor.send(a, Operation::Screenshot { revision });
        for _ in 0..100 {
            if !executor.children().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(executor.children().len(), 1);
        let start = std::time::Instant::now();
        executor.send(
            b,
            Operation::Cancel {
                target: observation.id,
            },
        );
        assert_eq!(executor.probe(b, ScreenState::Idle), other);
        assert!(matches!(
            executor.call(
                a,
                Operation::Stop {
                    revision: Uuid::new_v4(),
                    next_revision: Uuid::new_v4()
                }
            ),
            State::TemporarilyUnavailable { .. }
        ));
        assert_eq!(executor.children().len(), 1);
        let next_revision = Uuid::new_v4();
        let transition = executor.send(
            a,
            if explicit {
                Operation::Cancel {
                    target: observation.id,
                }
            } else {
                Operation::Stop {
                    revision,
                    next_revision,
                }
            },
        );
        assert!(matches!(
            executor.receive(&observation),
            State::Interrupted { .. }
        ));
        assert!(executor.children().is_empty());
        if !explicit {
            assert!(matches!(
                executor.receive(&transition),
                State::TemporarilyUnavailable {
                    screen: Some(ScreenState::Idle)
                }
            ));
            assert!(
                matches!(executor.call(a,Operation::Probe{}),State::Paused {revision:ack,..} if ack==next_revision)
            );
        }
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}

#[test]
fn a_full_queue_does_not_block_other_screens() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (conn, _) = client(&executor, &[]);
    let other = Uuid::new_v4();
    let other_revision = executor.open(other);
    // Hold one operation in flight while the remaining requests fill its queue.
    conn.grab_server().unwrap().check().unwrap();
    let capture = executor.send(bot, Operation::Screenshot { revision });
    for _ in 0..128 {
        executor.send(bot, Operation::Open { revision });
    }
    assert!(matches!(
        executor.call(bot, Operation::Open { revision }),
        State::QueueFull { .. }
    ));
    executor.observe(
        other,
        Operation::Windows {
            revision: other_revision,
        },
    );
    conn.ungrab_server().unwrap().check().unwrap();
    assert!(matches!(
        executor.receive(&capture),
        State::Available { .. }
    ));
}

#[test]
fn deletion_ends_a_frozen_desktop_and_leaves_other_screens_working() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (conn, _) = client(&executor, &[]);
    let other = Uuid::new_v4();
    let other_revision = executor.open(other);
    // Never release the grab. Only ending the desktop can free the worker.
    conn.grab_server().unwrap().check().unwrap();
    let capture = executor.send(bot, Operation::Screenshot { revision });
    assert_eq!(executor.probe(bot, ScreenState::Active), revision);
    let open = executor.send(bot, Operation::Open { revision });
    let delete = executor.send(bot, Operation::Delete {});
    assert!(matches!(
        executor.receive(&capture),
        State::Interrupted { .. }
    ));
    assert!(matches!(executor.receive(&delete), State::Deleted {}));
    assert!(matches!(
        executor.receive(&open),
        State::TemporarilyUnavailable { .. }
    ));
    assert_ne!(executor.probe(bot, ScreenState::Idle), revision);
    executor.observe(
        other,
        Operation::Windows {
            revision: other_revision,
        },
    );
}

#[test]
fn a_pending_stop_fences_later_requests_while_an_active_observation_drains() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (conn, _) = client(&executor, &[]);
    // Hold the server until the requests have crossed the executor socket.
    // The reader must still be able to fence the Bot and answer probes.
    conn.grab_server().unwrap().check().unwrap();
    let capture = executor.send(bot, Operation::Screenshot { revision });
    assert_eq!(executor.probe(bot, ScreenState::Active), revision);
    let next_revision = Uuid::new_v4();
    let transition = executor.send(
        bot,
        Operation::Stop {
            revision,
            next_revision,
        },
    );
    let second = executor.send(
        bot,
        Operation::Stop {
            revision,
            next_revision: Uuid::new_v4(),
        },
    );
    let probe = executor.send(bot, Operation::Probe {});
    // Force processing of both stop requests before allowing the X reply.
    let competing = executor.receive(&second);
    let fenced = executor.receive(&probe);
    conn.ungrab_server().unwrap().check().unwrap();
    assert!(matches!(competing, State::TransitionInProgress { .. }));
    assert!(matches!(fenced, State::Paused { .. }));
    assert!(matches!(
        executor.receive(&capture),
        State::Interrupted { .. }
    ));
    assert!(
        matches!(executor.receive(&transition),State::Stopped(stop) if stop.confirms(next_revision))
    );
}

#[test]
fn explicit_reopen_requires_a_fresh_stop_and_protects_the_paused_desktop() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.probe(bot, ScreenState::Idle);
    let paused = Uuid::new_v4();
    assert!(matches!(
        executor.call(
            bot,
            Operation::Stop {
                revision,
                next_revision: paused
            }
        ),
        State::TemporarilyUnavailable {
            screen: Some(ScreenState::Idle)
        }
    ));
    assert!(matches!(
        executor.call(bot, Operation::Open { revision: paused }),
        State::Paused {
            screen: Some(ScreenState::Active),
            ..
        }
    ));
    assert!(matches!(
        executor.call(bot, controller_view(paused)),
        State::TemporarilyUnavailable { .. }
    ));
    let grant = stop(&mut executor, bot, paused);
    executor.open(Uuid::new_v4());
    assert!(
        matches!(executor.call(bot, Operation::Probe{}), State::Paused{revision, ..} if revision == grant)
    );
}

#[test]
fn unverified_focus_cannot_grant_control_or_silently_resume() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (conn, _) = client(&executor, &[]);
    // Openbox may immediately undo SetInputFocus(None). Instead remove the
    // independent WM attestation while the real window still owns focus.
    let active = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    conn.delete_property(conn.setup().roots[0].root, active)
        .unwrap()
        .check()
        .unwrap();
    let next_revision = Uuid::new_v4();
    assert!(matches!(
        executor.call(
            bot,
            Operation::Stop {
                revision,
                next_revision
            }
        ),
        State::TemporarilyUnavailable { .. }
    ));
    assert!(
        matches!(executor.call(bot, Operation::Probe {}), State::Paused {revision, ..} if revision == next_revision)
    );
    for op in [
        controller_view(next_revision),
        Operation::Resume {
            revision: next_revision,
            next_revision: Uuid::new_v4(),
        },
    ] {
        assert!(matches!(
            executor.call(bot, op),
            State::TemporarilyUnavailable { .. }
        ));
    }
}

#[test]
fn only_the_stopped_revision_can_observe_until_explicit_handback() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let _client = client(&executor, &[]);
    assert!(matches!(
        executor.call(bot, controller_view(revision)),
        State::TemporarilyUnavailable { .. }
    ));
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
    let paused = Uuid::new_v4();
    let transition = executor.send(
        bot,
        Operation::Stop {
            revision,
            next_revision: paused,
        },
    );
    assert!(matches!(executor.receive(&retain), State::Released { .. }));
    assert!(matches!(executor.receive(&transition), State::Stopped(_)));
    for op in [
        Operation::Stop {
            revision,
            next_revision: Uuid::new_v4(),
        },
        Operation::Resume {
            revision,
            next_revision: Uuid::new_v4(),
        },
        controller_view(revision),
    ] {
        assert!(matches!(
            executor.call(bot, op),
            State::TemporarilyUnavailable { .. }
        ));
    }
    for op in [
        Operation::Probe {},
        Operation::Thumbnail { revision: paused },
        Operation::Retain {
            revision: paused,
            lease,
            kind: LeaseKind::Viewer,
        },
        Operation::Screenshot { revision: paused },
        Operation::Windows { revision: paused },
    ] {
        assert!(
            matches!(executor.call(bot, op), State::Paused {revision: ack, ..} if ack == paused)
        );
    }
    let controller = executor.send(bot, controller_view(paused));
    let State::Available { observation, .. } = executor.receive(&controller) else {
        panic!("missing controller view")
    };
    assert!(observation.rfb_socket.is_some());
    let renewed = Uuid::new_v4();
    let transition = executor.send(
        bot,
        Operation::Stop {
            revision: paused,
            next_revision: renewed,
        },
    );
    assert!(matches!(
        executor.receive(&controller),
        State::Released { .. }
    ));
    assert!(matches!(executor.receive(&transition), State::Stopped(ack) if ack.confirms(renewed)));
    for op in [
        Operation::Stop {
            revision: renewed,
            next_revision: paused,
        },
        Operation::Resume {
            revision: renewed,
            next_revision: revision,
        },
    ] {
        assert!(matches!(
            executor.call(bot, op),
            State::TemporarilyUnavailable { .. }
        ));
    }
    let next_revision = Uuid::new_v4();
    executor.observe(
        bot,
        Operation::Resume {
            revision: renewed,
            next_revision,
        },
    );
    assert_eq!(executor.probe(bot, ScreenState::Active), next_revision);
    assert!(matches!(
        executor.call(bot, controller_view(renewed)),
        State::TemporarilyUnavailable { .. }
    ));
}
