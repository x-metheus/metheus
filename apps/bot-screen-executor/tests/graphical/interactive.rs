use super::*;
use crate::takeover::{controller, stop};

fn manual_click(executor: &mut Executor, bot: Uuid, revision: Uuid) {
    let mut stream = controller(executor, bot, revision);
    stream
        .write_all(&[5, 1, 2, 128, 1, 149, 5, 0, 2, 128, 1, 149])
        .unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    std::io::copy(&mut stream, &mut std::io::sink()).unwrap();
}

fn actions(executor: &mut Executor, bot: Uuid, revision: Uuid) -> Document {
    let page = open(
        executor,
        bot,
        revision,
        &site().replace("fixture", "actions"),
    );
    Document {
        page: page.page,
        url: page.url,
        identity_path: "/identity".into(),
        account: "alice".into(),
    }
}

fn inspect(
    executor: &mut Executor,
    bot: Uuid,
    revision: Uuid,
    doc: &Document,
) -> (String, Vec<metheus_bot_screen_protocol::browser::Element>) {
    let Output::Read { text, elements } = web(
        executor,
        bot,
        revision,
        Action::WebRead(Inspection::SignedIn(doc.clone())),
    ) else {
        panic!("expected controls")
    };
    (text, elements)
}

#[test]
fn fill_and_click_use_single_use_controls_bound_to_bot_page_and_account() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let doc = actions(&mut executor, bot, revision);
    let controls = inspect(&mut executor, bot, revision, &doc).1;
    let fill = |document| Action::WebFill {
        document,
        element: controls[0].element,
        text: "Ada".into(),
    };
    let other = Uuid::new_v4();
    let second = executor.open(other);
    assert!(matches!(
        web(&mut executor, other, second, fill(doc.clone())),
        Output::Result {
            effect: Effect::Stale
        }
    ));
    assert!(matches!(
        web(
            &mut executor,
            bot,
            revision,
            fill(Document {
                account: "bob".into(),
                ..doc.clone()
            })
        ),
        Output::Result {
            effect: Effect::IdentityChanged
        }
    ));
    assert!(matches!(
        web(&mut executor, bot, revision, fill(doc.clone())),
        Output::Result {
            effect: Effect::Verified
        }
    ));
    let click = |element| Action::WebClick {
        document: doc.clone(),
        element,
    };
    assert!(matches!(
        web(&mut executor, bot, revision, click(controls[1].element)),
        Output::Result {
            effect: Effect::Stale
        }
    ));
    let button = inspect(&mut executor, bot, revision, &doc).1[1].element;
    assert!(matches!(
        web(&mut executor, bot, revision, click(button)),
        Output::Result {
            effect: Effect::Uncertain
        }
    ));
    assert!(matches!(
        web(&mut executor, bot, revision, click(button)),
        Output::Result {
            effect: Effect::Stale
        }
    ));
    assert!(
        inspect(&mut executor, bot, revision, &doc)
            .0
            .contains("Ada")
    );
}

#[test]
fn a_changed_session_cookie_invalidates_an_approved_action_even_for_the_same_account() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let document = actions(&mut executor, bot, revision);
    let element = inspect(&mut executor, bot, revision, &document).1[1].element;
    open(
        &mut executor,
        bot,
        revision,
        &document.url.replace("actions", "rotate"),
    );
    let click = Action::WebClick {
        document: document.clone(),
        element,
    };
    assert!(matches!(
        web(&mut executor, bot, revision, click),
        Output::Result {
            effect: Effect::IdentityChanged
        }
    ));
    assert!(
        inspect(&mut executor, bot, revision, &document)
            .0
            .contains("Ready")
    );
}

#[test]
fn upload_delivers_only_a_bounded_regular_workspace_file_without_a_native_picker() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let doc = actions(&mut executor, bot, revision);
    let project = root.path().join("work/projects/test");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("note.txt"), "Approved").unwrap();
    fs::File::create(project.join("large"))
        .unwrap()
        .set_len(1048577)
        .unwrap();
    std::os::unix::fs::symlink(project.join("note.txt"), project.join("link")).unwrap();
    std::os::unix::fs::symlink(&project, project.join("alias")).unwrap();
    fs::write(project.join("small"), "private").unwrap();
    fs::hard_link(project.join("small"), project.join("other")).unwrap();
    for name in ["link", "alias/note.txt", "other", "large", "note.txt"] {
        let element = inspect(&mut executor, bot, revision, &doc).1[2].element;
        let action = Action::WebUpload {
            document: doc.clone(),
            element,
            path: format!("projects/test/{name}"),
        };
        if name == "note.txt" {
            assert!(matches!(
                web(&mut executor, bot, revision, action),
                Output::Result {
                    effect: Effect::Verified
                }
            ));
        } else {
            assert!(matches!(
                executor.call(bot, Operation::Browser { revision, action }),
                State::TemporarilyUnavailable { .. }
            ));
        }
    }
    wait_for(|| {
        inspect(&mut executor, bot, revision, &doc)
            .0
            .contains("note.txt Approved")
    });
}

#[test]
fn a_dispatched_file_chooser_click_is_uncertain_without_leaking_a_picker() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let doc = actions(&mut executor, bot, revision);
    let element = inspect(&mut executor, bot, revision, &doc).1[7].element;
    let click = Action::WebClick {
        document: doc.clone(),
        element,
    };
    assert!(matches!(
        web(&mut executor, bot, revision, click),
        Output::Result {
            effect: Effect::Uncertain
        }
    ));
    assert!(
        inspect(&mut executor, bot, revision, &doc)
            .0
            .contains("Ready")
    );
    let grant = stop(&mut executor, bot, revision);
    let _ = resume(&mut executor, bot, grant);
}

#[test]
fn automation_does_not_accept_or_hang_on_javascript_prompts() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let doc = actions(&mut executor, bot, revision);
    let element = inspect(&mut executor, bot, revision, &doc).1[3].element;
    let start = std::time::Instant::now();
    let click = Action::WebClick {
        document: doc.clone(),
        element,
    };
    assert!(matches!(
        web(&mut executor, bot, revision, click),
        Output::Result {
            effect: Effect::Uncertain
        }
    ));
    assert!(
        inspect(&mut executor, bot, revision, &doc)
            .0
            .contains("Dismissed")
    );
    assert!(start.elapsed() < Duration::from_secs(4));
}

#[test]
fn dialog_after_fill_preserves_uncertainty_even_when_input_was_saved() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let doc = actions(&mut executor, bot, revision);
    let element = inspect(&mut executor, bot, revision, &doc).1[10].element;
    let fill = Action::WebFill {
        document: doc.clone(),
        element,
        text: "saved value".into(),
    };
    assert!(matches!(
        web(&mut executor, bot, revision, fill),
        Output::Result {
            effect: Effect::Uncertain
        }
    ));
    assert!(
        inspect(&mut executor, bot, revision, &doc)
            .0
            .contains("saved value")
    );
}

fn held_navigation(
    executor: &mut Executor,
    bot: Uuid,
    revision: Uuid,
) -> (Request, std::net::TcpStream) {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let action = Action::WebOpen {
        url: format!("http://{}/held", server.local_addr().unwrap()),
    };
    let request = executor.send(bot, Operation::Browser { revision, action });
    server.set_nonblocking(true).unwrap();
    let mut held = None;
    wait_for(|| {
        held = server.accept().ok();
        held.is_some()
    });
    (request, held.unwrap().0)
}

#[test]
fn takeover_requires_chromium_to_acknowledge_cleanup() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let _ = actions(&mut executor, bot, revision);
    let (request, _held) = held_navigation(&mut executor, bot, revision);
    let pid = Pid::from_raw(browser_pid(root.path(), bot));
    kill(pid, Signal::SIGSTOP).unwrap();
    let next_revision = Uuid::new_v4();
    let transition = executor.send(
        bot,
        Operation::Stop {
            revision,
            next_revision,
        },
    );
    assert!(matches!(
        executor.receive(&request),
        State::Interrupted { .. }
    ));
    let result = executor.receive(&transition);
    kill(pid, Signal::SIGCONT).unwrap();
    assert!(matches!(result, State::TemporarilyUnavailable { .. }));
    assert!(matches!(
        executor.call(bot, Operation::Probe {}),
        State::Paused { .. }
    ));
    let _ = stop(&mut executor, bot, next_revision);
}

#[test]
fn takeover_interrupts_a_pending_navigation_before_granting_control() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let doc = actions(&mut executor, bot, revision);
    let (request, _held) = held_navigation(&mut executor, bot, revision);
    let next_revision = Uuid::new_v4();
    let start = std::time::Instant::now();
    let transition = executor.send(
        bot,
        Operation::Stop {
            revision,
            next_revision,
        },
    );
    assert!(matches!(
        executor.receive(&request),
        State::Interrupted { .. }
    ));
    assert!(matches!(executor.receive(&transition), State::Stopped(_)));
    assert!(start.elapsed() < Duration::from_secs(3));
    let action = Action::WebRead(Inspection::SignedIn(doc));
    assert!(matches!(
        executor.call(
            bot,
            Operation::Browser {
                revision: next_revision,
                action
            }
        ),
        State::Paused { .. }
    ));
    let fresh = resume(&mut executor, bot, next_revision);
    assert!(!pages(&mut executor, bot, fresh).is_empty());
}

#[test]
fn automated_and_takeover_downloads_are_bounded_sanitized_and_never_overwrite() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let doc = actions(&mut executor, bot, revision);
    let download = |executor: &mut Executor, index: usize| {
        let element = inspect(executor, bot, revision, &doc).1[index].element;
        web(
            executor,
            bot,
            revision,
            Action::WebDownload {
                document: doc.clone(),
                element,
            },
        )
    };
    let Output::Download { path } = download(&mut executor, 4) else {
        panic!("expected a download")
    };
    assert!(metheus_bot_screen_protocol::browser::owned_download(
        bot, &path
    ));
    let work = root.path().join("work");
    assert_eq!(fs::read_to_string(work.join(&path)).unwrap(), "a,b\n1,2\n");
    fs::write(work.join(&path), "keep").unwrap();
    assert!(matches!(
        download(&mut executor, 5),
        Output::Result {
            effect: Effect::Uncertain
        }
    ));
    let dir = work.join(format!("Downloads/{bot}"));
    let controlled = stop(&mut executor, bot, revision);
    manual_click(&mut executor, bot, controlled);
    wait_for(|| {
        fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| fs::read_to_string(e.path()).as_deref().ok() == Some("a,b\n1,2\n"))
    });
    let _ = resume(&mut executor, bot, controlled);
    assert_eq!(fs::read_to_string(work.join(&path)).unwrap(), "keep");
    let names = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names.len(), 2);
    assert!(
        names
            .iter()
            .all(|n| !n.starts_with('.') && !n.contains(' ') && n.ends_with(".csv"))
    );
}

#[test]
fn takeover_cancels_incomplete_automated_downloads() {
    cancelled_download(6);
}

#[test]
fn takeover_cancels_redirected_downloads() {
    cancelled_download(8);
}

#[test]
fn takeover_cancels_downloads_announced_after_stop() {
    cancelled_download(9);
}

fn cancelled_download(index: usize) {
    use std::io::Read;
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (tx, rx) = std::sync::mpsc::channel();
    let page = open(
        &mut executor,
        bot,
        revision,
        &fixture(Some(tx)).replace("fixture", "actions"),
    );
    let document = Document {
        page: page.page,
        url: page.url,
        account: "alice".into(),
        identity_path: "/identity".into(),
    };
    let element = inspect(&mut executor, bot, revision, &document).1[index].element;
    let action = Action::WebDownload { document, element };
    let request = executor.send(bot, Operation::Browser { revision, action });
    let mut client = rx.recv_timeout(Duration::from_secs(4)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let next_revision = Uuid::new_v4();
    let transition = executor.send(
        bot,
        Operation::Stop {
            revision,
            next_revision,
        },
    );
    assert!(matches!(
        executor.receive(&request),
        State::Interrupted { .. }
    ));
    assert!(matches!(executor.receive(&transition), State::Stopped(_)));
    if index == 9 {
        // The first request only signals that the page scheduled its click.
        client = rx.recv_timeout(Duration::from_secs(4)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
    }
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
    assert_eq!(
        fs::read_dir(root.path().join(format!("work/Downloads/{bot}")))
            .unwrap()
            .count(),
        0
    );
}

fn resume(executor: &mut Executor, bot: Uuid, revision: Uuid) -> Uuid {
    let next_revision = Uuid::new_v4();
    executor.observe(
        bot,
        Operation::Resume {
            revision,
            next_revision,
        },
    );
    next_revision
}

#[test]
fn handback_reissues_page_ids_and_discovers_manual_popups() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let (opened, popup) = std::sync::mpsc::channel();
    let url = fixture(Some(opened)).replace("fixture", "tabs");
    let old = open(&mut executor, bot, revision, &url);
    wait_for(|| {
        executor
            .observe(bot, Operation::Windows { revision })
            .windows
            .unwrap()
            .iter()
            .any(|t| t.contains("Tabs ready"))
    });
    let controlled = stop(&mut executor, bot, revision);
    manual_click(&mut executor, bot, controlled);
    // Wait for the browser to act on the RFB click before handing back.
    let mut request = popup.recv_timeout(Duration::from_secs(5)).unwrap();
    write!(
        request,
        "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nPopup"
    )
    .unwrap();
    drop(request);
    let revision = resume(&mut executor, bot, controlled);
    wait_for(|| {
        pages(&mut executor, bot, revision)
            .iter()
            .any(|p| p.url.ends_with("/popup"))
    });
    let list = pages(&mut executor, bot, revision);
    assert!(list.iter().any(|p| p.url == url && p.page != old.page));
    assert!(matches!(
        web(&mut executor, bot, revision, read(&old)),
        Output::Result {
            effect: Effect::Stale
        }
    ));
}
