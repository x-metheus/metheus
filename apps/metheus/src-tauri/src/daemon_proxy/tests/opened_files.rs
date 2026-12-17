use std::fs;
use std::path::{Path, PathBuf};

use super::*;

const OTHER_PATH: &str =
    "/bots/ab193370-7814-45b9-9f33-6af3cf97818c/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5";
const OTHER_GET: &str = "GET /bots/ab193370-7814-45b9-9f33-6af3cf97818c/attachments/e30e61e5-aaea-4840-a622-ebe5167d4df5 HTTP/1.1";
const DELETE: &str = "DELETE /bots/ab193370-7814-45b9-9f33-6af3cf97818b HTTP/1.1";

pub(super) fn desktop(
    fixture: &LocalFixture,
    data: &Path,
) -> (App<MockRuntime>, WebviewWindow<MockRuntime>) {
    fixture.app_with(mock_builder().manage(
        crate::daemon_proxy::opened_files::OpenDirectory::start(data),
    ))
}

#[test]
fn next_launch_removes_abandoned_copies_but_preserves_live_and_unowned_files() {
    const DATA: &str = "METHEUS_TEST_OPEN_COPY_DATA";
    let fixture = LocalFixture::new();
    if let Some(data) = std::env::var_os(DATA) {
        let data = Path::new(&data);
        let (_app, window) = desktop(&fixture, data);
        let copy = open_copy(&fixture, &window, ATTACHMENT_PATH, ATTACHMENT_GET);
        fs::write(data.join("abandoned"), copy.to_str().unwrap()).unwrap();
        drop(fixture);
        // Simulate an abrupt exit without running Proxy's destructors.
        std::process::exit(0);
    }
    let data = fixture.home.path();
    let (_app, window) = desktop(&fixture, data);
    let live = open_copy(&fixture, &window, ATTACHMENT_PATH, ATTACHMENT_GET);
    let saved = data.join("saved.txt");
    fs::copy(&live, &saved).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "daemon_proxy::tests::opened_files::next_launch_removes_abandoned_copies_but_preserves_live_and_unowned_files"])
        .env(DATA, data).status().unwrap();
    assert!(status.success());
    let copy = PathBuf::from(fs::read_to_string(data.join("abandoned")).unwrap());
    let root = copy.parent().unwrap();
    assert_eq!(
        root,
        data.canonicalize().unwrap().join("opened-attachments")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [root, &copy] {
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
        }
    }
    assert_eq!(fs::read(&copy).unwrap(), b"private bytes");
    let unknown = root.join(format!("copy-{}.txt", uuid::Uuid::new_v4()));
    fs::write(&unknown, b"unowned").unwrap();
    let _next = desktop(&fixture, data);
    assert_eq!(fs::read(&unknown).unwrap(), b"unowned");
    assert_eq!(fs::read(&saved).unwrap(), b"private bytes");
    assert_eq!(fs::read(&live).unwrap(), b"private bytes");
    assert!(
        !copy.exists(),
        "the crashed desktop's copy survived relaunch"
    );
    assert_eq!(
        fs::read_dir(root).unwrap().count(),
        3,
        "live copy and lock, plus the unowned file"
    );
}

#[test]
fn retirement_and_recovery_preserve_user_replacements() {
    let fixture = LocalFixture::new();
    let data = fixture.home.path();
    let (_app, window) = desktop(&fixture, data);
    let copy = open_copy(&fixture, &window, ATTACHMENT_PATH, ATTACHMENT_GET);
    let saved = data.join("saved.txt");
    fs::rename(&copy, &saved).unwrap();
    fs::write(&copy, b"replacement").unwrap();
    window.state::<CurrentProxy>().get().retire();
    let _next = desktop(&fixture, data);
    assert_eq!(fs::read(&saved).unwrap(), b"private bytes");
    assert_eq!(fs::read(&copy).unwrap(), b"replacement");
}

#[cfg(unix)]
#[test]
fn recovery_never_follows_a_replaced_directory_or_document() {
    use std::os::unix::fs::symlink;

    let fixture = LocalFixture::new();
    let data = fixture.home.path();
    let (_app, window) = desktop(&fixture, data);
    let copy = open_copy(&fixture, &window, ATTACHMENT_PATH, ATTACHMENT_GET);
    let saved = data.join("saved.txt");
    fs::rename(&copy, &saved).unwrap();
    symlink(&saved, &copy).unwrap();
    window.state::<CurrentProxy>().get().retire();
    let _next = desktop(&fixture, data);
    assert!(copy.is_symlink());
    assert_eq!(fs::read(&saved).unwrap(), b"private bytes");

    // Put the original file back alongside its valid, unlocked ownership record.
    fs::remove_file(&copy).unwrap();
    fs::rename(saved, &copy).unwrap();
    let root = copy.parent().unwrap();
    let moved = data.join("moved");
    fs::rename(root, &moved).unwrap();
    symlink(&moved, root).unwrap();
    let _next = desktop(&fixture, data);
    assert!(root.is_symlink());
    assert_eq!(fs::read(&copy).unwrap(), b"private bytes");
}

fn open_copy(
    fixture: &LocalFixture,
    window: &WebviewWindow<MockRuntime>,
    path: &str,
    get: &'static str,
) -> PathBuf {
    let server = fixture.serve_request(get, |request| {
        write_response(&mut request.wire, "200 OK", "private bytes");
    });
    let scope = serde_json::from_value(
        json!({"expectedOrigin":fixture.origin, "connectionGeneration":"0"}),
    )
    .unwrap();
    let (send, copy) = mpsc::channel();
    tauri::async_runtime::block_on(attachments::open_with(
        window.as_ref(),
        scope,
        path.into(),
        None,
        move |path| {
            send.send(path.to_owned()).unwrap();
            Ok(())
        },
    ))
    .unwrap();
    server.join().unwrap();
    copy.try_recv().unwrap()
}

#[test]
fn a_held_launcher_does_not_block_cancellation_or_deletion() {
    let fixture = LocalFixture::new();
    let (_app, window) = desktop(&fixture, fixture.home.path());
    let server = fixture.serve_request(ATTACHMENT_GET, |request| {
        write_response(&mut request.wire, "200 OK", "private bytes");
    });
    let handle: CancellationHandle = serde_json::from_value(json!({
        "expectedOrigin": fixture.origin, "connectionGeneration": "0", "cancellationId": uuid::Uuid::new_v4(),
    })).unwrap();
    let proxy = window.state::<CurrentProxy>().get();
    proxy.register(handle.clone()).unwrap();
    let (started, opened) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let scope = handle.scope.clone();
    let running = window.clone();
    let open = thread::spawn(move || {
        tauri::async_runtime::block_on(attachments::open_with(
            running.as_ref(),
            scope,
            ATTACHMENT_PATH.into(),
            Some(handle.cancellation_id),
            move |path| {
                started.send(path.to_owned()).unwrap();
                wait.recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                Ok(())
            },
        ))
    });
    let copy = opened
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let (done, finished) = mpsc::channel();
    let deletion = fixture.reply(DELETE, "204 No Content", "");
    let origin = fixture.origin.clone();
    let cleanup = thread::spawn(move || {
        proxy.cancel(&handle);
        json_request(
            &window,
            &origin,
            json!({"method":"DELETE", "path":"/bots/ab193370-7814-45b9-9f33-6af3cf97818b"}),
        )
        .unwrap();
        done.send(!copy.exists()).unwrap();
    });
    let removed = finished.recv_timeout(std::time::Duration::from_secs(2));
    release.send(()).unwrap();
    cleanup.join().unwrap();
    server.join().unwrap();
    deletion.join().unwrap();
    assert_eq!(removed, Ok(true));
    assert!(open.join().unwrap().is_err());
}

#[test]
fn deletion_observed_during_an_open_prevents_publication() {
    for refresh in [false, true] {
        let fixture = LocalFixture::new();
        let (_app, window) = desktop(&fixture, fixture.home.path());
        let (sent, requested) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let transfer = fixture.serve_request(ATTACHMENT_GET, move |request| {
            sent.send(()).unwrap();
            wait.recv().unwrap();
            // The client may have already cancelled this transfer.
            let _ = request.wire.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\n\r\nlate",
            );
        });
        let scope = serde_json::from_value(
            json!({"expectedOrigin":fixture.origin, "connectionGeneration":"0"}),
        )
        .unwrap();
        let running = window.clone();
        let opening = thread::spawn(move || {
            let (send, published) = mpsc::channel();
            let result = tauri::async_runtime::block_on(attachments::open_with(
                running.as_ref(),
                scope,
                ATTACHMENT_PATH.into(),
                None,
                move |_| {
                    send.send(()).unwrap();
                    Ok(())
                },
            ));
            (published.try_recv().is_ok(), result)
        });
        requested
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let (server, request) = if refresh {
            (
                fixture.reply("GET /bots HTTP/1.1", "200 OK", "[]"),
                json!({"method":"GET", "path":"/bots"}),
            )
        } else {
            (
                fixture.reply(DELETE, "204 No Content", ""),
                json!({"method":"DELETE", "path":"/bots/ab193370-7814-45b9-9f33-6af3cf97818b"}),
            )
        };
        json_request(&window, &fixture.origin, request).unwrap();
        server.join().unwrap();
        resume.send(()).unwrap();
        transfer.join().unwrap();
        let (published, result) = opening.join().unwrap();
        assert!(!published);
        assert!(result.is_err());
    }
}

#[test]
fn only_a_complete_bot_list_prunes_copies_deleted_on_another_desktop() {
    let fixture = LocalFixture::new();
    let (_app, window) = desktop(&fixture, fixture.home.path());
    let first = open_copy(&fixture, &window, ATTACHMENT_PATH, ATTACHMENT_GET);
    let other = open_copy(&fixture, &window, OTHER_PATH, OTHER_GET);
    let refresh = |body| {
        let server = fixture.reply("GET /bots HTTP/1.1", "200 OK", body);
        json_request(
            &window,
            &fixture.origin,
            json!({"method":"GET", "path":"/bots"}),
        )
        .unwrap();
        server.join().unwrap();
    };
    refresh(r#"[{"id":"ab193370-7814-45b9-9f33-6af3cf97818c"},{"id":"invalid"}]"#);
    assert!(first.exists() && other.exists());
    refresh(r#"[{"id":"ab193370-7814-45b9-9f33-6af3cf97818c","name":"Other"}]"#);
    assert!(!first.exists());
    assert!(other.exists());
    refresh("[]");
    assert!(!other.exists());
}

#[test]
fn only_successful_bot_deletion_removes_all_its_open_copies() {
    let fixture = LocalFixture::new();
    let (_app, window) = desktop(&fixture, fixture.home.path());
    let first = open_copy(&fixture, &window, ATTACHMENT_PATH, ATTACHMENT_GET);
    let second = open_copy(&fixture, &window, ATTACHMENT_PATH, ATTACHMENT_GET);
    let other = open_copy(&fixture, &window, OTHER_PATH, OTHER_GET);
    let delete = || {
        json_request(
            &window,
            &fixture.origin,
            json!({"method":"DELETE", "path":"/bots/ab193370-7814-45b9-9f33-6af3cf97818b"}),
        )
        .unwrap()
    };
    let server = fixture.reply(DELETE, "500 Internal Server Error", "{}");
    assert_eq!(delete()["status"], 500);
    server.join().unwrap();
    assert!(first.exists() && second.exists());
    let server = fixture.reply(DELETE, "204 No Content", "");
    assert_eq!(delete()["status"], 204);
    server.join().unwrap();
    assert!(!first.exists() && !second.exists());
    assert_eq!(std::fs::read(&other).unwrap(), b"private bytes");
    window.state::<CurrentProxy>().get().retire();
    assert!(!other.exists());
}
