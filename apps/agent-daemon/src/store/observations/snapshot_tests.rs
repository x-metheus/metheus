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
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::agent::{ReplySink, headless_app};
use crate::api::{ConversationCommand, run_conversations};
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
    let directory = tempfile::tempdir().unwrap();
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
    let (writer, commands) = mpsc::unbounded_channel();
    let (stop, mut stopped) = oneshot::channel();
    let agent = {
        let writer = writer.clone();
        let runtime = Handle::current();
        tokio::task::spawn_blocking(move || {
            let (turns, pending) = mpsc::unbounded_channel();
            let mut app = headless_app(pending, writer, runtime.clone(), directory.path(), &store);
            let worker = runtime.spawn(run_conversations(
                store.clone(),
                turns,
                app.world().resource::<Wake>().clone(),
                commands,
                Recall::start(&runtime, None, store.clone()),
                Desktops::new(store),
                Default::default(),
            ));
            app.finish();
            app.cleanup();
            while matches!(stopped.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
                app.update();
                std::thread::sleep(Duration::from_millis(1));
            }
            worker.abort();
        })
    };

    let _held_reply = send(&writer, held, HELD).await;
    timeout(DEADLINE, reached).await.unwrap().unwrap();
    let other_reply = send(&writer, independent, INDEPENDENT).await;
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
    let request = requests
        .try_recv()
        .expect("the independent Bot reached the model");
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
    let request = timeout(DEADLINE, requests.recv()).await.unwrap().unwrap();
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
    stop.send(()).unwrap();
    timeout(DEADLINE, agent).await.unwrap().unwrap();
}

fn user_text(message: &Message) -> Option<&str> {
    let Message::User { content } = message else {
        return None;
    };
    content.first().and_then(UserContent::as_text)
}

async fn send(
    writer: &mpsc::UnboundedSender<ConversationCommand>,
    bot: Uuid,
    text: &str,
) -> mpsc::Receiver<axum::response::sse::Event> {
    let (stream, reply) = mpsc::channel(16);
    let (accepted, admission) = oneshot::channel();
    writer
        .send(ConversationCommand::Message {
            bot,
            input: MessageInput::Text {
                request_id: None,
                text: text.into(),
                submissions: Vec::new(),
            },
            desktop: None,
            stream: Some(ReplySink::new(stream)),
            accepted,
        })
        .unwrap();
    assert!(matches!(
        timeout(DEADLINE, admission).await,
        Ok(Ok(Ok(None)))
    ));
    reply
}

struct Model(mpsc::UnboundedSender<Arc<CompletionRequest>>);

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
        let _ = self.0.send(request);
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
