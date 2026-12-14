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
            device,
            Session {
                id: session,
                platform: None,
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
