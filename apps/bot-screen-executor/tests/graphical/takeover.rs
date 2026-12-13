use super::*;
use metheus_bot_screen_protocol::{Input, InputEvent};
use x11rb::protocol::{
    Event,
    xproto::{KEY_PRESS_EVENT, KeyButMask},
    xtest::ConnectionExt as _,
};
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

pub(super) fn input(executor: &mut Executor, bot: Uuid, revision: Uuid, event: InputEvent) {
    assert!(matches!(
        executor.call(
            bot,
            Operation::Input {
                revision,
                input: Input::Event { event }
            }
        ),
        State::Delivered { .. }
    ));
}

fn key(code: &str, pressed: bool) -> InputEvent {
    InputEvent::Key {
        code: code.into(),
        pressed,
    }
}

#[test]
fn input_and_drain_stay_on_the_owning_bot_screen() {
    let mut executor = Executor::start();
    let [a, b] = [Uuid::new_v4(), Uuid::new_v4()];
    let revision = executor.open(a);
    let (first, window) = client(&executor, &[]);
    let previous = executor.children();
    let other = executor.open(b);
    let (second, _) = client(&executor, &previous);
    let shift =
        |conn: &RustConnection| conn.query_keymap().unwrap().reply().unwrap().keys[6] & 4 != 0;
    for conn in [&first, &second] {
        conn.xtest_fake_input(KEY_PRESS_EVENT, 50, 0, 0, 0, 0, 0)
            .unwrap()
            .check()
            .unwrap();
        assert!(shift(conn));
    }
    let grant = stop(&mut executor, a, revision);
    assert!(!shift(&first));
    assert!(shift(&second));
    assert_eq!(executor.probe(b, ScreenState::Active), other);
    for (bot, rev, code) in [
        (a, revision, "KeyA"),
        (b, grant, "KeyA"),
        (b, other, "KeyA"),
        (a, grant, "Unknown"),
    ] {
        assert!(matches!(
            executor.call(
                bot,
                Operation::Input {
                    revision: rev,
                    input: Input::Event {
                        event: key(code, true)
                    }
                }
            ),
            State::TemporarilyUnavailable { .. }
        ));
    }
    input(&mut executor, a, grant, key("ShiftLeft", true));
    assert!(shift(&first));
    input(&mut executor, a, grant, InputEvent::Move { x: 640, y: 405 });
    input(
        &mut executor,
        a,
        grant,
        InputEvent::Wheel {
            x: 640,
            y: 405,
            dx: -1,
            dy: 2,
        },
    );
    input(
        &mut executor,
        a,
        grant,
        InputEvent::Button {
            x: 650,
            y: 410,
            button: 1,
            pressed: true,
        },
    );
    let pointer = || first.query_pointer(window).unwrap().reply().unwrap();
    assert_eq!((pointer().root_x, pointer().root_y), (650, 410));
    assert!(pointer().mask.contains(KeyButMask::BUTTON1));
    let mut presses = Vec::new();
    while let Some(event) = first.poll_for_event().unwrap() {
        if let Event::ButtonPress(event) = event {
            presses.push(event.detail);
        }
    }
    assert_eq!(presses, [6, 5, 5, 1]);
    let next_revision = Uuid::new_v4();
    executor.observe(
        a,
        Operation::Resume {
            revision: grant,
            next_revision,
        },
    );
    assert!(!shift(&first));
    assert!(!pointer().mask.contains(KeyButMask::BUTTON1));
    assert!(shift(&second));
    assert_eq!(executor.probe(b, ScreenState::Active), other);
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
fn handback_cancels_pending_text_and_rejects_queued_input_before_acknowledging() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (conn, _) = client(&executor, &[]);
    let revision = stop(&mut executor, bot, revision);
    let clipboard = conn
        .intern_atom(false, b"CLIPBOARD")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let owner = || {
        conn.get_selection_owner(clipboard)
            .unwrap()
            .reply()
            .unwrap()
            .owner
    };
    let paste = executor.send(
        bot,
        Operation::Input {
            revision,
            input: Input::Text {
                text: "pending".into(),
            },
        },
    );
    for _ in 0..100 {
        if owner() != x11rb::NONE {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_ne!(owner(), x11rb::NONE);
    let queued = executor.send(
        bot,
        Operation::Input {
            revision,
            input: Input::Event {
                event: key("ShiftLeft", true),
            },
        },
    );
    let next_revision = Uuid::new_v4();
    let start = std::time::Instant::now();
    let handback = executor.send(
        bot,
        Operation::Resume {
            revision,
            next_revision,
        },
    );
    assert!(matches!(
        executor.receive(&paste),
        State::Interrupted { .. }
    ));
    assert!(matches!(
        executor.receive(&handback),
        State::Available { .. }
    ));
    assert!(matches!(
        executor.receive(&queued),
        State::TemporarilyUnavailable { .. }
    ));
    assert_eq!(owner(), x11rb::NONE);
    assert!(start.elapsed() < Duration::from_millis(400));
    assert_eq!(executor.probe(bot, ScreenState::Active), next_revision);
}

#[test]
fn focused_client_receives_exact_utf8_once() {
    let mut executor = Executor::start();
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (conn, window) = client(&executor, &[]);
    let grant = stop(&mut executor, bot, revision);
    let atom = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
    let (clipboard, utf8, property) = (
        atom(b"CLIPBOARD"),
        atom(b"UTF8_STRING"),
        atom(b"TEST_PASTE"),
    );
    let text = "e\u{301} é 你好 ♥️ 🧑🏿‍💻\n\t\"$\\";
    let request = executor.send(
        bot,
        Operation::Input {
            revision: grant,
            input: Input::Text { text: text.into() },
        },
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut received = None;
    while std::time::Instant::now() < deadline {
        match conn.poll_for_event().unwrap() {
            Some(Event::KeyPress(e)) if e.detail == 55 && e.state.contains(KeyButMask::CONTROL) => {
                conn.convert_selection(window, clipboard, utf8, property, e.time)
                    .unwrap()
                    .check()
                    .unwrap();
            }
            Some(Event::SelectionNotify(e)) => {
                assert_eq!(e.property, property);
                received = Some(
                    conn.get_property(true, window, property, utf8, 0, 4096)
                        .unwrap()
                        .reply()
                        .unwrap()
                        .value,
                );
                break;
            }
            _ => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    assert_eq!(received.as_deref(), Some(text.as_bytes()));
    assert!(matches!(
        executor.receive(&request),
        State::Delivered { .. }
    ));
    assert_eq!(
        conn.get_selection_owner(clipboard)
            .unwrap()
            .reply()
            .unwrap()
            .owner,
        x11rb::NONE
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
