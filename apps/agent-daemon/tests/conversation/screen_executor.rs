use super::{
    Daemon, Provider, ReplyStream, bot_id, chat_reply, daemon_home, host_tools, http_client,
    provision_settings, settings_command, tool_discovery_search::load_native,
    unauthenticated_client,
};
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
assert os.environ['METHEUS_BOT_SCREEN_LIMIT'] == '7'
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
        .env("METHEUS_BOT_SCREEN_LIMIT", "7")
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
    host_tools::tool(call, 1, "read", json!({"path":"sample.txt"})).await;
    let read = provider.next().await;
    assert!(host_tools::latest_result(&read).contains("live workspace"));
    chat_reply(read, &mut stream, "It says live workspace.").await;
    daemon.stop().await;
}
