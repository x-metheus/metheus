use super::{
    Daemon, Provider, ReplyStream, bot_id, chat_reply, daemon_home, host_tools, http_client,
    provision_settings, settings_command, tool_discovery_search::load_native,
    unauthenticated_client,
};
use metheus_daemon_core::instance::LIBRARY_ASSETS;
use serde_json::{Value, json};
use std::{fs, path::Path};

// Python is already required by the repository checks on each supported runner.
pub(super) fn mock(path: &Path, script: &str) {
    fs::write(path.with_extension("py"), script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, "#!/bin/sh\nexec python3 -BS \"${0%.*}.py\" \"$0\"\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    {
        fs::write(path, "@python -BS \"%~dpn0.py\"\r\n").unwrap();
    }
}

#[cfg(unix)]
pub(super) fn scripted(path: &Path) -> tokio::net::TcpListener {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    mock(
        path,
        &format!("PORT = {port}\n{}", include_str!("screen_fixture.py")),
    );
    listener.set_nonblocking(true).unwrap();
    tokio::net::TcpListener::from_std(listener).unwrap()
}

async fn capabilities(daemon: &Daemon, bot: &str) -> Value {
    http_client()
        .get(format!("{}/bots/{bot}/capabilities", daemon.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn delete(daemon: &Daemon, bot: &str) -> reqwest::StatusCode {
    http_client()
        .delete(format!("{}/bots/{bot}", daemon.url))
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn deletion_without_executor_removes_only_the_deleted_bots_profile() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&http_client()).await;
    let other = daemon.create(&http_client()).await;
    let root = daemon_home(&db).join("chromium");
    let unknown = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        delete(&daemon, &unknown).await,
        reqwest::StatusCode::NOT_FOUND
    );
    assert!(!root.exists());
    for id in [bot_id(&bot), bot_id(&other), &unknown] {
        fs::create_dir_all(root.join(id)).unwrap();
        fs::write(root.join(id).join("Cookies"), b"private").unwrap();
    }
    assert_eq!(
        delete(&daemon, bot_id(&bot)).await,
        reqwest::StatusCode::NO_CONTENT
    );
    assert!(!root.join(bot_id(&bot)).exists());
    assert_eq!(
        delete(&daemon, &unknown).await,
        reqwest::StatusCode::NOT_FOUND
    );
    daemon.stop().await;
    let daemon = Daemon::start(&db, &provider).await;
    for id in [bot_id(&other), &unknown] {
        assert_eq!(fs::read(root.join(id).join("Cookies")).unwrap(), b"private");
    }
    daemon.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn deletion_retries_only_marked_library_assets_after_knowledge_cleanup() -> anyhow::Result<()>
{
    use metheus_daemon_core::store::schema;
    use std::os::unix::fs::symlink;
    use uuid::Uuid;

    let dir = tempfile::tempdir()?;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let home = daemon_home(&db);
    let root = home.join(LIBRARY_ASSETS);
    let unknown = Uuid::new_v4();
    let unclaimed = root.join(unknown.to_string());
    fs::create_dir_all(&unclaimed)?;
    fs::write(unclaimed.join("original"), b"preserve")?;
    let knowledge = home.join("knowledge.db");
    fs::File::create(&knowledge)?;
    schema::open_knowledge(&knowledge)?.execute(
        "INSERT INTO library_revisions VALUES (?1, 13)",
        [unknown.as_bytes()],
    )?;
    assert!(!db.exists());
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(
        delete(&daemon, &unknown.to_string()).await,
        reqwest::StatusCode::NOT_FOUND
    );
    let bot = daemon.create(&http_client()).await;
    let id = bot_id(&bot);
    let key = Uuid::parse_str(id)?;
    let linked = root.join(id);
    symlink(&unclaimed, &linked)?;
    let library = rusqlite::Connection::open(&knowledge)?;
    library.execute(
        "INSERT INTO library_revisions VALUES (?1, 7)",
        [key.as_bytes()],
    )?;
    assert_eq!(delete(&daemon, id).await, reqwest::StatusCode::NO_CONTENT);
    assert!(linked.is_symlink());
    assert_eq!(
        library.query_row(
            "SELECT sum(library_revision) FROM library_revisions",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        13
    );
    drop(library);
    daemon.stop().await;

    let pending = || {
        rusqlite::Connection::open(&db)?.query_row(
            "SELECT count(*) FROM pending_library_deletions WHERE bot_id = ?1",
            [key.as_bytes()],
            |row| row.get::<_, i64>(0),
        )
    };
    assert_eq!(pending()?, 1);
    fs::remove_file(&linked)?;
    fs::create_dir(&linked)?;
    fs::write(linked.join("thumbnail"), b"private")?;
    let daemon = Daemon::start(&db, &provider).await;
    assert!(!linked.exists());
    assert_eq!(pending()?, 0);
    daemon.stop().await;

    // A later startup has no authority to sweep even this previously used UUID.
    fs::create_dir(&linked)?;
    let daemon = Daemon::start(&db, &provider).await;
    assert!(linked.exists());
    assert_eq!(fs::read(unclaimed.join("original"))?, b"preserve");
    daemon.stop().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn deletion_retries_only_marked_profiles_and_never_follows_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let first = daemon.create(&http_client()).await;
    let second = daemon.create(&http_client()).await;
    let root = daemon_home(&db).join("chromium");
    let outside = dir.path().join("outside");
    let private = outside.join(bot_id(&first));
    fs::create_dir_all(&private).unwrap();
    fs::write(private.join("Cookies"), b"keep").unwrap();
    symlink(&outside, &root).unwrap();
    assert_eq!(
        delete(&daemon, bot_id(&first)).await,
        reqwest::StatusCode::NO_CONTENT
    );
    assert!(root.is_symlink());
    fs::remove_file(&root).unwrap();
    fs::create_dir(&root).unwrap();
    let linked = root.join(bot_id(&second));
    symlink(&private, &linked).unwrap();
    assert_eq!(
        delete(&daemon, bot_id(&second)).await,
        reqwest::StatusCode::NO_CONTENT
    );
    assert!(linked.is_symlink());
    daemon.stop().await;

    fs::remove_file(&linked).unwrap();
    for id in [bot_id(&first), bot_id(&second)] {
        let profile = root.join(id);
        fs::create_dir(&profile).unwrap();
        symlink(&private, profile.join("Default")).unwrap();
    }
    let unknown = root.join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&unknown).unwrap();
    let daemon = Daemon::start(&db, &provider).await;
    assert!(!root.join(bot_id(&first)).exists());
    assert!(!linked.exists());
    assert!(unknown.exists());
    assert_eq!(fs::read(private.join("Cookies")).unwrap(), b"keep");
    daemon.stop().await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn deletion_defers_a_still_locked_profile_after_executor_loss() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = daemon.create(&http_client()).await;
    let profile = daemon_home(&db).join("chromium").join(bot_id(&bot));
    fs::create_dir_all(&profile).unwrap();
    // A live PID only protects the profile if the lock was made on this host.
    let uname = std::process::Command::new("uname")
        .arg("-n")
        .output()
        .unwrap();
    let host = String::from_utf8(uname.stdout).unwrap();
    let live = format!("{}-{}", host.trim(), std::process::id());
    let replaced = daemon.create(&http_client()).await;
    let stale = daemon_home(&db).join("chromium").join(bot_id(&replaced));
    fs::create_dir_all(&stale).unwrap();
    std::os::unix::fs::symlink(
        format!("replaced-container-{}", std::process::id()),
        stale.join("SingletonLock"),
    )
    .unwrap();
    assert_eq!(
        delete(&daemon, bot_id(&replaced)).await,
        reqwest::StatusCode::NO_CONTENT
    );
    assert!(!stale.exists());

    let lock = profile.join("SingletonLock");
    std::os::unix::fs::symlink(live, &lock).unwrap();
    assert_eq!(
        delete(&daemon, bot_id(&bot)).await,
        reqwest::StatusCode::NO_CONTENT
    );
    assert!(profile.is_dir());
    daemon.stop().await;
    fs::remove_file(lock).unwrap();
    let daemon = Daemon::start(&db, &provider).await;
    assert!(!profile.exists());
    daemon.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn deletion_waits_for_screen_teardown_before_unlinking_the_profile() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let binary = dir.path().join("mock.cmd");
    let listener = scripted(&binary);
    let provider = Provider::start().await;
    let mut command = Daemon::command(&db, &provider);
    command.env("METHEUS_BOT_SCREEN_EXECUTOR", binary);
    let daemon = Daemon::launch(command).await;
    let bot = daemon.create(&http_client()).await;
    let id = bot_id(&bot);
    let profile = daemon_home(&db).join("chromium").join(id);
    fs::create_dir_all(&profile).unwrap();
    let mut deleting = std::pin::pin!(delete(&daemon, id));
    let mut stream = tokio::select! {
        result = &mut deleting => panic!("deletion returned {result} before closing the screen"),
        accepted = listener.accept() => BufReader::new(accepted.unwrap().0),
    };
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["bot"], id);
    assert_eq!(request["op"], "delete");
    assert!(profile.is_dir());
    stream
        .write_all(b"{\"status\":\"deleted\"}\n")
        .await
        .unwrap();
    assert_eq!(deleting.await, reqwest::StatusCode::NO_CONTENT);
    assert!(!profile.exists());
}

#[tokio::test]
async fn deletion_survives_a_crashed_or_silent_executor() {
    for script in ["raise SystemExit(1)", "import sys\nsys.stdin.buffer.read()"] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
        let binary = dir.path().join("mock.cmd");
        mock(&binary, script);
        let provider = Provider::start().await;
        let mut command = Daemon::command(&db, &provider);
        command.env("METHEUS_BOT_SCREEN_EXECUTOR", binary);
        let daemon = Daemon::launch(command).await;
        let bot = daemon.create(&http_client()).await;
        let profile = daemon_home(&db).join("chromium").join(bot_id(&bot));
        fs::create_dir_all(&profile).unwrap();
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            delete(&daemon, bot_id(&bot)),
        )
        .await
        .unwrap();
        assert_eq!(status, reqwest::StatusCode::NO_CONTENT);
        assert!(!profile.exists());
        daemon.stop().await;
    }
}

#[tokio::test]
async fn probe_uses_an_inherited_channel_and_shutdown_waits_for_executor_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("mock.cmd");
    mock(
        &binary,
        r#"
import json, os, pathlib, sys, uuid
if os.name == 'posix':
    import socket
    assert socket.fromfd(0, socket.AF_UNIX, socket.SOCK_STREAM).getsockname() in ('', b'')
    assert os.fstat(0).st_ino == os.fstat(1).st_ino
assert 'OPENAI_API_KEY' not in os.environ
assert os.environ['METHEUS_BOT_SCREEN_IDLE_SECONDS'] == '123'
for line in sys.stdin.buffer:
    request = json.loads(line)
    assert request.pop('operation') == {'op': 'probe'}
    assert request['version'] == 1
    request['state'] = dict(status='available',revision=str(uuid.uuid4()),observation=dict(screen='idle'))
    print(json.dumps(request),flush=True)
pathlib.Path(__file__).with_suffix('.closed').touch()
"#,
    );
    let provider = Provider::start().await;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_BOT_SCREEN_EXECUTOR", &binary)
        .env("METHEUS_BOT_SCREEN_IDLE_SECONDS", "123")
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY)
        .env(
            metheus_daemon_instance::MANAGED_SHUTDOWN_TOKEN_ENV,
            "managed-token",
        );
    let mut daemon = Daemon::launch(command).await;
    let bot = daemon.create(&http_client()).await;
    assert_eq!(
        capabilities(&daemon, bot_id(&bot)).await,
        json!({"botComputer":"available","screen":"idle"})
    );
    let shutdown = http_client()
        .post(format!("{}/internal/shutdown", daemon.url))
        .header("X-Metheus-Shutdown-Token", "managed-token")
        .send()
        .await
        .unwrap();
    assert_eq!(shutdown.status(), reqwest::StatusCode::ACCEPTED);
    tokio::time::timeout(super::DEADLINE, async {
        while daemon.child.0.try_wait().unwrap().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(binary.with_extension("closed").exists());
}

#[tokio::test]
async fn replies_are_correlated_out_of_order_and_cross_bot_payloads_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("mock.cmd");
    mock(
        &binary,
        r#"
import json,sys,uuid
requests = [json.loads(sys.stdin.buffer.readline()) for _ in range(2)]
assert requests[0]['id'] != requests[1]['id']
for request in reversed(requests):
    assert request.pop('operation') == {'op':'probe'}
    request['state'] = dict(status='available', revision=str(uuid.uuid4()), observation=dict(screen='idle'))
    print(json.dumps(request),flush=True)
request = json.loads(sys.stdin.buffer.readline())
request.pop('operation')
request['bot'] = str(uuid.uuid4())
request['state'] = dict(status='available', revision=str(uuid.uuid4()), observation=dict(screen='active'))
print(json.dumps(request),flush=True)
sys.stdin.buffer.read()
"#,
    );
    let provider = Provider::start().await;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_BOT_SCREEN_EXECUTOR", dir.path().join("missing"))
        .arg("--bot-screen-executor")
        .arg(&binary);
    let daemon = Daemon::launch(command).await;
    let first = daemon.create(&http_client()).await;
    let second = daemon.create(&http_client()).await;
    let (a, b) = tokio::join!(
        capabilities(&daemon, bot_id(&first)),
        capabilities(&daemon, bot_id(&second))
    );
    for reply in [a, b] {
        assert_eq!(reply["screen"], "idle");
    }
    assert_eq!(
        capabilities(&daemon, bot_id(&first)).await,
        json!({"botComputer":"temporarily_unavailable"})
    );
    daemon.stop().await;
}

#[tokio::test]
async fn executor_loss_leaves_pairing_chat_and_workspace_tools_available() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("mock.cmd");
    mock(
        &binary,
        r#"
import json,sys,uuid
request = json.loads(sys.stdin.buffer.readline())
assert request.pop('operation') == {'op':'probe'}
request['state'] = dict(status='available',revision=str(uuid.uuid4()),observation=dict(screen='idle'))
print(json.dumps(request),flush=True)
sys.stdin.buffer.readline()
sys.exit(37)
"#,
    );
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    let work = dir.path().join("workspace");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("sample.txt"), "live workspace").unwrap();
    provision_settings(&db);
    fs::write(
        daemon_home(&db).join("config.toml"),
        format!(
            "listen_port = 0\nworkspace = {}\nhost_tools_enabled = true\n{}",
            json!(work),
            super::VAULT_FIXTURE_CONFIG
        ),
    )
    .unwrap();
    let mut provider = Provider::start().await;
    let mut command = settings_command(&db, &provider);
    command
        .env("METHEUS_BOT_SCREEN_EXECUTOR", &binary)
        .env("METHEUS_AGENT_MODEL", super::MODEL)
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    assert_eq!(capabilities(&daemon, id).await["screen"], "idle");
    for _ in 0..2 {
        assert_eq!(
            capabilities(&daemon, id).await,
            json!({"botComputer":"temporarily_unavailable"})
        );
    }
    host_tools::pair(&daemon, &unauthenticated_client(), "After loss").await;
    host_tools::set_permissions(
        &daemon,
        json!({"mode":"run_all","alwaysAsk":[],"allowWithoutAsking":[]}),
    )
    .await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Read sample.txt in the workspace.")
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "read").await;
    host_tools::tool(
        call,
        1,
        "read",
        json!({"target":"bot_computer", "path":"sample.txt"}),
    )
    .await;
    let read = provider.next().await;
    assert!(host_tools::latest_result(&read).contains("live workspace"));
    chat_reply(read, &mut stream, "It says live workspace.").await;
    daemon.stop().await;
}
