use super::*;
use crate::bot_computer::{BotComputer, BotComputerStatus};
use crate::store::Store;
use metheus_bot_screen_protocol::{LeaseKind, Observation, ScreenState};
use tokio::io::DuplexStream;

fn fixture() -> (Executor, BufReader<DuplexStream>) {
    let (client, receive) = Client::channel();
    let (daemon, executor) = tokio::io::duplex(4096);
    let (reader, writer) = tokio::io::split(daemon);
    let task = tokio::spawn(async move {
        let _ = dispatch(reader, writer, receive).await;
    });
    (
        Executor {
            client,
            task: Some(task),
        },
        BufReader::new(executor),
    )
}

async fn next(peer: &mut BufReader<DuplexStream>) -> Request {
    let mut line = Vec::new();
    timeout(Duration::from_secs(3), peer.read_until(b'\n', &mut line))
        .await
        .expect("executor receives a request")
        .unwrap();
    Request::decode(&line).unwrap()
}

#[tokio::test]
async fn retained_viewers_do_not_consume_queue_capacity_or_lose_release_messages() {
    let (executor, mut peer) = fixture();
    let revision = Uuid::new_v4();
    let mut leases = Vec::new();
    for _ in 0..=CAPACITY {
        let operation = Operation::Retain {
            revision,
            lease: Uuid::new_v4(),
            kind: LeaseKind::Viewer,
        };
        let (result, ()) = tokio::join!(executor.client.call(Uuid::new_v4(), operation), async {
            let request = next(&mut peer).await;
            let observation = Observation {
                screen: Some(ScreenState::Active),
                rfb_socket: Some(std::env::temp_dir().join("rfb.sock")),
                ..Default::default()
            };
            peer.write_all(
                &request
                    .reply(State::Available {
                        revision,
                        observation,
                    })
                    .unwrap(),
            )
            .await
            .unwrap();
        });
        leases.push(result.unwrap().1);
    }
    drop(leases);
    for _ in 0..=CAPACITY {
        assert!(matches!(
            next(&mut peer).await.operation,
            Operation::Release { .. }
        ));
    }
}

#[tokio::test]
async fn deletion_interrupts_pending_work_and_fences_late_viewers_and_opens_only_for_that_bot() {
    let (executor, mut peer) = fixture();
    let client = &executor.client;
    let bot = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let open = client.call(bot, Operation::Open { revision });
    tokio::pin!(open);
    tokio::select! {
        _ = &mut open => panic!("open must wait for the peer"),
        request = next(&mut peer) => assert!(matches!(request.operation, Operation::Open { .. })),
    }
    let (deleted, ()) = tokio::join!(client.delete(bot), async {
        let request = next(&mut peer).await;
        assert!(matches!(request.operation, Operation::Delete {}));
        assert!(open.await.is_err());
        let retain = Operation::Retain {
            revision,
            lease: Uuid::new_v4(),
            kind: LeaseKind::Viewer,
        };
        assert!(client.call(bot, retain).await.is_err());
        peer.write_all(&request.reply(State::Deleted {}).unwrap())
            .await
            .unwrap();
    });
    assert!(deleted);
    assert!(
        client
            .call(bot, Operation::Open { revision })
            .await
            .is_err()
    );
    let other = Uuid::new_v4();
    let (probe, ()) = tokio::join!(client.call(other, Operation::Probe {}), async {
        let request = next(&mut peer).await;
        assert_eq!(request.bot, other);
        peer.write_all(
            &request
                .reply(State::Available {
                    revision,
                    observation: Observation::default(),
                })
                .unwrap(),
        )
        .await
        .unwrap();
    });
    assert!(probe.is_ok());
}

#[tokio::test]
async fn queue_saturation_is_a_distinct_daemon_refusal_and_cancellation_restores_capacity() {
    let (executor, mut peer) = fixture();
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let computer = BotComputer::new(Some(&executor), &store, &tokio::runtime::Handle::current());
    let bot = Uuid::new_v4();
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..CAPACITY {
        let computer = computer.clone();
        calls.spawn(async move { computer.probe(bot).await });
        assert!(matches!(
            next(&mut peer).await.operation,
            Operation::Probe {}
        ));
    }
    assert_eq!(computer.probe(bot).await, Err(BotComputerStatus::QueueFull));
    calls.shutdown().await;
    for _ in 0..CAPACITY {
        assert!(matches!(
            next(&mut peer).await.operation,
            Operation::Cancel { .. }
        ));
    }
    let revision = Uuid::new_v4();
    let (result, ()) = tokio::join!(computer.windows(bot, revision), async {
        let request = next(&mut peer).await;
        peer.write_all(&request.reply(State::QueueFull { revision }).unwrap())
            .await
            .unwrap();
    });
    assert_eq!(result, Err(BotComputerStatus::QueueFull));
}
