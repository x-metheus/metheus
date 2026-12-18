//! Use with `providers::override_model` or directly behind the completion wrapper.

use std::sync::Arc;
use std::time::Duration;

use rig_core::completion::{CompletionRequest, Message, Usage};
use rig_core::effect::{
    EffectId, EffectKind, FamilyDescriptor, HandlerDescriptor, family, model_key,
};
use rig_core::error::ErrorReport;
use rig_core::serve::{Dispatch, Reply, Serve};
use rig_core::streaming::Relayed;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, advance};

pub struct ScriptedModel(mpsc::UnboundedSender<ModelCall>);

/// Keep absolute deadlines relative to dispatch even after opening a stream.
/// Advance idle intervals directly with `tokio::time::advance` between frames.
#[derive(Clone, Copy)]
pub struct CallClock(Instant);

impl CallClock {
    pub async fn advance_to(self, elapsed: Duration) {
        advance(
            elapsed
                .checked_sub(self.0.elapsed())
                .expect("call deadline already passed"),
        )
        .await;
    }
}

pub struct ModelCall {
    pub clock: CallClock,
    pub request: Arc<CompletionRequest>,
    pub streaming: bool,
    pub response: oneshot::Sender<Reply>,
}

impl ScriptedModel {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<ModelCall>) {
        let (calls, pending) = mpsc::unbounded_channel();
        (Self(calls), pending)
    }
}

impl Serve for ScriptedModel {
    type Family = family::Completion;

    fn descriptor(&self) -> HandlerDescriptor {
        HandlerDescriptor {
            key: model_key("openai/test-reviewer"),
            family: FamilyDescriptor::Completion {
                model: "openai/test-reviewer".into(),
                capabilities: Default::default(),
            },
            layers: Vec::new(),
        }
    }

    async fn serve(&self, kind: EffectKind, _: Dispatch) -> Reply {
        let EffectKind::Completion { request, stream } = kind else {
            panic!("expected a model call")
        };
        let (response, reply) = oneshot::channel();
        self.0
            .send(ModelCall {
                clock: CallClock(Instant::now()),
                request,
                streaming: stream,
                response,
            })
            .unwrap();
        reply.await.expect("test dropped an unanswered model call")
    }
}

impl ModelCall {
    /// Send any Rig frame or error, drop for EOF, or await `closed()` for cancellation.
    pub fn stream(self) -> mpsc::Sender<Result<Relayed, ErrorReport>> {
        let (frames, events) = mpsc::channel(1);
        let stream = futures::stream::unfold(events, |mut events| async move {
            events.recv().await.map(|event| (event, events))
        });
        assert!(self.response.send(Reply::Stream(Box::pin(stream))).is_ok());
        frames
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_can_stall_before_headers_between_frames_and_until_cancellation() {
    use futures::StreamExt;
    let (model, mut calls) = ScriptedModel::new();
    let start = Instant::now();
    let run = tokio::spawn(async move {
        let request = Arc::new(CompletionRequest::new(Message::user("Read the label.")));
        model
            .serve(
                EffectKind::Completion {
                    request,
                    stream: true,
                },
                Dispatch::new(EffectId::from_raw(1), true),
            )
            .await
    });
    let call = calls.recv().await.unwrap();
    assert!(call.streaming);
    let clock = call.clock;
    clock.advance_to(Duration::from_secs(300)).await;
    assert!(!run.is_finished());
    let frames = call.stream();
    let Reply::Stream(mut stream) = run.await.unwrap() else {
        panic!("expected a stream")
    };
    frames
        .send(Ok(Relayed::Usage(Usage::default())))
        .await
        .unwrap();
    assert!(matches!(stream.next().await, Some(Ok(Relayed::Usage(_)))));
    let idle = tokio::time::timeout(Duration::from_secs(120), stream.next());
    tokio::pin!(idle);
    assert!(futures::poll!(&mut idle).is_pending());
    advance(Duration::from_secs(120)).await;
    assert!(idle.await.is_err());
    assert!(!frames.is_closed());
    clock.advance_to(Duration::from_secs(3600)).await;
    assert_eq!(start.elapsed(), Duration::from_secs(3600));
    drop(stream);
    frames.closed().await;
}
