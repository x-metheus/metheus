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
