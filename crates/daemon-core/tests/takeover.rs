#![cfg(all(target_os = "linux", feature = "test-util"))]

use futures::{Stream, StreamExt};
use metheus_daemon_core::{
    bot_computer::{Action, BotComputer, BotComputerStatus, ControlError, Executor},
    store::Store,
    stream_event::StreamEvent,
};
use std::{path::Path, pin::Pin, time::Duration};
use tokio::{io::AsyncReadExt, runtime::Handle, time::timeout};
use uuid::Uuid;

async fn status(
    mut feed: Pin<&mut impl Stream<Item = StreamEvent>>,
    expected: &str,
) -> (Uuid, Uuid) {
    loop {
        let event = timeout(Duration::from_secs(8), feed.next())
            .await
            .unwrap()
            .unwrap();
        let state: serde_json::Value = serde_json::from_str(&event.data).unwrap();
        if matches!(state["status"].as_str(), Some("stopping" | "handing_back")) {
            continue;
        }
        assert_eq!(state["status"], expected, "{state}");
        assert_eq!(state["controller"], expected == "controlled");
        return (
            state["connection"].as_str().unwrap().parse().unwrap(),
            state["revision"].as_str().unwrap().parse().unwrap(),
        );
    }
}

#[tokio::test]
#[ignore = "requires the Linux graphical CI job's executor binary and Chromium"]
async fn deleting_a_controlled_screen_reaps_chromium_and_preserves_other_profiles_and_downloads() {
    use metheus_daemon_core::bot_computer::Profiles;
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir_in(dir.path()).unwrap();
    let db = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    let store = Store::open(db.path()).unwrap();
    let binary = std::env::var_os("TEST_BOT_SCREEN_EXECUTOR").unwrap();
    let executor = Executor::start(Path::new(&binary), dir.path(), workspace.path());
    let computer = BotComputer::new(Some(&executor), &store, &Handle::current());
    let home =
        cap_std::fs::Dir::open_ambient_dir(dir.path(), cap_std::ambient_authority()).unwrap();
    let profiles = Profiles::recover(&store, home, Some(&executor)).await;
    let bot = store.create_bot("Ada".into()).await.unwrap().id;
    let other = store.create_bot("Grace".into()).await.unwrap().id;
    computer.open_screen(bot).await.unwrap();
    computer.open_screen(other).await.unwrap();
    let profile = dir.path().join(format!("chromium/{bot}"));
    let lock = fs::read_link(profile.join("SingletonLock")).unwrap();
    let (_, pid) = lock.to_str().unwrap().rsplit_once('-').unwrap();
    let process = Path::new("/proc").join(pid);
    assert!(process.exists());
    let download = workspace.path().join(format!("Downloads/{bot}/saved"));
    fs::write(&download, b"keep").unwrap();
    let device = Uuid::new_v4();
    let mut feed = Box::pin(computer.connect(bot, device).unwrap());
    let (connection, revision) = status(feed.as_mut(), "running").await;
    assert!(
        computer
            .change(bot, device, connection, revision, Action::Takeover)
            .await
            .is_ok()
    );
    let (_, grant) = status(feed.as_mut(), "controlled").await;
    let (mut client, relay) = tokio::io::duplex(64);
    let watch = computer.watch_screen(bot, device, Some((connection, grant)), relay);
    let delete = async {
        let mut greeting = [0; 12];
        client.read_exact(&mut greeting).await.unwrap();
        profiles.delete_bot(bot).await;
        assert!(!process.exists());
        assert!(!profile.exists());
        assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
    };
    timeout(Duration::from_secs(10), async {
        tokio::join!(watch, delete)
    })
    .await
    .unwrap();
    assert!(computer.open_screen(bot).await.is_err());
    assert!(!profile.exists());
    assert_eq!(fs::read(download).unwrap(), b"keep");
    assert!(
        dir.path()
            .join(format!("chromium/{other}/SingletonLock"))
            .is_symlink()
    );
    assert!(computer.probe(other).await.is_ok());
    executor.shutdown().await;
}

#[tokio::test]
#[ignore = "requires the Linux graphical CI job's executor binary, Xtigervnc and Openbox"]
async fn disconnect_and_executor_restart_preserve_pause_without_restoring_a_grant() {
    let dir = tempfile::tempdir().unwrap();
    let db = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    // Chromium profiles live under Daemon Home and must be outside the Workspace.
    let workspace = tempfile::tempdir_in(dir.path()).unwrap();
    let binary = std::env::var_os("TEST_BOT_SCREEN_EXECUTOR").unwrap();
    let start = || {
        let store = Store::open(db.path()).unwrap();
        let executor = Executor::start(Path::new(&binary), dir.path(), workspace.path());
        let computer = BotComputer::new(Some(&executor), &store, &Handle::current());
        (store, executor, computer)
    };
    let device = Uuid::new_v4();
    let (bot, old, grant) = {
        let (store, executor, computer) = start();
        let bot = store.create_bot("Ada".into()).await.unwrap().id;
        computer.open_screen(bot).await.unwrap();
        let mut observer = Box::pin(computer.connect(bot, Uuid::new_v4()).unwrap());
        let mut feed = Box::pin(computer.connect(bot, device).unwrap());
        let (old, revision) = status(feed.as_mut(), "running").await;
        assert!(
            computer
                .change(bot, device, old, revision, Action::Takeover)
                .await
                .is_ok()
        );
        let (_, grant) = status(feed.as_mut(), "controlled").await;
        drop(feed);
        status(observer.as_mut(), "paused").await;
        assert_eq!(
            computer.thumbnail(bot).await,
            Err(BotComputerStatus::Paused)
        );
        assert!(matches!(
            computer
                .change(bot, device, old, grant, Action::Handback)
                .await,
            Err(ControlError::Conflict)
        ));
        executor.shutdown().await;
        assert_eq!(computer.probe(bot).await, Err(BotComputerStatus::Paused));
        (bot, old, grant)
    };
    let (_store, executor, computer) = start();
    assert_eq!(computer.probe(bot).await, Err(BotComputerStatus::Paused));
    let mut feed = Box::pin(computer.connect(bot, device).unwrap());
    let (connection, revision) = status(feed.as_mut(), "failed_to_stop").await;
    assert!(
        computer
            .change(bot, device, connection, revision, Action::Reopen)
            .await
            .is_ok()
    );
    let (_, fresh) = status(feed.as_mut(), "controlled").await;
    assert_ne!(fresh, grant);
    assert_eq!(computer.probe(bot).await, Err(BotComputerStatus::Paused));
    // Even with a live screen again, neither the old connection nor its
    // revision on the new connection can start an input stream.
    for stale in [(old, grant), (connection, grant), (old, fresh)] {
        let (mut client, relay) = tokio::io::duplex(64);
        timeout(
            Duration::from_secs(2),
            computer.watch_screen(bot, device, Some(stale), relay),
        )
        .await
        .expect("stale grants must close without waiting for a handshake");
        assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
    }

    let (mut client, relay) = tokio::io::duplex(64);
    let watch = computer.watch_screen(bot, device, Some((connection, fresh)), relay);
    let handback = async {
        let mut greeting = [0; 12];
        client.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"RFB 003.008\n");
        assert!(
            computer
                .change(bot, device, connection, fresh, Action::Handback)
                .await
                .is_ok()
        );
        assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
    };
    timeout(Duration::from_secs(8), async {
        tokio::join!(watch, handback)
    })
    .await
    .expect("handback must close the authorized RFB stream");
    status(feed.as_mut(), "running").await;
    assert!(computer.probe(bot).await.is_ok());
    executor.shutdown().await;
}
