mod proxy;

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::Path,
    http::HeaderMap,
    routing::{get, post},
};
use rig_core::completion::{Accepts, CompletionRequest, CompletionResponse};
use rig_core::effect::{Answered, EffectId, EffectKind};
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::message::{AssistantContent, Origin, StopReason, ToolChoice};
use rig_core::serve::{
    Dispatch, ErasedHandler, Reply, Serve, adapters::ModelAdapter, stream_truncated,
};
use rig_core::streaming::{Item, Part, Relayed, StreamEvent};
use rusqlite::params;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{
    CachedConnection, RigConnection, WholeCompletions, model_connection, resolve, validate_save,
};
use crate::agent::conversation::tests::model::{ModelCall, ScriptedModel};
use metheus_daemon_core::settings::providers::{Error, Mutation, prepare_save};
use metheus_daemon_core::settings::{AdmittedModel, ModelTokenLimits, Provider, Settings, Update};
use metheus_daemon_core::store::{Admission, History, MessageInput, Store, schema};

static OVERRIDES: Mutex<Vec<CachedConnection>> = Mutex::new(Vec::new());

pub(crate) struct ModelOverride(Weak<AdmittedModel>);

impl Drop for ModelOverride {
    fn drop(&mut self) {
        OVERRIDES
            .lock()
            .unwrap()
            .retain(|entry| !entry.model.ptr_eq(&self.0));
    }
}

pub(super) fn overridden_connection(model: &Weak<AdmittedModel>) -> Option<RigConnection> {
    OVERRIDES
        .lock()
        .unwrap()
        .iter()
        .find(|entry| entry.model.ptr_eq(model))
        .map(|entry| entry.connection.clone())
}

/// Install an Agent-side handler for one Store's selected fixture snapshot.
pub(crate) async fn override_model(
    store: &Store,
    bot: Uuid,
    handler: impl Serve + 'static,
) -> Result<ModelOverride> {
    let input = serde_json::from_value(json!({
        "provider": "openai", "model": "test-reviewer", "apiKey": "fixture-key"
    }))?;
    let update = store.update_settings(input, Default::default()).await?;
    ensure!(
        matches!(update, Update::Saved(_)),
        "fixture model selection was rejected"
    );
    let (_, _, _, model, _) = store.approval_context(bot, None).await?;
    let model = model.context("fixture model was configured")?;
    let identity = Arc::downgrade(model.model());
    let connection = model_connection(
        Provider::OpenAi,
        model.model().id(),
        Accepts::TEXT,
        ModelTokenLimits::default(),
        |_| WholeCompletions::new(handler),
    );
    OVERRIDES.lock().unwrap().push(CachedConnection {
        model: identity.clone(),
        connection,
    });
    Ok(ModelOverride(identity))
}

#[tokio::test]
async fn bounded_text_limits_the_wire_and_rejects_an_incomplete_stream() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let (send, mut received) = mpsc::unbounded_channel();
    let redirected = send.clone();
    let router = Router::new().route("/responses", post(move |Json(body): Json<Value>| async move {
        use axum::response::IntoResponse;
        let wire = body.to_string();
        send.send(body).unwrap();
        if wire.contains("redirect me") {
            return axum::response::Redirect::temporary("/destination").into_response();
        }
        if wire.contains("unavailable") {
            return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        ([("content-type", "text/event-stream")], "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\",\"output_index\":0,\"content_index\":0,\"item_id\":\"msg_1\"}\n\n").into_response()
    })).route("/destination", post(move || async move { redirected.send(json!("resend")).unwrap(); }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let file = tempfile::NamedTempFile::new()?;
    let db = schema::open(file.path())?;
    let id = Uuid::new_v4();
    db.execute("INSERT INTO provider_configurations(id,name,base_url,model,api_key) VALUES (?1,'Text',?2,'gpt-4.1-mini','fixture')",params![id.as_bytes(),endpoint])?;
    db.execute(
        "INSERT INTO current_provider_configuration VALUES (1,?1)",
        [id.as_bytes()],
    )?;
    let snapshot = Settings::load(&db)?.admission_snapshot().unwrap();
    assert!(
        super::bounded_text(&snapshot, "instruction", &"x".repeat(5_000_000), 256)
            .await
            .is_err()
    );
    assert!(
        super::bounded_text(&snapshot, "instruction", "only this", 256)
            .await
            .is_err()
    );
    let request = received.try_recv()?;
    assert_eq!(request["stream"], true);
    assert_eq!(request["max_output_tokens"], 256);
    assert_eq!(request["store"], false);
    assert!(request.to_string().contains("only this"));
    assert!(request.to_string().contains("instruction"));
    assert!(request.get("tools").is_none());
    assert!(received.try_recv().is_err());
    for input in ["redirect me", "unavailable"] {
        assert!(
            super::bounded_text(&snapshot, "instruction", input, 768)
                .await
                .is_err()
        );
        assert_eq!(received.try_recv()?["max_output_tokens"], 768);
        assert!(received.try_recv().is_err());
    }
    server.abort();
    Ok(())
}

#[tokio::test]
async fn transcription_sends_one_bounded_image_and_no_chat_or_tools() -> anyhow::Result<()> {
    use metheus_daemon_core::store::knowledge::transcription::Vision;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let (send, mut received) = mpsc::unbounded_channel();
    let router = Router::new().route("/responses", post(move |Json(body): Json<serde_json::Value>| async move {
        send.send(body).unwrap();
        let frame = json!({"type":"response.completed", "response":{"id":"resp_demo","object":"response","created_at":1,"status":"completed","model":"gpt-4.1-mini",
            "output":[{"type":"message","id":"msg_demo","role":"assistant","status":"completed","content":[{"type":"output_text","annotations":[],"text":"{\"title\":\"Ledger\",\"markdown\":\"Balance 12\"}"}]}],
            "usage":{"input_tokens":101,"output_tokens":21,"total_tokens":122}}});
        ([("content-type", "text/event-stream")], format!("data: {frame}\n\n"))
    }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let file = tempfile::NamedTempFile::new()?;
    let db = schema::open(file.path())?;
    let id = Uuid::new_v4();
    db.execute("INSERT INTO provider_configurations(id,name,base_url,model,api_key) VALUES (?1,'Visual',?2,'gpt-4.1-mini','fixture')",params![id.as_bytes(),endpoint])?;
    db.execute(
        "INSERT INTO current_provider_configuration VALUES (1,?1)",
        [id.as_bytes()],
    )?;
    let snapshot = Settings::load(&db)?.admission_snapshot().unwrap();
    let provider = super::VisualTranscription;
    for model in ["unknown-vision-alias", "gpt-3.5-turbo"] {
        db.execute("UPDATE provider_configurations SET model=?1", [model])?;
        let unsupported = Settings::load(&db)?.admission_snapshot().unwrap();
        assert!(provider.limits(&unsupported).is_err());
    }
    let limit = provider.limits(&snapshot)?;
    let response = provider
        .transcribe(&snapshot, 2, vec![1, 2, 3], limit.output)
        .await;
    server.abort();
    let transcript = response?;
    let request = received.try_recv()?;
    assert_eq!(request["stream"], true);
    assert_eq!(request["max_output_tokens"], 4096);
    assert_eq!(request["input"].as_array().unwrap().len(), 2);
    assert_eq!(request["store"], false);
    assert_eq!(
        request["input"][1]["content"][0]["image_url"],
        "data:image/png;base64,AQID"
    );
    assert!(request.get("tools").is_none());
    assert_eq!(transcript.title, "Ledger");
    Ok(())
}

fn completion(request: CompletionRequest) -> EffectKind {
    EffectKind::Completion {
        request: request.into(),
        stream: true,
    }
}

async fn dispatch(
    configure: impl FnOnce(&mut WholeCompletions<ScriptedModel>),
) -> (ModelCall, tokio::task::JoinHandle<Reply>) {
    let (model, mut calls) = ScriptedModel::new();
    let mut handler = WholeCompletions::new(model);
    configure(&mut handler);
    let run = tokio::spawn(async move {
        handler
            .serve(
                completion(CompletionRequest::new("Hello")),
                Dispatch::new(EffectId::from_raw(1), true),
            )
            .await
    });
    let call = calls.recv().await.unwrap();
    assert!(call.streaming);
    (call, run)
}

fn failure(reply: Reply) -> ErrorReport {
    let Reply::Outcome(Err(error)) = reply else {
        panic!("expected one failed outcome")
    };
    error
}

#[tokio::test(start_paused = true)]
async fn first_content_deadline_includes_open_and_ignores_non_content() {
    let (call, run) = dispatch(|_| {}).await;
    let clock = call.clock;
    clock.advance_to(Duration::from_secs(299)).await;
    let frames = call.stream();
    for frame in [
        Relayed::Origin(Origin::new("chat", "openai", "test")),
        Relayed::Usage(Default::default()),
        progress(StreamEvent::Text {
            part: Part::new(0),
            text: String::new(),
        }),
        progress(StreamEvent::Reasoning {
            part: Part::new(1),
            text: String::new(),
        }),
        progress(StreamEvent::Start {
            part: Part::new(2),
            kind: rig_core::streaming::PartKind::ToolCall,
            name: Some(rig_core::message::ToolName::new("ask_bot").unwrap()),
        }),
        progress(StreamEvent::Arguments {
            part: Part::new(2),
            json: String::new(),
        }),
    ] {
        frames.send(Ok(frame)).await.unwrap();
    }
    tokio::task::yield_now().await;
    assert!(!run.is_finished());
    clock.advance_to(Duration::from_secs(300)).await;
    tokio::task::yield_now().await;
    assert!(frames.is_closed());
    let error = failure(run.await.unwrap());
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(error.retryable);
}

#[tokio::test(start_paused = true)]
async fn opening_can_stall_or_fail_before_a_stream_exists() {
    let (call, run) = dispatch(|_| {}).await;
    let started = tokio::time::Instant::now();
    let error = failure(run.await.unwrap());
    assert_eq!(started.elapsed(), Duration::from_secs(300));
    assert!(call.response.is_closed());
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(error.retryable);

    let (call, run) = dispatch(|_| {}).await;
    let error = ErrorReport::new(ErrorKind::Http, "open").with_http_status(401);
    assert!(
        call.response
            .send(Reply::Outcome(Err(error.clone())))
            .is_ok()
    );
    assert_eq!(failure(run.await.unwrap()), error);
}

fn progress(event: StreamEvent) -> Relayed {
    Relayed::Item(Item::Event(event))
}

#[tokio::test(start_paused = true)]
async fn text_reasoning_and_arguments_reset_idle_but_never_extend_the_hard_cap() {
    let part = Part::new(0);
    for (cap, expiry) in [(345, 345), (3600, 350)] {
        let (call, run) = dispatch(|handler| handler.hard_cap = Duration::from_secs(cap)).await;
        let start = tokio::time::Instant::now();
        let clock = call.clock;
        let frames = call.stream();
        for (elapsed, event) in [
            (
                10,
                StreamEvent::Text {
                    part,
                    text: "draft".into(),
                },
            ),
            (
                120,
                StreamEvent::Reasoning {
                    part,
                    text: "thinking".into(),
                },
            ),
            (
                230,
                StreamEvent::Arguments {
                    part,
                    json: "{".into(),
                },
            ),
        ] {
            clock.advance_to(Duration::from_secs(elapsed)).await;
            frames.send(Ok(progress(event))).await.unwrap();
            tokio::task::yield_now().await;
        }
        clock.advance_to(Duration::from_secs(340)).await;
        frames
            .send(Ok(Relayed::Usage(Default::default())))
            .await
            .unwrap();
        let error = failure(run.await.unwrap());
        assert_eq!(start.elapsed(), Duration::from_secs(expiry));
        assert_eq!(error.kind, ErrorKind::Timeout);
        assert!(error.retryable && frames.is_closed());
    }
}

#[tokio::test]
async fn only_done_releases_a_response_and_cancellation_drops_the_transport() {
    let (call, run) = dispatch(|_| {}).await;
    let frames = call.stream();
    frames
        .send(Ok(progress(StreamEvent::Text {
            part: Part::new(0),
            text: "partial".into(),
        })))
        .await
        .unwrap();
    let done = Arc::new(CompletionResponse::new(
        vec![AssistantContent::text("accepted")],
        Default::default(),
        Origin::new("chat", "openai", "test"),
        Value::Null,
    ));
    frames.send(Ok(Relayed::Done(done.clone()))).await.unwrap();
    let Reply::Outcome(Ok(Answered::Completion(answer))) = run.await.unwrap() else {
        panic!("expected one completion")
    };
    assert!(Arc::ptr_eq(&answer, &done));
    assert!(frames.is_closed());

    let (call, run) = dispatch(|_| {}).await;
    let frames = call.stream();
    frames
        .send(Ok(progress(StreamEvent::Arguments {
            part: Part::new(0),
            json: "{".into(),
        })))
        .await
        .unwrap();
    drop(frames.reserve().await.unwrap());
    run.abort();
    assert!(run.await.is_err());
    assert!(frames.is_closed());
}

#[derive(Clone, Copy, Debug)]
enum Wire {
    Chat,
    Messages,
    Responses,
    Custom,
}

const WIRES: [Wire; 4] = [Wire::Messages, Wire::Chat, Wire::Responses, Wire::Custom];

impl Wire {
    fn draft(self) -> Value {
        match self {
            Self::Messages => {
                json!({"type":"content_block_delta", "index":0, "delta":{"type":"text_delta","text":"draft"}})
            }
            Self::Chat => {
                json!({"choices":[{"index":0,"delta":{"content":"draft"},"finish_reason":null}]})
            }
            Self::Responses | Self::Custom => {
                json!({"type":"response.output_text.delta", "output_index":0, "content_index":0, "delta":"draft"})
            }
        }
    }

    fn handler(self, endpoint: &str) -> ErasedHandler {
        match self {
            Self::Chat | Self::Messages => {
                let (provider, id) = match self {
                    Self::Messages => (Provider::Anthropic, "claude-haiku-4-5"),
                    _ => (Provider::OpenAi, "gpt-4.1-mini"),
                };
                super::connect_builtin(
                    provider,
                    id,
                    Some(endpoint),
                    &String::from("fixture-key").into(),
                    ModelTokenLimits::default(),
                )
                .unwrap()
                .handler
                .0
            }
            Self::Responses | Self::Custom => {
                let model = super::OpenAIConfig::new("fixture-key")
                    .with_base_url(endpoint)
                    .client()
                    .responses("gpt-4.1-mini");
                let adapter = ModelAdapter::new("openai/gpt-4.1-mini", model);
                if matches!(self, Self::Custom) {
                    ErasedHandler::new(super::ResponsesHandler::new(adapter, Uuid::nil(), 1))
                } else {
                    ErasedHandler::new(WholeCompletions::new(adapter))
                }
            }
        }
    }

    async fn request(
        self,
        request: CompletionRequest,
        frames: &[impl std::fmt::Display],
    ) -> (Value, Result<Arc<CompletionResponse>, ErrorReport>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let body: String = frames
            .iter()
            .map(|frame| format!("data: {frame}\n\n"))
            .collect();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let router = Router::new().fallback(post(move |Json(request): Json<Value>| async move {
            tx.send(request).unwrap();
            ([("content-type", "text/event-stream")], body)
        }));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let reply = self
            .handler(&endpoint)
            .handle(
                completion(request),
                Dispatch::new(EffectId::from_raw(1), true),
            )
            .await;
        server.abort();
        let result = reply.into_outcome().await.map(|answer| match answer {
            Answered::Completion(response) => response,
            _ => panic!("expected a completion"),
        });
        let wire = rx.try_recv().unwrap();
        assert_eq!(wire["stream"], true, "{self:?}");
        (wire, result)
    }
}

#[tokio::test]
async fn a_whole_completion_preserves_usage_and_the_token_limit_stop() {
    let chunk = json!({
        "object": "chat.completion.chunk", "id": "chatcmpl-usage", "model": "gpt-4.1-mini", "created": 1,
        "choices": [{
            "index": 0, "finish_reason": "length",
            "delta": {"role": "assistant", "content": "A short answer"}
        }],
        "usage": {"prompt_tokens": 17, "completion_tokens": 3, "total_tokens": 20}
    });
    let (_, result) = Wire::Chat
        .request(CompletionRequest::new("Hello"), &[chunk])
        .await;
    let response = result.unwrap();
    assert_eq!(response.text(), "A short answer");
    assert_eq!(response.usage.input_tokens, Some(17));
    assert_eq!(response.usage.output_tokens, Some(3));
    assert_eq!(response.usage.total_tokens, Some(20));
    assert_eq!(response.stop(), StopReason::Length);
}

#[tokio::test]
async fn all_wires_distinguish_explicit_provider_errors_from_unfinished_streams() {
    for wire in WIRES {
        let unfinished = match wire {
            Wire::Messages => json!({"type":"message_stop"}),
            Wire::Chat => {
                json!({"choices":[{"index":0,"delta":{"content":"draft"},"finish_reason":null}]})
            }
            Wire::Responses | Wire::Custom => {
                json!({"type":"response.created","response":{"id":"resp_1","status":"in_progress"}})
            }
        };
        let (_, result) = wire
            .request(CompletionRequest::new("Hello"), &[unfinished])
            .await;
        let error = result.unwrap_err();
        assert_eq!(error, stream_truncated(), "{wire:?}");
        assert!(error.retryable);
        let failed = json!({"type":"error", "error":{"type":"server_error", "message":"server unavailable", "code":"server_error"}});
        let (_, result) = wire
            .request(CompletionRequest::new("Hello"), &[failed])
            .await;
        let error = result.unwrap_err();
        assert_ne!(error, stream_truncated(), "{wire:?}");
        assert!(
            error.message.contains("server unavailable"),
            "{wire:?}: {error:?}"
        );
    }
}

#[tokio::test]
async fn all_wires_return_immediate_encoding_errors_without_opening_a_stream() {
    use futures::FutureExt;

    for wire in WIRES {
        let mut request = CompletionRequest::new("Hello");
        // Reach each wire's encoder. HTTP errors arrive later, inside Reply::Stream.
        request.tool_choice = Some(ToolChoice::Specific {
            function_names: Vec::new(),
        });
        let diagnostic = match wire {
            Wire::Messages => "Only one tool may be specified",
            Wire::Chat => "exactly one specific tool",
            Wire::Responses | Wire::Custom => "requires at least one function name",
        };
        // Request a whole reply from the erased handler. A streaming Dispatch
        // would rewrap even a synchronous setup failure as a one-item stream.
        let reply = wire
            .handler("http://127.0.0.1:1/v1")
            .handle(
                completion(request),
                Dispatch::new(EffectId::from_raw(1), false),
            )
            .now_or_never()
            .unwrap_or_else(|| panic!("{wire:?} waited for a stream"));
        let error = failure(reply);
        assert_eq!(error.kind, ErrorKind::Request, "{wire:?}: {error:?}");
        assert!(error.message.contains(diagnostic), "{wire:?}: {error:?}");
        assert_eq!(error.http_status, None, "{wire:?}");
        assert!(!error.retryable, "{wire:?}");
    }
}

#[tokio::test]
async fn all_wires_preserve_http_failures_before_any_sse_frame() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let router = Router::new().fallback(post(|| async {
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(json!({"error":{"message":"invalid key", "type":"authentication_error"}})),
        )
    }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for wire in WIRES {
        let error = wire
            .handler(&endpoint)
            .handle(
                completion(CompletionRequest::new("Hello")),
                Dispatch::new(EffectId::from_raw(1), true),
            )
            .await
            .into_outcome()
            .await
            .unwrap_err();
        assert_eq!(error.http_status, Some(401), "{wire:?}: {error:?}");
        assert!(!error.retryable, "{wire:?}");
    }
    server.abort();
}

tokio::task_local! {
    pub(super) static CONTENT_PROGRESS: mpsc::UnboundedSender<()>;
}

#[derive(Clone, Copy, Debug)]
enum Stall {
    FirstContent,
    Idle,
    HardCap,
    Cancel,
}

#[tokio::test(start_paused = true)]
async fn all_wires_enforce_first_content_idle_hard_cap_and_local_cancellation() {
    use axum::body::Body;
    use std::convert::Infallible;
    use tokio::time::advance;

    for wire in WIRES {
        for stall in [
            Stall::FirstContent,
            Stall::Idle,
            Stall::HardCap,
            Stall::Cancel,
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
            let (opened, mut receiver) = mpsc::unbounded_channel();
            let router = Router::new().fallback(post(move || async move {
                let (frames, stream) =
                    futures::channel::mpsc::unbounded::<Result<String, Infallible>>();
                opened.send(frames).unwrap();
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream),
                )
            }));
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let start = tokio::time::Instant::now();
            let (progress, mut received) = mpsc::unbounded_channel();
            let run = tokio::spawn(CONTENT_PROGRESS.scope(progress, async move {
                wire.handler(&endpoint)
                    .handle(
                        completion(CompletionRequest::new("Hello")),
                        Dispatch::new(EffectId::from_raw(1), true),
                    )
                    .await
                    .into_outcome()
                    .await
            }));
            // Keep the virtual clock stationary while loopback I/O is pending.
            let opening = std::time::Instant::now();
            let frames = loop {
                if let Ok(frames) = receiver.try_recv() {
                    break frames;
                }
                assert!(
                    !run.is_finished() && opening.elapsed() < Duration::from_secs(5),
                    "{wire:?} did not open"
                );
                tokio::task::yield_now().await;
            };
            let send = |frame: Value| {
                frames
                    .unbounded_send(Ok(format!("data: {frame}\n\n")))
                    .unwrap()
            };
            if matches!(wire, Wire::Messages) {
                send(
                    json!({"type":"message_start","message":{"type":"message","id":"msg_1","role":"assistant","content":[],"usage":{"input_tokens":8}}}),
                );
                send(
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                );
            }
            let expiry = match stall {
                Stall::FirstContent => 300,
                Stall::Idle => 120,
                Stall::HardCap => 3600,
                Stall::Cancel => 1,
            };
            let mut elapsed = 0;
            loop {
                if matches!(stall, Stall::HardCap)
                    || (elapsed == 0 && !matches!(stall, Stall::FirstContent))
                {
                    send(wire.draft());
                    // Advance only after WholeCompletions reset the idle deadline.
                    let sent = std::time::Instant::now();
                    while received.try_recv().is_err() {
                        assert!(
                            !run.is_finished() && sent.elapsed() < Duration::from_secs(5),
                            "{wire:?} {stall:?} did not consume the frame at {elapsed}s"
                        );
                        tokio::task::yield_now().await;
                    }
                }
                assert!(!run.is_finished(), "{wire:?} {stall:?} at {elapsed}s");
                if elapsed == expiry - 1 {
                    break;
                }
                let step = (expiry - 1 - elapsed).min(90);
                advance(Duration::from_secs(step)).await;
                elapsed += step;
            }
            if matches!(stall, Stall::Cancel) {
                run.abort();
                assert!(run.await.is_err_and(|error| error.is_cancelled()));
            } else {
                advance(Duration::from_secs(1)).await;
                let error = run.await.unwrap().unwrap_err();
                assert_eq!(
                    start.elapsed(),
                    Duration::from_secs(expiry),
                    "{wire:?} {stall:?}"
                );
                assert_eq!(error.kind, ErrorKind::Timeout, "{wire:?} {stall:?}");
                assert!(error.retryable);
            }
            let closing = std::time::Instant::now();
            while !frames.is_closed() {
                assert!(
                    closing.elapsed() < Duration::from_secs(5),
                    "{wire:?} {stall:?} transport leaked"
                );
                tokio::task::yield_now().await;
            }
            server.abort();
        }
    }
}

#[tokio::test]
async fn chat_can_end_with_only_a_tool_and_no_usage_or_done_sentinel() {
    let chunk = json!({"choices":[{"index":0,"delta":{"tool_calls":[{
        "index":0,"type":"function","id":"read_1","function":{"name":"read","arguments":"{}"}
    }]},"finish_reason":"tool_calls"}]});
    let (_, result) = Wire::Chat
        .request(CompletionRequest::new("Hello"), &[chunk])
        .await;
    let response = result.unwrap();
    assert_eq!(
        response.tool_calls().next().unwrap().function.name.as_str(),
        "read"
    );
    assert!(response.text().is_empty());
    assert_eq!(response.usage.total_tokens, None);
}

#[tokio::test]
async fn messages_without_tools_drop_tool_choice_and_end_on_the_stop_reason() {
    let frames = [
        json!({"type":"message_start","message":{"type":"message","id":"msg_1","role":"assistant","content":[],"usage":{"input_tokens":8}}}),
        json!({"type":"ping"}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"consider"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
    ];
    let request = CompletionRequest::new("Hello").tool_choice(ToolChoice::None);
    let (wire, result) = Wire::Messages.request(request, &frames).await;
    assert!(wire.get("tool_choice").is_none() && wire.get("tools").is_none());
    let response = result.unwrap();
    assert_eq!(response.reasoning(), "consider");
    assert_eq!(response.usage.input_tokens, Some(8));
    assert_eq!(response.usage.output_tokens, Some(4));
    assert_eq!(response.stop(), StopReason::Stop);
}

#[tokio::test]
async fn chat_checks_each_ask_bot_call_even_when_reasoning_arrives_last() {
    let valid = r#"{"recipient":"North","task":"Explain the result","output":"answer"}"#;
    let duplicate = r#"{"recipient":"North","recipient":"South","task":"Explain the result","output":"answer"}"#;
    for late in [false, true] {
        for pair in [false, true] {
            let mut calls = vec![json!({"index":0,"type":"function","id":"first","function":{
                "name":"ask_bot","arguments":if pair { duplicate } else { valid }
            }})];
            if pair {
                calls.push(json!({"index":1,"type":"function","id":"second","function":{"name":"ask_bot","arguments":valid}}));
            }
            let mut frames = [
                json!({"choices":[{"index":0,"delta":{"reasoning_content":"consider"}}]}),
                json!({"choices":[{"index":0,"delta":{"tool_calls":calls}}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
            ];
            if late {
                frames.swap(0, 1);
            }
            let (_, result) = Wire::Chat
                .request(CompletionRequest::new("Hello"), &frames)
                .await;
            let response = result.unwrap();
            let decisions: Vec<_> = response
                .tool_calls()
                .map(|call| {
                    (
                        call.id.to_string(),
                        call.function.invalid_arguments.is_some(),
                    )
                })
                .collect();
            let mut expected = vec![("first".to_owned(), pair)];
            if pair {
                expected.push(("second".to_owned(), false));
            }
            assert_eq!(decisions, expected, "late reasoning = {late}");
        }
    }
}

#[tokio::test]
async fn chat_rejects_an_ask_with_lost_identity_without_affecting_the_other_tools() {
    let valid = r#"{"recipient":"North","task":"Explain the result","output":"answer"}"#;
    let calls = json!([
        {"index":0,"id":"same","type":"function","function":{"name":"read","arguments":"{}"}},
        {"index":1,"id":"same","type":"function","function":{"name":"ask_bot","arguments":valid}},
        {"index":2,"id":"distinct","type":"function","function":{"name":"ask_bot","arguments":valid}}
    ]);
    let frame =
        json!({"choices":[{"index":0,"delta":{"tool_calls":calls},"finish_reason":"tool_calls"}]});
    let (_, result) = Wire::Chat
        .request(CompletionRequest::new("Hello"), &[frame])
        .await;
    let response = result.unwrap();
    let decisions: Vec<_> = response
        .tool_calls()
        .map(|call| {
            (
                call.function.name.as_str(),
                call.function.invalid_arguments.is_some(),
            )
        })
        .collect();
    assert_eq!(
        decisions,
        [("read", false), ("ask_bot", true), ("ask_bot", false)]
    );
}

#[tokio::test]
async fn messages_checks_the_original_announced_input_before_normalization() {
    let valid = r#"{"recipient":"North","task":"Explain the result","output":"answer"}"#;
    let duplicate = r#"{"recipient":"South","recip\u0069ent":"North","task":"Explain the result","output":"answer"}"#;
    for (raw, refused) in [(valid, false), (duplicate, true)] {
        // Keep the actual input bytes. Building the frame with json! would lose a key.
        let frames = [
            format!(
                r#"{{"type":"content_block_start","index":0,"content_block":{{"type":"tool_use","id":"first","name":"ask_bot","input":{raw}}}}}"#
            ),
            json!({"type":"content_block_stop","index":0}).to_string(),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}).to_string(),
        ];
        let (_, result) = Wire::Messages
            .request(CompletionRequest::new("Hello"), &frames)
            .await;
        let response = result.unwrap();
        let call = response.tool_calls().next().unwrap();
        assert_eq!(call.function.invalid_arguments.is_some(), refused, "{raw}");
    }
}

#[tokio::test]
async fn messages_checks_each_announced_input_in_a_whole_reply_frame() {
    let frame = concat!(
        r#"{"type":"message","role":"assistant","stop_reason":"tool_use","content":["#,
        r#"{"type":"tool_use","id":"a","name":"ask_bot","input":{"recipient":"North","recipient":"South","task":"Explain","output":"answer"}},"#,
        r#"{"type":"tool_use","id":"b","name":"read","input":{"path":"notes"}},"#,
        r#"{"type":"tool_use","id":"c","name":"ask_bot","input":{"recipient":"West","task":"Explain","output":"answer"}}]}"#,
    );
    let (_, result) = Wire::Messages
        .request(CompletionRequest::new("Hello"), &[frame])
        .await;
    let response = result.unwrap();
    let calls: Vec<_> = response.tool_calls().collect();
    assert_eq!(calls.len(), 3);
    assert!(calls[0].function.invalid_arguments.is_some());
    assert_eq!(calls[1].function.arguments["path"], "notes");
    assert!(calls[1].function.invalid_arguments.is_none());
    assert_eq!(calls[2].function.arguments["recipient"], "West");
    assert!(calls[2].function.invalid_arguments.is_none());
}

#[tokio::test]
async fn messages_keeps_unrelated_inputs_and_rejects_ambiguous_ask_identity() {
    let input = json!({"recipient":"North", "task":"Explain the result", "output":"answer"});
    let mut frames = Vec::new();
    for (index, id, name, args) in [
        (0, "same", "read", json!({"path":"notes"})),
        (1, "same", "ask_bot", input.clone()),
        (2, "other", "ask_bot", input),
    ] {
        frames.push(json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":name,"input":args}}));
        frames.push(json!({"type":"content_block_stop","index":index}));
    }
    frames.push(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}));
    let (_, result) = Wire::Messages
        .request(CompletionRequest::new("Hello"), &frames)
        .await;
    let response = result.unwrap();
    let calls: Vec<_> = response.tool_calls().collect();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].function.arguments["path"], "notes");
    assert!(calls[0].function.invalid_arguments.is_none());
    assert!(calls[1].function.invalid_arguments.is_some());
    assert!(calls[2].function.invalid_arguments.is_none());
}

#[tokio::test]
async fn ask_bot_checks_the_completed_arguments_even_when_responses_restates_them() {
    let valid = r#"{"recipient":"North","task":"Explain the result","output":"answer"}"#;
    let duplicate = r#"{"recipient":"South","recipient":"North","task":"Explain the result","output":"answer"}"#;
    for (raw, refused) in [(valid, false), (duplicate, true)] {
        let messages = [
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call_1","name":"ask_bot","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":raw}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        ];
        let mut item = json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"ask_bot","arguments":"","status":"in_progress"});
        let start = json!({"type":"response.output_item.added","output_index":0,"item":item});
        item["arguments"] = json!(raw);
        item["status"] = json!("completed");
        let responses = [
            start,
            json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":valid}),
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[item]}}),
        ];
        for (wire, frames) in [
            (Wire::Messages, &messages),
            (Wire::Responses, &responses),
            (Wire::Custom, &responses),
        ] {
            let (_, result) = wire.request(CompletionRequest::new("Hello"), frames).await;
            let response = result.unwrap();
            let call = response.tool_calls().next().unwrap();
            assert_eq!(
                call.function.invalid_arguments.is_some(),
                refused,
                "{wire:?}: {raw}"
            );
        }
    }
}

#[tokio::test]
async fn responses_checks_the_final_ask_even_without_a_stable_provider_call_id() {
    let valid = r#"{"recipient":"North","task":"Explain the result","output":"answer"}"#;
    let duplicate = r#"{"recipient":"South","recipient":"North","task":"Explain the result","output":"answer"}"#;
    for (initial, final_id) in [
        (None, None),
        (Some(""), Some("")),
        (Some("first"), Some("other")),
    ] {
        for (delta, restated, refused) in [
            (valid, duplicate, true),
            (duplicate, valid, false),
            (duplicate, "", true),
            (valid, "", false),
        ] {
            let mut item = json!({"type":"function_call","id":"fc_1","name":"ask_bot","arguments":"","status":"in_progress"});
            if let Some(id) = initial {
                item["call_id"] = json!(id);
            }
            let start = json!({"type":"response.output_item.added","output_index":0,"item":item});
            if let Some(id) = final_id {
                item["call_id"] = json!(id);
            }
            item["arguments"] = json!(restated);
            item["status"] = json!("completed");
            let frames = [
                start,
                json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":delta}),
                json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[item]}}),
            ];
            let (_, result) = Wire::Custom
                .request(CompletionRequest::new("Hello"), &frames)
                .await;
            let response = result.unwrap();
            let calls: Vec<_> = response.tool_calls().collect();
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].function.invalid_arguments.is_some(),
                refused,
                "{item}"
            );
        }
    }
}

#[tokio::test]
async fn truncated_messages_and_responses_arguments_remain_ineligible_for_execution() {
    let partial = r#"{"path":"note.txt""#;
    let messages = [
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call_1","name":"read","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":partial}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}),
    ];
    let item = json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":partial,"status":"incomplete"});
    let responses = [
        json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"fc_1","delta":partial}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.incomplete","response":{"id":"resp_1","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[item]}}),
    ];
    for (wire, frames) in [
        (Wire::Messages, messages.as_slice()),
        (Wire::Responses, &responses),
        (Wire::Custom, &responses),
    ] {
        let (_, result) = wire.request(CompletionRequest::new("Hello"), frames).await;
        let response = result.unwrap();
        assert_eq!(response.stop(), StopReason::Length);
        let call = response.tool_calls().next().unwrap();
        assert_eq!(call.function.invalid_arguments.as_deref(), Some(partial));
        assert!(rig_core::tool::feedback::arguments_refusal(&json!({}), call).is_some());
    }
}

#[tokio::test]
async fn responses_replay_native_reasoning_and_preserve_usage_within_the_origin() {
    let reasoning = json!({"id":"rs_1","type":"reasoning","summary":[{"type":"summary_text","text":"consider"}],"encrypted_content":"opaque"});
    let frames = [json!({"type":"response.completed","response":{
        "id":"resp_1","status":"completed","output":[reasoning, {"id":"msg_1","type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}]}],
        "usage":{"input_tokens":7,"output_tokens":4,"total_tokens":11}
    }})];
    for wire in [Wire::Responses, Wire::Custom] {
        let (_, result) = wire.request(CompletionRequest::new("Hello"), &frames).await;
        let response = result.unwrap();
        assert_eq!(response.text(), "answer");
        assert_eq!(response.reasoning(), "consider");
        assert_eq!(response.usage.total_tokens, Some(11));
        if matches!(wire, Wire::Custom) {
            assert_eq!(
                response.origin.provider,
                format!("custom/{}/1", Uuid::nil())
            );
        }
        let request = CompletionRequest::new("Hello")
            .message(response.message().unwrap())
            .message(rig_core::message::Message::user("Again"));
        let (replay, result) = wire.request(request, &frames).await;
        result.unwrap();
        assert!(
            replay["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == "rs_1" && item["encrypted_content"] == "opaque")
        );
    }
}

#[tokio::test]
async fn an_admitted_turn_uses_its_original_key_on_a_cache_miss_after_rotation() {
    const MODEL: &str = "test-rotation";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (called, mut calls) = mpsc::unbounded_channel();
    let router = Router::new()
        .route("/models", get(|| async {
            Json(json!({"data": [{"id": MODEL, "max_input_tokens": 8192, "max_output_tokens": 1024}]}))
        }))
        .route("/responses", post(move |headers: HeaderMap| async move {
            called.send(headers["authorization"].to_str().unwrap().to_owned()).unwrap();
            axum::http::StatusCode::BAD_REQUEST
        }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let file = tempfile::NamedTempFile::new().unwrap();
    let configuration = Uuid::new_v4();
    {
        let db = schema::open(file.path()).unwrap();
        db.execute(
            "INSERT INTO provider_configurations (id, name, base_url, model, api_key)
             VALUES (?1, 'Rotation fixture', ?2, ?3, 'fixture-first')",
            params![configuration.as_bytes(), base_url, MODEL],
        )
        .unwrap();
        db.execute(
            "INSERT INTO current_provider_configuration VALUES (1, ?1)",
            [configuration.as_bytes()],
        )
        .unwrap();
    }
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Rotation Bot".into()).await.unwrap().id;
    let admit = async || {
        store
            .accept_message(
                bot,
                MessageInput::Text {
                    request_id: None,
                    text: "Hello".into(),
                    submissions: vec![],
                },
                None,
                History::Live,
            )
            .await
            .unwrap()
    };
    let before = admit().await;
    let input = serde_json::from_value(json!({
        "name": "Rotation fixture", "model": MODEL, "revision": 0,
        "baseUrl": base_url, "authentication": "apiKey", "apiKey": "fixture-rotated",
    }))
    .unwrap();
    let prepared = store
        .prepare_provider_save(Some(configuration), input)
        .await
        .unwrap();
    let validated = validate_save(prepared).await.unwrap();
    store
        .mutate_provider(Mutation::Save(Box::new(validated)), Default::default())
        .await
        .unwrap();
    let after = admit().await;

    for (id, admission, key, input_limit, output_limit) in [
        (1, after, "Bearer fixture-rotated", Some(8192), Some(1024)),
        (2, before, "Bearer fixture-first", None, None),
    ] {
        let Admission::Accepted { model, .. } = admission else {
            panic!("configured provider accepts the message");
        };
        let connection = resolve(&model).unwrap();
        assert!(Arc::ptr_eq(
            &connection.spec,
            &resolve(&model).unwrap().spec
        ));
        assert_eq!(connection.spec.input_limit(), input_limit);
        assert_eq!(connection.spec.output_limit(), output_limit);
        let reply = tokio::time::timeout(Duration::from_secs(5), async {
            connection
                .handler
                .0
                .handle(
                    EffectKind::Completion {
                        request: CompletionRequest::new("Hello").into(),
                        stream: true,
                    },
                    Dispatch::new(EffectId::from_raw(id), true),
                )
                .await
                .into_outcome()
                .await
        })
        .await
        .unwrap();
        assert!(
            reply.is_err(),
            "the fixture rejects completion after receiving the header"
        );
        assert_eq!(calls.try_recv().unwrap(), key);
    }
    server.abort();
}

fn assert_limits(settings: &Settings, model: &str, limits: ModelTokenLimits) {
    let snapshot = settings.admission_snapshot().expect("active model");
    assert_eq!(snapshot.model().id(), model);
    assert_eq!(snapshot.model().limits, limits);
}

#[tokio::test]
async fn custom_limits_follow_saved_models_across_edits_and_restart() {
    const SAVED_MODEL: &str = "saved-alias";
    const FRESH_MODEL: &str = "new-alias";
    const VLLM_MODEL: &str = "local/vllm-model";
    const KEY: &str = "test-fixture-provider-key";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let saved_base_url = format!("{base_url}/saved");
    let app = Router::new().route(
        "/{service}/models",
        get(|Path(service): Path<String>, headers: HeaderMap| async move {
            let auth = headers.get("authorization").map(|value| value.to_str().unwrap());
            match service.as_str() {
                "saved" => assert_eq!(auth, Some(format!("Bearer {KEY}").as_str())),
                "fresh" => assert_eq!(auth, None),
                _ => panic!("unexpected fixture provider: {service}"),
            }
            Json(json!({"data": [
                {"id": SAVED_MODEL, "context_window": "invalid", "context_length": 114_688,
                 "max_input_tokens": -5, "max_output_tokens": 0, "max_completion_tokens": 4_096},
                {"id": FRESH_MODEL, "context_window": 196_608, "context_length": 300_000,
                 "max_input_tokens": 131_072, "max_output_tokens": 32_768, "max_completion_tokens": 8_192},
                {"id": VLLM_MODEL, "object": "model", "owned_by": "vllm", "max_model_len": 8_192}
            ]}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut db = schema::open(file.path()).unwrap();
    let saved_id = Uuid::new_v4();
    db.execute(
        "INSERT INTO provider_configurations (id, name, base_url, model, api_key)
         VALUES (?1, 'Saved provider', ?2, ?3, ?4)",
        params![saved_id.as_bytes(), saved_base_url, SAVED_MODEL, KEY],
    )
    .unwrap();
    db.execute(
        "INSERT INTO current_provider_configuration VALUES (1, ?1)",
        [saved_id.as_bytes()],
    )
    .unwrap();
    let mut settings = Settings::load(&db).unwrap();
    assert_limits(&settings, SAVED_MODEL, ModelTokenLimits::default());

    let saved_edit = serde_json::from_value(json!({
        "name": "Saved provider", "model": SAVED_MODEL, "baseUrl": saved_base_url,
        "authentication": "apiKey", "revision": 0,
    }))
    .unwrap();
    let edit = prepare_save(&db, Some(saved_id), saved_edit).unwrap();
    let edit = validate_save(edit).await.unwrap();
    settings
        .mutate_provider(
            &mut db,
            Mutation::Save(Box::new(edit)),
            Default::default(),
            0,
        )
        .unwrap();
    let saved_limits = ModelTokenLimits {
        context_window: Some(114_688),
        max_input_tokens: None,
        max_output_tokens: Some(4_096),
    };
    assert_limits(&settings, SAVED_MODEL, saved_limits);

    let fresh = serde_json::from_value(json!({
        "name": "New provider", "model": FRESH_MODEL, "baseUrl": format!("{base_url}/fresh"),
        "authentication": "none", "revision": null,
    }))
    .unwrap();
    let create = prepare_save(&db, None, fresh).unwrap();
    let create = validate_save(create).await.unwrap();
    let saved = settings
        .mutate_provider(
            &mut db,
            Mutation::Save(Box::new(create)),
            Default::default(),
            0,
        )
        .unwrap();
    let saved = serde_json::to_value(saved).unwrap();
    let fresh = saved["configurations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|config| config["model"] == FRESH_MODEL)
        .unwrap();
    let fresh_id = serde_json::from_value(fresh["id"].clone()).unwrap();
    assert_limits(&settings, SAVED_MODEL, saved_limits);
    assert!(matches!(
        settings.mutate_provider(&mut db, Mutation::Activate(fresh_id), Default::default(), 1),
        Err(Error::ConfirmationRequired)
    ));
    settings
        .mutate_provider(&mut db, Mutation::Activate(fresh_id), Default::default(), 0)
        .unwrap();
    let fresh_limits = ModelTokenLimits {
        context_window: Some(196_608),
        max_input_tokens: Some(131_072),
        max_output_tokens: Some(32_768),
    };
    assert_limits(&settings, FRESH_MODEL, fresh_limits);

    drop(settings);
    drop(db);
    let mut db = schema::open(file.path()).unwrap();
    let mut restored = Settings::load(&db).unwrap();
    assert_limits(&restored, FRESH_MODEL, fresh_limits);
    restored
        .mutate_provider(&mut db, Mutation::Activate(saved_id), Default::default(), 0)
        .unwrap();
    assert_limits(&restored, SAVED_MODEL, saved_limits);

    let vllm_edit = serde_json::from_value(json!({
        "name": "vLLM provider", "model": VLLM_MODEL, "baseUrl": format!("{base_url}/fresh"),
        "authentication": "none", "revision": 1,
    }))
    .unwrap();
    let edit = prepare_save(&db, Some(saved_id), vllm_edit).unwrap();
    let edit = validate_save(edit).await.unwrap();
    restored
        .mutate_provider(
            &mut db,
            Mutation::Save(Box::new(edit)),
            Default::default(),
            0,
        )
        .unwrap();
    assert_limits(
        &restored,
        VLLM_MODEL,
        ModelTokenLimits {
            context_window: Some(8_192),
            ..Default::default()
        },
    );
    server.abort();
}
