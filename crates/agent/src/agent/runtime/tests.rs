use std::future::pending;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;

use rig_core::effect::{EffectKind, FamilyDescriptor, HandlerDescriptor, family, model_key};
use rig_core::serve::{Dispatch, Reply, Serve};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout};
use uuid::Uuid;

use super::*;
use crate::agent::{headless_app, providers};
use metheus_daemon_core::conversation_writer::{self, MessageOutcome, SettledTurn, WriterError};
use metheus_daemon_core::duties;
use metheus_daemon_core::recall::Recall;
use metheus_daemon_core::runtime_port::test_support::NoPlanning;
use metheus_daemon_core::shutdown::Drain;
use metheus_daemon_core::store::MessageInput;
use metheus_daemon_core::store::work::{Settlement, UserMessageSource};

#[tokio::test]
async fn every_rig_tool_needs_a_loading_policy_even_if_no_agent_has_access() {
    use crate::agent::tool_discovery::ConversationTools;
    use rig_core::completion::ToolDefinition;
    use rig_core::message::ToolName;

    let file = tempfile::NamedTempFile::new().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let store = Store::open(file.path()).unwrap();
    let (writer, _commands) = conversation_writer::channel();
    let (_, pending) = mpsc::unbounded_channel();
    let mut app = headless_app(pending, writer, Handle::current(), scratch.path(), &store);
    ConversationTools::validate(app.world_mut()).unwrap();
    app.world_mut().spawn(ToolDef(Arc::new(ToolDefinition::new(
        ToolName::new("unclassified").unwrap(),
        "A new tool",
        serde_json::json!({"type":"object"}),
    ))));
    let error = ConversationTools::validate(app.world_mut()).unwrap_err();
    assert!(error.to_string().contains("unclassified"), "{error}");
}

#[test]
fn submission_enqueues_before_waking_and_preserves_the_reply_channels() {
    let (commands, receiver) = mpsc::unbounded_channel();
    let receiver = Mutex::new(receiver);
    let mut app = App::new();
    app.insert_resource(Wake::new(move || {
        let Ok(RuntimeCommand::ScheduledEvents { observed, .. }) =
            receiver.lock().unwrap().try_recv()
        else {
            panic!("the schedule batch must be available when the runtime wakes");
        };
        observed.send(()).unwrap();
    }));
    let runtime = control(&app, commands);
    let (observed, mut acknowledgement) = oneshot::channel();
    runtime
        .submit(RuntimeCommand::ScheduledEvents {
            events: vec![],
            observed,
        })
        .unwrap();
    acknowledgement.try_recv().unwrap();

    let (commands, receiver) = mpsc::unbounded_channel();
    drop(receiver);
    let runtime = control(&app, commands);
    let (reply, mut result) = oneshot::channel();
    assert!(
        runtime
            .submit(RuntimeCommand::DeleteBot {
                bot: Uuid::new_v4(),
                reply
            })
            .is_err()
    );
    assert_eq!(
        result.try_recv().unwrap(),
        Err(WriterError::RuntimeUnavailable)
    );
}

#[tokio::test(start_paused = true)]
async fn graceful_exit_and_restart_use_the_same_five_second_drain() {
    for (restart, stall_http, expected) in [
        (false, false, ExitOutcome::Exit(ExitCode::SUCCESS)),
        (false, true, ExitOutcome::Exit(ExitCode::SUCCESS)),
        (true, true, ExitOutcome::Restart),
    ] {
        let file = tempfile::NamedTempFile::new().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let store = Store::open(file.path()).unwrap();
        let shutdown = store.shutdown().clone();
        let (turns, pending_commands) = mpsc::unbounded_channel();
        let (writer, commands) = conversation_writer::channel();
        let handle = Handle::current();
        let mut app = headless_app(
            pending_commands,
            writer.clone(),
            handle.clone(),
            scratch.path(),
            &store,
        );
        let (frame, mut frames) = mpsc::unbounded_channel();
        app.insert_resource(Wake::new(move || {
            let _ = frame.send(());
        }));
        let runtime = control(&app, turns);
        let subscriptions = tokio::spawn(pending::<()>());
        let writer_task = tokio::spawn(conversation_writer::run(
            store.clone(),
            runtime.clone(),
            NoPlanning,
            commands,
            Recall::start(&handle, None, store.clone()),
            Default::default(),
        ));
        let (close_http, http_closed) = oneshot::channel();
        let (closing, closed) = oneshot::channel();
        let http = tokio::spawn(async move {
            http_closed.await.unwrap();
            closing.send(()).unwrap();
            if stall_http {
                pending::<()>().await;
            }
        });
        let http_abort = http.abort_handle();
        let drain = tokio::spawn(shutdown.clone().drain(
            Drain {
                runtime,
                subscriptions: subscriptions.abort_handle(),
                conversations: writer,
                writer: writer_task,
                store,
            },
            async move {
                close_http.send(()).unwrap();
                http.await.unwrap();
            },
        ));

        let requested_at = Instant::now();
        if restart {
            shutdown.request_restart();
            shutdown.request();
        } else {
            shutdown.request();
            shutdown.request_restart();
        }
        frames.recv().await.unwrap();
        assert!(shutdown.work_cancellation_requested());
        assert!(!shutdown.exit_ready());
        app.finish();
        app.cleanup();
        app.update();
        assert!(app.should_exit().is_none());
        closed.await.unwrap();

        if stall_http {
            tokio::time::advance(Duration::from_secs(4)).await;
            assert!(!shutdown.exit_ready());
        }
        drain.await.unwrap();
        frames.recv().await.unwrap();
        let elapsed = requested_at.elapsed();
        if stall_http {
            assert_eq!(elapsed, Duration::from_secs(5));
        } else {
            assert!(elapsed < Duration::from_secs(5));
        }
        assert_eq!(run(app, &shutdown), expected);
        http_abort.abort();
    }
}

#[tokio::test]
async fn work_cancellation_and_writer_drain_drop_an_in_flight_model_call() {
    for cancel_work in [true, false] {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let shutdown = store.shutdown().clone();
        let bot = store.create_bot("Release Bot".into()).await.unwrap().id;
        let (started, mut calls) = mpsc::unbounded_channel();
        let (dropped, mut cancellations) = mpsc::unbounded_channel();
        let _model = providers::override_model(&store, bot, BlockingModel { started, dropped })
            .await
            .unwrap();
        let (turns, mut requests) = mpsc::unbounded_channel();
        let mut app = App::new();
        app.insert_resource(Wake::default());
        let runtime = control(&app, turns);
        let (writer, commands) = conversation_writer::channel();
        let writer_task = tokio::spawn(conversation_writer::run(
            store.clone(),
            runtime.clone(),
            Planner(store.clone()),
            commands,
            Recall::start(&Handle::current(), None, store.clone()),
            Default::default(),
        ));

        let instruction = "Check the release feed daily.";
        assert!(matches!(
            writer
                .admit_message(
                    bot,
                    MessageInput::Text {
                        request_id: None,
                        text: instruction.to_owned(),
                        submissions: vec![],
                    },
                    None,
                    None
                )
                .await
                .unwrap(),
            MessageOutcome::Accepted(_)
        ));
        let Some(RuntimeCommand::Message(request)) = requests.recv().await else {
            panic!("expected the admitted user message");
        };
        let turn_id = Uuid::new_v4();
        let source = UserMessageSource {
            bot,
            message_id: request.message_id,
        };
        let started = store
            .start_work(bot, turn_id, vec![source], vec![])
            .await
            .unwrap();
        writer.settled(SettledTurn {
            bot,
            turn_id,
            answer: Ok(Some("Saved your duties.".into())),
            reply: None,
            duties: Some(duties::Update {
                changes: vec![duties::Change::Add {
                    text: instruction.to_owned(),
                }],
                evidence: instruction.to_owned(),
                source,
            }),
            work: Settlement {
                started,
                ..Default::default()
            },
            streams: vec![],
            executions: vec![request.execution],
        });
        timeout(Duration::from_secs(2), calls.recv())
            .await
            .unwrap()
            .unwrap();

        if cancel_work {
            let subscriptions = tokio::spawn(pending::<()>());
            let (close_http, http_closed) = oneshot::channel();
            let http = tokio::spawn(async { http_closed.await.unwrap() });
            let drain = tokio::spawn(shutdown.clone().drain(
                Drain {
                    runtime,
                    subscriptions: subscriptions.abort_handle(),
                    conversations: writer,
                    writer: writer_task,
                    store,
                },
                async move {
                    close_http.send(()).unwrap();
                    http.await.unwrap();
                },
            ));
            shutdown.request();
            timeout(Duration::from_secs(2), cancellations.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                !shutdown.exit_ready(),
                "the writer drain still waits for work acknowledgement"
            );
            shutdown.work_cancelled();
            drain.await.unwrap();
        } else {
            writer.drain();
            timeout(Duration::from_secs(2), cancellations.recv())
                .await
                .unwrap()
                .unwrap();
            writer_task.await.unwrap();
            assert!(!shutdown.work_cancellation_requested());
        }
    }
}

struct BlockingModel {
    started: mpsc::UnboundedSender<()>,
    dropped: mpsc::UnboundedSender<()>,
}

impl Serve for BlockingModel {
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

    async fn serve(&self, _: EffectKind, _: Dispatch) -> Reply {
        let _notify = NotifyOnDrop(self.dropped.clone());
        self.started.send(()).unwrap();
        pending().await
    }
}

struct NotifyOnDrop(mpsc::UnboundedSender<()>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}
