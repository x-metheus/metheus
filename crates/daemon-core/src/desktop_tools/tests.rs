use futures::StreamExt;
use metheus_protocol::operation::{Operation, ReadArgs, ShellArgs, WriteArgs};
use metheus_protocol::target_device::{ContentItem, Execution, Platform, Ready};
use serde_json::json;

use crate::store::recovery::EffectScope;

use std::time::Duration;

use super::*;

#[tokio::test]
async fn automatic_approval_cannot_release_a_device_repeat() {
    use futures::StreamExt;
    use metheus_protocol::operation::WriteArgs;
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let device = Uuid::new_v4();
    let operation = Operation::Write(WriteArgs {
        path: "Documents/note".into(),
        content: "a".into(),
    });
    let prepare = || store.prepare_desktop_effect(bot, None, device, &operation, &[]);
    prepare()
        .await
        .unwrap()
        .unwrap()
        .reserve(&store, |_| Ok(true))
        .await
        .unwrap()
        .settle(Settlement::Unknown)
        .await
        .unwrap();
    assert!(matches!(
        prepare().await,
        Err(DispatchError::OutcomeUnknown)
    ));
    let repeat = prepare().await.unwrap();
    let devices = TargetDevices::new(store);
    let peer = devices.connect(device, None, false);
    futures::pin_mut!(peer);
    assert_eq!(peer.next().await.unwrap().name, "ready");
    let target = Destination {
        bot,
        device,
        session: Some(devices.presence(device).unwrap().0),
        approval: DesktopApproval::default(),
    };
    let consent = Consent::Ordinary(crate::approvals::Authorization::Automatic(0));
    tokio::select! {
        result = devices.execute(&target, operation, consent, repeat) => assert!(matches!(result, Err(DispatchFailure::Guard(DispatchError::Stale)))),
        _ = peer.next() => panic!("automatic approval released a repeated effect"),
    }
}

#[tokio::test]
async fn desktop_session_and_approval_can_close_during_the_reservation_transaction() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    let device = Uuid::new_v4();
    store
        .with_connection(move |db| {
            db.execute(
            "INSERT INTO paired_devices (id, name, digest, created_at) VALUES (?1, 'Desk', ?2, 0)",
            rusqlite::params![device.as_bytes(), [0_u8; 32].as_slice()],
        )?;
            Ok(())
        })
        .await
        .unwrap();
    let desktops = TargetDevices::new(store.clone());

    for guarded in [false, true] {
        let arguments = json!({"path":"test.txt", "content":"marker"});
        let effect = if guarded {
            Some(
                store
                    .prepare_effect(
                        bot,
                        None,
                        EffectScope::Desktop { device },
                        "write".into(),
                        arguments.clone(),
                    )
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let session = Uuid::new_v4();
        let id = Uuid::new_v4();
        let approval = DesktopApproval::default();
        let (events, _peer) = mpsc::channel(1);
        let (result, execution) = oneshot::channel();
        desktops.sessions.lock().unwrap().insert(
            session,
            Session {
                device,
                id: session,
                platform: None,
                account: None,
                accessible_scope: None,
                credential_delivery: false,
                events,
                pending: HashMap::from([(
                    id,
                    Pending {
                        result,
                        approval: approval.clone(),
                        consent: Some(Consent::Ordinary(
                            crate::approvals::Authorization::Automatic(0),
                        )),
                        pending_consent: None,
                        effect,
                        reservation: None,
                        _lease: None,
                    },
                )]),
            },
        );
        let (entered, waiting) = oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        store
            .with_connection(move |db| {
                let mut entered = Some(entered);
                db.progress_handler(
                    1,
                    Some(move || {
                        if let Some(entered) = entered.take() {
                            let _ = entered.send(());
                            let _ = held.recv();
                        }
                        false
                    }),
                );
                Ok(())
            })
            .await
            .unwrap();
        let authorize = tokio::spawn({
            let desktops = desktops.clone();
            async move { desktops.authorize(device, session, id, false).await }
        });
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap();
        let mut close = tokio::task::spawn_blocking({
            let desktops = desktops.clone();
            move || (!approval.cancel(), desktops.disconnect(device, session))
        });
        let while_in_sqlite = tokio::time::timeout(Duration::from_secs(5), &mut close).await;
        release.send(()).unwrap();
        assert_eq!(
            while_in_sqlite
                .expect("the state locks are available during SQLite I/O")
                .unwrap(),
            (true, true)
        );
        assert!(matches!(
            authorize.await.unwrap(),
            Err(AuthorizeError::Unavailable)
        ));
        assert!(matches!(
            execution.await.unwrap().execution,
            Err(DispatchFailure::Interrupted)
        ));
        store
            .with_connection(|db| {
                db.progress_handler(0, None::<fn() -> bool>);
                Ok(())
            })
            .await
            .unwrap();
        if guarded {
            // The lost race after commit leaves a guard that cannot admit an unconfirmed repeat.
            assert!(matches!(
                store
                    .prepare_effect(
                        bot,
                        None,
                        EffectScope::Desktop { device },
                        "write".into(),
                        arguments
                    )
                    .await,
                Err(DispatchError::OutcomeUnknown)
            ));
        }
    }
}

#[tokio::test]
async fn one_target_has_one_active_executor_while_multiple_desktops_can_watch() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let desktops = TargetDevices::new(store);
    let device = Uuid::new_v4();

    let first = desktops
        .claim_executor(device, ExecutorOwner::Daemon)
        .unwrap();
    assert!(matches!(
        desktops.claim_executor(device, ExecutorOwner::Desktop(Uuid::new_v4())),
        Err(LeaseError::Busy)
    ));
    drop(first);
    let second = desktops
        .claim_executor(device, ExecutorOwner::Desktop(Uuid::new_v4()))
        .unwrap();

    let mut watcher_a = Box::pin(desktops.connect(device, Some(Platform::Linux), false));
    let mut watcher_b = Box::pin(desktops.connect(device, Some(Platform::Linux), false));
    let ready_a: Ready = serde_json::from_str(&watcher_a.next().await.unwrap().data).unwrap();
    let ready_b: Ready = serde_json::from_str(&watcher_b.next().await.unwrap().data).unwrap();
    assert_ne!(ready_a.session, ready_b.session);
    assert!(desktops.disconnect(device, ready_a.session));
    assert_eq!(
        desktops.presence(device),
        Some((ready_b.session, Some(Platform::Linux)))
    );
    drop(second);
}

#[tokio::test]
async fn local_target_executes_files_in_place_and_releases_its_executor() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(file.path()).unwrap();
    let desktops = TargetDevices::with_local_device_at(
        store,
        Uuid::new_v4(),
        "This computer",
        "daemon-user",
        "filesystem",
        root.path().to_owned(),
    );
    let path = root.path().join("in-place.txt");
    let write = desktops
        .execute_local(
            desktops.local_device().unwrap().id,
            Operation::Write(WriteArgs {
                path: path.display().to_string(),
                content: "local data".into(),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(write, Execution::Completed { .. }));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "local data");
    let read = desktops
        .execute_local(
            desktops.local_device().unwrap().id,
            Operation::Read(ReadArgs {
                path: path.display().to_string(),
                offset: None,
                limit: None,
            }),
        )
        .await
        .unwrap();
    assert!(
        matches!(read, Execution::Completed { output } if matches!(output.as_slice(), [ContentItem::Text { text }] if text.contains("local data")))
    );
    let shell = desktops
        .execute_local(
            desktops.local_device().unwrap().id,
            Operation::Shell(ShellArgs {
                command: "printf shell-data".into(),
                cwd: Some(root.path().display().to_string()),
                timeout_secs: Some(10),
            }),
        )
        .await
        .unwrap();
    assert!(
        matches!(shell, Execution::Completed { output } if matches!(output.as_slice(), [ContentItem::Text { text }] if text.contains("shell-data") && text.contains("account: daemon-user")))
    );
}

#[tokio::test]
async fn device_operation_switch_defaults_on_and_survives_restart() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let device = Uuid::new_v4();
    let store = Store::open(file.path()).unwrap();
    assert!(store.device_operations_enabled(device).await.unwrap());
    store
        .set_device_operations_enabled(device, false)
        .await
        .unwrap();
    drop(store);

    let store = Store::open(file.path()).unwrap();
    assert!(!store.device_operations_enabled(device).await.unwrap());
    store
        .set_device_operations_enabled(device, true)
        .await
        .unwrap();
    assert!(store.device_operations_enabled(device).await.unwrap());
}
