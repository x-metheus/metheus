use super::*;
use metheus_bot_screen_protocol::browser::{Action, Document, Effect, Inspection, Output, Page};
use std::{net::TcpListener, path::Path, thread};

mod interactive;

fn executor(root: &Path) -> Executor {
    fs::create_dir_all(root.join("work")).unwrap();
    let executor = Executor::launch(
        Command::new(env!("CARGO_BIN_EXE_metheus-bot-screen-executor"))
            .env("METHEUS_DAEMON_HOME", root)
            .env("METHEUS_WORKSPACE", root.join("work")),
    );
    executor
        .wire
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    executor
}

fn web(executor: &mut Executor, bot: Uuid, revision: Uuid, action: Action) -> Output {
    executor
        .observe(bot, Operation::Browser { revision, action })
        .web
        .unwrap()
}

fn pages(executor: &mut Executor, bot: Uuid, revision: Uuid) -> Vec<Page> {
    let Output::Pages { pages } = web(executor, bot, revision, Action::WebPages {}) else {
        panic!("expected pages")
    };
    pages
}

fn open(executor: &mut Executor, bot: Uuid, revision: Uuid, url: &str) -> Page {
    let Output::Open(page) = web(executor, bot, revision, Action::WebOpen { url: url.into() })
    else {
        panic!("expected page")
    };
    assert_eq!(page.url, url);
    page
}

fn site() -> String {
    fixture(None)
}

fn fixture(held: Option<std::sync::mpsc::Sender<std::net::TcpStream>>) -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/fixture", server.local_addr().unwrap());
    thread::spawn(move || {
        for stream in server.incoming().flatten() {
            let held = held.clone();
            thread::spawn(move || {
                let mut client = BufReader::new(stream);
                let mut request = String::new();
                while client.read_line(&mut request).unwrap_or(0) > 0
                    && !request.ends_with("\r\n\r\n")
                {}
                if request.starts_with("GET /redirect ") {
                    write!(client.get_mut(), "HTTP/1.1 302 Found\r\nLocation: /slow\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    return;
                }
                if request.starts_with("GET /armed ") || request.starts_with("GET /popup ") {
                    held.unwrap().send(client.into_inner()).unwrap();
                    return;
                }
                if request.starts_with("GET /slow ")
                    && let Some(held) = held
                {
                    let mut stream = client.into_inner();
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=slow.csv\r\nContent-Type: text/csv\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n{}", "x".repeat(16384)).unwrap();
                    held.send(stream).unwrap();
                    return;
                }
                if request.starts_with("GET /file ") || request.starts_with("GET /large ") {
                    let body = if request.starts_with("GET /large ") {
                        "x".repeat(1048577)
                    } else {
                        "a,b\n1,2\n".into()
                    };
                    let _ = write!(
                        client.get_mut(),
                        "HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=\"..bad name.csv\"\r\nContent-Type: text/csv\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    return;
                }
                if request.starts_with("GET /rotate ") {
                    let _ = write!(
                        client.get_mut(),
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: rotation=1; HttpOnly\r\nConnection: close\r\n\r\nRotated"
                    );
                    return;
                }
                let authenticated = request.contains("Cookie: login=alice");
                let (kind, body) = if request.starts_with("GET /identity ") {
                    ("text/plain", if authenticated { "alice" } else { "guest" })
                } else if request.starts_with("GET /actions ") {
                    (
                        "text/html",
                        r#"<meta name=current-user content=alice>
                        <input aria-label=Name><button onclick="document.querySelector('p').textContent=document.querySelector('input').value">Save</button><p>Ready</p>
                        <input type=file onchange="this.files[0].text().then(t => document.querySelector('p').textContent=this.files[0].name+' '+t)">
                        <button onclick="document.querySelector('p').textContent=confirm('Continue?')?'Accepted':'Dismissed'">Ask</button>
                        <a style='display:block;height:100vh' href='/file'>CSV</a><a href='/large'>Large</a><a href='/slow'>Slow</a>
                        <button onclick="document.querySelector('[type=file]').click()">Pick file</button>
                        <a href='/redirect'>Redirect</a>
                        <a href='/slow' onclick="fetch('/armed').catch(()=>{});setTimeout(()=>document.links[2].click(),900);return false">Delayed</a>
                        <input aria-label=Confirm oninput="document.querySelector('p').textContent=this.value;alert('Saved')">"#,
                    )
                } else if request.starts_with("GET /tabs ") {
                    (
                        "text/html",
                        // The controller sends a single real click. Signal readiness only
                        // after the link has had a frame to paint.
                        r#"<a style='display:block;height:100vh' href='/popup' target='_blank'>New tab</a>
                        <script>requestAnimationFrame(() => requestAnimationFrame(() => document.title = 'Tabs ready'))</script>"#,
                    )
                } else if request.starts_with("GET /login ") || authenticated {
                    (
                        "text/html",
                        "<meta name=current-user content=alice><p>Private</p><button>Save</button>",
                    )
                } else {
                    (
                        "text/html",
                        "<title>Offline fixture</title><p>Welcome</p><script>throw 'hidden'</script>",
                    )
                };
                let _ = write!(
                    client.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nSet-Cookie: login=alice; HttpOnly\r\nConnection: close\r\n\r\n{body}"
                );
            });
        }
    });
    url
}

fn read(page: &Page) -> Action {
    Action::WebRead(Inspection::Anonymous {
        page: page.page,
        url: page.url.clone(),
    })
}

#[test]
fn read_without_a_screen_does_not_start_chromium_or_disconnect_the_daemon() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.probe(bot, ScreenState::Idle);
    let action = Action::WebRead(Inspection::Anonymous {
        page: Uuid::new_v4(),
        url: "https://example.test/".into(),
    });
    assert!(matches!(
        executor.call(bot, Operation::Browser { revision, action }),
        State::TemporarilyUnavailable { .. }
    ));
    assert_eq!(executor.probe(bot, ScreenState::Idle), revision);
    assert!(executor.children().is_empty());
}

#[test]
fn anonymous_read_omits_login_credentials_and_rejects_foreign_or_changed_pages() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let url = site();
    open(
        &mut executor,
        bot,
        revision,
        &url.replace("fixture", "login"),
    );
    let mut page = open(&mut executor, bot, revision, &url);
    let Output::Read { text, elements } = web(&mut executor, bot, revision, read(&page)) else {
        panic!("expected anonymous read")
    };
    assert_eq!(text, "Welcome");
    assert!(elements.is_empty());
    let other = Uuid::new_v4();
    let second = executor.open(other);
    open(&mut executor, other, second, &url);
    assert!(matches!(
        web(&mut executor, other, second, read(&page)),
        Output::Result {
            effect: Effect::Stale
        }
    ));
    page.url.push_str("/changed");
    assert!(matches!(
        web(&mut executor, bot, revision, read(&page)),
        Output::Result {
            effect: Effect::Stale
        }
    ));
}

#[test]
fn signed_read_verifies_the_live_account_before_returning_text_and_controls() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let url = site();
    let public = open(&mut executor, bot, revision, &url);
    let page = open(&mut executor, bot, revision, &url);
    let signed = |page: &Page, account: &str| {
        Action::WebRead(Inspection::SignedIn(Document {
            page: page.page,
            url: page.url.clone(),
            account: account.into(),
            identity_path: "/identity".into(),
        }))
    };
    for action in [signed(&page, "bob"), signed(&public, "alice")] {
        assert!(matches!(
            web(&mut executor, bot, revision, action),
            Output::Result {
                effect: Effect::IdentityChanged
            }
        ));
    }
    let Output::Read { text, elements } = web(&mut executor, bot, revision, signed(&page, "alice"))
    else {
        panic!("expected signed read")
    };
    assert!(text.contains("Private"));
    assert_eq!(elements.len(), 1);
    assert_eq!(elements[0].label, "Save");
}

fn browser_pid(root: &Path, bot: Uuid) -> i32 {
    let lock = fs::read_link(root.join(format!("chromium/{bot}/SingletonLock"))).unwrap();
    lock.to_str()
        .unwrap()
        .rsplit_once('-')
        .unwrap()
        .1
        .parse()
        .unwrap()
}

pub(super) fn wait_for(mut condition: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !condition() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out waiting for Chromium"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn key(pid: i32, key: &str) {
    let env = fs::read_to_string(format!("/proc/{pid}/environ")).unwrap();
    let mut focus = Command::new("xdotool");
    focus.args(["getactivewindow", "getwindowpid"]);
    let mut command = Command::new("xdotool");
    for var in ["DISPLAY", "XAUTHORITY"] {
        let value = env
            .split('\0')
            .find_map(|entry| entry.strip_prefix(&format!("{var}=")))
            .unwrap();
        focus.env(var, value);
        command.env(var, value);
    }
    // CDP can report a loaded page before Openbox focuses its window.
    let expected = pid.to_string();
    wait_for(|| {
        let active = focus.output().unwrap();
        active.status.success() && String::from_utf8_lossy(&active.stdout).trim() == expected
    });
    assert!(command.args(["key", key]).status().unwrap().success());
}

#[test]
fn explicit_screen_open_starts_a_visible_chromium_window_for_manual_browsing() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    wait_for(|| {
        executor
            .observe(bot, Operation::Windows { revision })
            .windows
            .unwrap()
            .iter()
            .any(|w| w.contains("Chromium"))
    });
    assert!(pages(&mut executor, bot, revision).is_empty());
}

#[test]
fn lost_paused_screen_reopens_chromium_before_a_fresh_takeover() {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let original = browser_pid(root.path(), bot);
    crate::takeover::stop(&mut executor, bot, revision);
    let manager = executor
        .children()
        .into_iter()
        .find(|pid| {
            fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|s| s.trim() == "openbox")
        })
        .unwrap();
    kill(Pid::from_raw(manager), Signal::SIGKILL).unwrap();
    let mut lost = None;
    wait_for(|| {
        if let State::Paused {
            revision,
            screen: Some(ScreenState::Lost),
        } = executor.call(bot, Operation::Probe {})
        {
            lost = Some(revision);
        }
        lost.is_some()
    });
    let revision = lost.unwrap();
    assert!(matches!(
        executor.call(bot, Operation::Open { revision }),
        State::Paused {
            screen: Some(ScreenState::Active),
            ..
        }
    ));
    assert_ne!(browser_pid(root.path(), bot), original);
    let grant = crate::takeover::stop(&mut executor, bot, revision);
    assert!(
        executor
            .observe(bot, controller_view(grant))
            .rfb_socket
            .is_some()
    );
}

#[test]
fn closing_last_window_preserves_the_screen_and_restarts_only_on_demand() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.open(bot);
    let url = site();
    let first = open(&mut executor, bot, revision, &url);
    let pid = browser_pid(root.path(), bot);
    // The startup about:blank tab can outlive navigation. Close the whole window.
    key(pid, "ctrl+shift+w");
    wait_for(|| !executor.children().contains(&pid));
    assert_eq!(executor.probe(bot, ScreenState::Active), revision);
    assert!(pages(&mut executor, bot, revision).is_empty());
    assert!(
        !root
            .path()
            .join(format!("chromium/{bot}/SingletonLock"))
            .is_symlink()
    );
    let second = open(&mut executor, bot, revision, &url);
    assert_ne!(first.page, second.page);
    assert_ne!(pid, browser_pid(root.path(), bot));
}

#[test]
fn startup_removes_only_dead_local_chromium_locks() {
    let root = tempfile::tempdir().unwrap();
    let host = nix::unistd::gethostname().unwrap().into_string().unwrap();
    let lock = |target: String| {
        let path = root
            .path()
            .join(format!("chromium/{}/SingletonLock", Uuid::new_v4()));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, &path).unwrap();
        path
    };
    let mut dead = Command::new("true").spawn().unwrap();
    dead.wait().unwrap();
    let stale = lock(format!("{host}-{}", dead.id()));
    let live = lock(format!("{host}-{}", std::process::id()));
    let foreign = lock(format!("elsewhere-{}", dead.id()));
    let malformed = lock(format!("{host}-unknown"));
    executor(root.path()).probe(Uuid::new_v4(), ScreenState::Idle);
    assert!(!stale.is_symlink());
    for kept in [live, foreign, malformed] {
        assert!(kept.is_symlink())
    }
}

#[test]
fn browser_crash_clears_only_its_dead_lock_and_page_handles() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let other = Uuid::new_v4();
    let revision = executor.open(bot);
    let second = executor.open(other);
    let url = site();
    let lost = open(&mut executor, bot, revision, &url);
    let kept = open(&mut executor, other, second, &url);
    let live = browser_pid(root.path(), other);
    let pid = browser_pid(root.path(), bot);
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    wait_for(|| !executor.children().contains(&pid));
    assert_eq!(executor.probe(bot, ScreenState::Active), revision);
    assert!(
        !root
            .path()
            .join(format!("chromium/{bot}/SingletonLock"))
            .is_symlink()
    );
    let replacement = open(&mut executor, bot, revision, &url);
    assert_ne!(replacement.page, lost.page);
    assert!(matches!(
        web(&mut executor, bot, revision, read(&lost)),
        Output::Result {
            effect: Effect::Stale
        }
    ));
    assert_eq!(executor.probe(other, ScreenState::Active), second);
    assert_eq!(browser_pid(root.path(), other), live);
    assert_eq!(pages(&mut executor, other, second)[0].page, kept.page);
    assert!(matches!(
        web(&mut executor, other, second, read(&kept)),
        Output::Read { .. }
    ));
}

#[test]
fn two_bots_have_private_profiles_displays_and_workspace_downloads() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let mut displays = std::collections::HashSet::new();
    let mut bots = vec![];
    for bot in [Uuid::new_v4(), Uuid::new_v4()] {
        let revision = executor.open(bot);
        let page = open(&mut executor, bot, revision, &site());
        let pid = browser_pid(root.path(), bot);
        let flags = fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap();
        assert!(!flags.contains("--no-sandbox"));
        assert!(flags.contains("--remote-debugging-pipe"));
        assert!(flags.contains("--disable-extensions"));
        let env = fs::read_to_string(format!("/proc/{pid}/environ")).unwrap();
        let display = env.split('\0').find(|v| v.starts_with("DISPLAY=")).unwrap();
        assert!(displays.insert(display.to_owned()));
        let download = root.path().join(format!("work/Downloads/{bot}"));
        assert!(download.is_dir());
        let prefs: serde_json::Value = serde_json::from_slice(
            &fs::read(
                root.path()
                    .join(format!("chromium/{bot}/Default/Preferences")),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            prefs["download"]["default_directory"],
            download.to_str().unwrap()
        );
        assert_eq!(prefs["download"]["prompt_for_download"], false);
        bots.push((bot, revision, page));
    }
    for (bot, revision, page) in bots {
        let list = pages(&mut executor, bot, revision);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].page, page.page);
    }
}

#[test]
fn chromium_opens_on_the_bot_screen_and_lists_the_current_page() {
    let root = tempfile::tempdir().unwrap();
    let mut executor = executor(root.path());
    let bot = Uuid::new_v4();
    let revision = executor.probe(bot, ScreenState::Idle);
    assert!(pages(&mut executor, bot, revision).is_empty());
    assert!(executor.children().is_empty());
    let page = open(&mut executor, bot, revision, &site());
    let list = pages(&mut executor, bot, revision);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].page, page.page);
    assert_eq!(list[0].url, page.url);
    let windows = executor
        .observe(bot, Operation::Windows { revision })
        .windows
        .unwrap();
    assert!(
        windows
            .iter()
            .any(|title| title.contains("Offline fixture")),
        "{windows:?}"
    );
}
