use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::response::{IntoResponse, Sse};
use futures::StreamExt;
use rig_core::completion::{
    AssistantContent, CompletionRequest, CompletionResponse, FinishReason, Usage,
};
use rig_core::effect::{
    Answered, EffectKind, FamilyDescriptor, HandlerDescriptor, family, model_key,
};
use rig_core::message::{Message, Origin, UserContent};
use rig_core::serve::{Dispatch, Reply, Serve};
use rig_harness::prelude::Wake;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::timeout;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::agent::{ReplySink, headless_app};
use crate::conversation_writer::{self, ConversationWriter, MessageOutcome};
use crate::desktop_tools::Desktops;
use crate::recall::Recall;
use crate::store::{MessageInput, Store};

struct SnapshotBarrier {
    bot: Uuid,
    entered: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

static BARRIER: Mutex<Option<SnapshotBarrier>> = Mutex::new(None);

pub(super) fn wait_at_snapshot_barrier(bot: Uuid) {
    let barrier = BARRIER
        .lock()
        .unwrap()
        .take_if(|barrier| barrier.bot == bot);
    // Pause before locking SQLite so the other Bot can pass its own admission barrier.
    if let Some(barrier) = barrier {
        let _ = barrier.entered.send(());
        let _ = barrier.release.blocking_recv();
    }
}

const DEADLINE: Duration = Duration::from_secs(5);
const HISTORY: &str = "Earlier reply from the held Bot";
const HELD: &str = "Continue the held Conversation";
const INDEPENDENT: &str = "Start an independent Turn";
const REPLY: &str = "Streamed reply";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_bot_streams_while_a_memory_snapshot_is_held() {
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let held = store.create_bot("Held Bot".into()).await.unwrap().id;
    let independent = store.create_bot("Independent Bot".into()).await.unwrap().id;
    store
        .commit_reply(
            held,
            Uuid::new_v4(),
            HISTORY.into(),
            None,
            Default::default(),
        )
        .await
        .unwrap();
    let (calls, mut requests) = mpsc::unbounded_channel();
    store.install_test_model(Model(calls)).await.unwrap();
    let (entered, reached) = oneshot::channel();
    let (release, pause) = oneshot::channel();
    *BARRIER.lock().unwrap() = Some(SnapshotBarrier {
        bot: held,
        entered,
        release: pause,
    });
    with_agent(store, async |writer| {
        let _held_reply = send(&writer, held, HELD).await;
        timeout(DEADLINE, reached).await.unwrap().unwrap();
        let other_reply = send(&writer, independent, INDEPENDENT).await;
        let (request, respond) = timeout(DEADLINE, requests.recv()).await.unwrap().unwrap();
        respond.notify_one();
        let mut sse = Sse::new(ReceiverStream::new(other_reply).map(Ok::<_, Infallible>))
            .into_response()
            .into_body()
            .into_data_stream();
        let streamed = timeout(DEADLINE, async {
            let mut frames = String::new();
            while let Some(frame) = sse.next().await {
                let frame = frame.unwrap();
                frames.push_str(std::str::from_utf8(&frame).unwrap());
                if frames.contains("event: fragment\ndata: {")
                    && frames.contains("\"text\":\"Streamed reply\"")
                {
                    return;
                }
            }
            panic!("the independent Bot's reply must include a fragment: {frames:?}");
        })
        .await;
        assert!(
            streamed.is_ok(),
            "the independent Bot must stream while the held Bot waits for its snapshot"
        );
        assert_eq!(
            request
                .chat_history
                .last()
                .and_then(|message| user_text(message)),
            Some(INDEPENDENT)
        );
        assert!(
            requests.try_recv().is_err(),
            "the held Bot must not reach the model before release"
        );

        release.send(()).unwrap();
        let (request, _respond) = timeout(DEADLINE, requests.recv()).await.unwrap().unwrap();
        assert_eq!(
            request
                .chat_history
                .last()
                .and_then(|message| user_text(message)),
            Some(HELD)
        );
        assert!(
            request.chat_history.iter().any(
                |message| matches!(&**message, Message::Assistant(reply) if reply.text() == HISTORY)
            ),
            "the held Bot must use history from the snapshot"
        );
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_stuck_observer_cannot_extend_the_deadline_for_a_later_batch() {
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let bot = store.create_bot("Catalog".into()).await.unwrap().id;
    // Each page fits one Observer call. Two remaining pages still exceed the model's input limit.
    for label in ["First page", "Second page", "Third page"] {
        let page = format!("{label}: {}", "x".repeat(60_000));
        store
            .commit_reply(bot, Uuid::new_v4(), page.into(), None, Default::default())
            .await
            .unwrap();
    }
    let (calls, mut requests) = mpsc::unbounded_channel();
    store.install_test_model(Model(calls)).await.unwrap();

    with_agent(store, async |writer| {
        let mut reply = send(&writer, bot, "Read the catalog").await;
        let (first, respond) = requests.recv().await.unwrap();
        assert_observes_page(&first, "First page");
        let tick = Duration::from_millis(1);
        tokio::time::advance(Duration::from_secs(15) - tick).await;
        respond.notify_one();
        let (second, _stuck) = requests.recv().await.unwrap();
        assert_observes_page(&second, "Second page");
        assert!(matches!(
            reply.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));

        tokio::time::advance(tick).await;
        let mut sse = Sse::new(ReceiverStream::new(reply).map(Ok::<_, Infallible>))
            .into_response()
            .into_body()
            .into_data_stream();
        let frame = tokio::select! {
            _ = requests.recv() => panic!("a partially covered request dispatched"),
            frame = sse.next() => frame.unwrap().unwrap(),
        };
        let frame = std::str::from_utf8(&frame).unwrap();
        assert!(frame.lines().any(|line| line == "event: error"), "{frame}");
        let data = frame
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(data).unwrap()["code"],
            "turn_context_retryable"
        );
        assert!(requests.try_recv().is_err(), "unexpected model dispatch");
    })
    .await;
}

fn assert_observes_page(request: &CompletionRequest, page: &str) {
    let transcript = user_text(request.chat_history.last().unwrap()).unwrap();
    assert!(transcript.starts_with("New committed messages:\nCommitted assistant message"));
    assert!(transcript.contains(page));
}

async fn with_agent(store: Store, scenario: impl AsyncFnOnce(ConversationWriter)) {
    let directory = tempfile::tempdir().unwrap();
    let (writer, commands) = conversation_writer::channel();
    let (stop, mut stopped) = oneshot::channel();
    let (frame, frames) = std::sync::mpsc::sync_channel(1);
    let wake = Wake::new(move || {
        let _ = frame.try_send(());
    });
    let mut agent = {
        let writer = writer.clone();
        let runtime = Handle::current();
        let wake = wake.clone();
        // The blocking runner also inhibits Tokio's automatic clock advance while waiting for I/O.
        tokio::task::spawn_blocking(move || {
            let (turns, pending) = mpsc::unbounded_channel();
            let mut app = headless_app(pending, writer, runtime.clone(), directory.path(), &store);
            app.insert_resource(wake.clone());
            let worker = runtime.spawn(conversation_writer::run(
                store.clone(),
                turns,
                wake,
                commands,
                Recall::start(&runtime, None, store.clone()),
                Desktops::new(store),
                Default::default(),
            ));
            app.finish();
            app.cleanup();
            while matches!(stopped.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
                app.update();
                frames
                    .recv_timeout(Duration::from_secs(30))
                    .expect("Agent Daemon stalled waiting for a wake");
            }
            worker.abort();
        })
    };
    tokio::select! {
        result = &mut agent => panic!("Agent Daemon stopped before the scenario finished: {result:?}"),
        () = scenario(writer) => {},
    }
    stop.send(()).unwrap();
    wake.wake();
    agent.await.unwrap();
}

fn user_text(message: &Message) -> Option<&str> {
    let Message::User { content } = message else {
        return None;
    };
    content.first().and_then(UserContent::as_text)
}

async fn send(
    writer: &ConversationWriter,
    bot: Uuid,
    text: &str,
) -> mpsc::Receiver<axum::response::sse::Event> {
    let (stream, reply) = mpsc::channel(16);
    assert!(matches!(
        timeout(
            DEADLINE,
            writer.admit_message(
                bot,
                MessageInput::Text {
                    request_id: None,
                    text: text.into(),
                    submissions: Vec::new(),
                },
                None,
                Some(ReplySink::new(stream)),
            ),
        )
        .await,
        Ok(Ok(MessageOutcome::Accepted(None)))
    ));
    reply
}

struct Model(mpsc::UnboundedSender<(Arc<CompletionRequest>, Arc<Notify>)>);

impl Serve for Model {
    type Family = family::Completion;

    fn descriptor(&self) -> HandlerDescriptor {
        HandlerDescriptor {
            key: model_key("openai/test-snapshot"),
            family: FamilyDescriptor::Completion {
                model: "openai/test-snapshot".into(),
                capabilities: Default::default(),
            },
            layers: Vec::new(),
        }
    }

    async fn serve(&self, kind: EffectKind, _: Dispatch) -> Reply {
        let EffectKind::Completion { request, .. } = kind else {
            panic!("the test model only receives model calls");
        };
        let respond = Arc::new(Notify::new());
        self.0.send((request, respond.clone())).unwrap();
        respond.notified().await;
        let response = CompletionResponse::new(
            vec![AssistantContent::text(REPLY)],
            Usage::default(),
            Origin::new("test.api", "test", "test-snapshot"),
            Value::Null,
        )
        .with_finish_reason(FinishReason::Stop);
        Reply::Stream(Reply::Outcome(Ok(Answered::Completion(Arc::new(response)))).into_stream())
    }
}
