use std::time::Duration;

use rig_core::message::{CallId, ToolCall, ToolFunction, ToolName};
use serde_json::json;
use tokio::runtime::Handle;
use tokio::time::timeout;

use super::*;
use metheus_daemon_core::conversation_writer::{self, ConversationStartup, MessageOutcome};
use metheus_daemon_core::file_changes::test_support::pause_validation;
use metheus_daemon_core::recall::Recall;
use metheus_daemon_core::runtime_port::test_support::NoPlanning;
use metheus_daemon_core::store::{MessageInput, Store, scheduled_tasks::Arguments};

#[tokio::test]
async fn an_answerless_streamed_turn_settles_without_a_failure_notification() {
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let bot = store.create_bot("Silent Bot".into()).await.unwrap().id;
    let provider = |model: &str| {
        serde_json::from_value(
            json!({"provider":"openai", "model":model, "apiKey":"test-provider-key"}),
        )
        .unwrap()
    };
    assert!(matches!(
        store
            .update_settings(provider("gpt-4o"), Default::default())
            .await
            .unwrap(),
        metheus_daemon_core::settings::Update::Saved(_)
    ));
    let (turns, pending) = mpsc::unbounded_channel();
    let (writer, commands) = conversation_writer::channel();
    let mut app = App::new();
    app.insert_resource(Writer(writer));
    crate::agent::recovery::register(&mut app, &store);
    add(&mut app, pending);

    let world = app.world_mut();
    let root = world
        .spawn((
            BotAgent(bot),
            Conversation::default(),
            LiveSources::default(),
        ))
        .id();
    let turn = world.spawn(TurnOf(root)).id();
    let turn_id = {
        let mut reply = world.get_mut::<ReplyTurn>(turn).unwrap();
        reply.streamed = true;
        reply.id
    };
    // A detached Turn has no Conversation work rows, even before it streams a fragment.
    assert!(matches!(
        store
            .update_settings(provider("gpt-4.1-mini"), Default::default())
            .await
            .unwrap(),
        metheus_daemon_core::settings::Update::ConfirmationRequired
    ));
    store.publish_fragment(
        bot,
        ReplyFragment {
            turn_id,
            segment: 0,
            text: "Partial reply".into(),
        },
        &[],
    );
    world.entity_mut(turn).insert(Settled);
    finish_turns(world);
    assert!(matches!(
        store
            .update_settings(provider("gpt-4.1-mini"), Default::default())
            .await
            .unwrap(),
        metheus_daemon_core::settings::Update::Saved(_)
    ));
    drop(app);

    let runtime = Handle::current();
    timeout(
        Duration::from_secs(5),
        conversation_writer::run(
            store.clone(),
            Arc::new(turns),
            NoPlanning,
            commands,
            Recall::start(&runtime, None, store.clone()),
            ConversationStartup::default(),
        ),
    )
    .await
    .unwrap();

    let events = store.events_after(bot, 0).await.unwrap();
    assert!(store.live_events_after(0).await.unwrap().is_empty());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].name, "settled");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&events[0].data).unwrap(),
        json!({"turnId": turn_id})
    );
    let snapshot = store.conversation_snapshot(bot).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(snapshot).unwrap()["provisional"],
        json!([])
    );
}

#[tokio::test]
async fn settlement_holds_the_execution_lease_until_the_writer_persists_it() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Lease Bot".into()).await.unwrap().id;
    let provider = |model: &str| {
        serde_json::from_value(json!({"provider":"openai", "model":model, "apiKey":"test-key"}))
            .unwrap()
    };
    store
        .update_settings(provider("gpt-4o"), Default::default())
        .await
        .unwrap();
    let (turns, pending) = mpsc::unbounded_channel();
    let (writer, commands) = conversation_writer::channel();
    let mut app = App::new();
    app.insert_resource(Writer(writer));
    crate::agent::recovery::register(&mut app, &store);
    add(&mut app, pending);
    let world = app.world_mut();
    let root = world
        .spawn((
            BotAgent(bot),
            Conversation::default(),
            LiveSources::default(),
        ))
        .id();
    let (stream, mut events) = mpsc::channel(1);
    let retained = ReplySink::new(stream);
    world
        .spawn((TurnOf(root), ReplySubscriber(retained.clone())))
        .insert(Settled);
    finish_turns(world);
    drop(app);

    assert!(matches!(
        store
            .update_settings(provider("gpt-4.1-mini"), Default::default())
            .await
            .unwrap(),
        metheus_daemon_core::settings::Update::ConfirmationRequired
    ));
    conversation_writer::run(
        store.clone(),
        Arc::new(turns),
        NoPlanning,
        commands,
        Recall::start(&Handle::current(), None, store.clone()),
        Default::default(),
    )
    .await;
    assert!(events.try_recv().is_ok());
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::error::TryRecvError::Disconnected)
    ));
    drop(retained);
    assert!(matches!(
        store
            .update_settings(provider("gpt-4.1-mini"), Default::default())
            .await
            .unwrap(),
        metheus_daemon_core::settings::Update::Saved(_)
    ));
}

#[tokio::test]
async fn a_steered_post_subscriber_joins_at_the_next_model_step() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Steered Bot".into()).await.unwrap().id;
    let mut turn = ReplyTurn {
        id: Uuid::new_v4(),
        streamed: false,
        started_reports: 0,
        model: None,
        last_interim: None,
    };
    let (first_tx, mut first) = mpsc::channel(4);
    let mut delivery = TurnDelivery {
        streams: vec![ReplySink::new(first_tx)],
        ..Default::default()
    };
    turn.begin_model_step(EffectId::from_raw(1), delivery.streams.len());
    let original_step = turn.model.unwrap();
    let (steered_tx, mut steered) = mpsc::channel(4);
    delivery.streams.push(ReplySink::new(steered_tx));
    let publish = |step: ModelStep| {
        store.publish_fragment(
            bot,
            ReplyFragment {
                turn_id: step.position.turn_id,
                segment: step.position.segment,
                text: "Partial".into(),
            },
            delivery.admitted_streams(step),
        );
    };
    publish(original_step);
    assert!(first.try_recv().is_ok());
    assert!(matches!(
        steered.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    turn.begin_model_step(EffectId::from_raw(2), delivery.streams.len());
    let next_step = turn.model.unwrap();
    assert_eq!(
        next_step.position.segment,
        original_step.position.segment + 1
    );
    publish(next_step);
    assert!(first.try_recv().is_ok());
    assert!(steered.try_recv().is_ok());
}

#[tokio::test]
async fn another_bot_can_send_a_message_during_file_trigger_validation() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().canonicalize().unwrap();
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let first = store.create_bot("File watcher".into()).await.unwrap().id;
    let second = store.create_bot("Other Bot".into()).await.unwrap().id;
    let settings = serde_json::from_value(json!({
        "provider": "openai", "model": "gpt-4o", "apiKey": "test-provider-key"
    }))
    .unwrap();
    assert!(matches!(
        store
            .update_settings(settings, Default::default())
            .await
            .unwrap(),
        metheus_daemon_core::settings::Update::Saved(_)
    ));
    let (turns, mut dispatched) = mpsc::unbounded_channel();
    let (writer, commands) = conversation_writer::channel();
    let runtime = Handle::current();
    let mut app = crate::agent::headless_app(
        mpsc::unbounded_channel().1,
        writer.clone(),
        runtime.clone(),
        &workspace,
        &store,
    );
    app.insert_resource(WorkspaceRoot(workspace.clone()));
    let writer_task = tokio::spawn(conversation_writer::run(
        store.clone(),
        crate::agent::runtime::control(&app, turns),
        NoPlanning,
        commands,
        Recall::start(&runtime, None, store.clone()),
        ConversationStartup {
            workspace: Some(workspace.clone()),
            ..Default::default()
        },
    ));
    let send_message = |bot, text: &str| {
        let writer = writer.clone();
        let text = text.to_owned();
        async move {
            writer
                .admit_message(
                    bot,
                    MessageInput::Text {
                        request_id: None,
                        text,
                        submissions: Vec::new(),
                    },
                    None,
                    None,
                )
                .await
        }
    };
    let request = "Watch release.txt and report changes.";
    let deadline = Duration::from_secs(5);
    assert!(matches!(
        timeout(deadline, send_message(first, request)).await,
        Ok(Ok(MessageOutcome::Accepted(_)))
    ));
    let Ok(Some(RuntimeCommand::Message(message))) = timeout(deadline, dispatched.recv()).await
    else {
        panic!("the first Bot should receive its message");
    };

    let (entered, resume) = pause_validation(workspace);
    let world = app.world_mut();
    let tool = world
        .query::<(Entity, &ToolDef)>()
        .iter(world)
        .find(|(_, def)| def.0.name.as_str() == "scheduled_tasks")
        .unwrap()
        .0;
    let mut history = Conversation::default();
    let entry = history.push(Message::user(request));
    let agent = world.spawn((BotAgent(first), history)).id();
    let call = world
        .spawn((
            Decision::default(),
            ModelUserInput {
                entry,
                authored: true,
            },
            UserMessageOrigin(UserMessageSource {
                bot: first,
                message_id: message.message_id,
            }),
        ))
        .id();
    let arguments = json!({
        "action": "create", "name": "Release file", "instructions": "Report changes.",
        "trigger": { "kind": "file_change", "path": "release.txt" }, "evidence": request
    });
    world.trigger(ToolCalled {
        entity: tool,
        call,
        agent,
        agent_id: AgentId(first.to_string()),
        effect: EffectId::from_raw(1),
        parent: None,
        args: serde_json::from_value::<Arguments>(arguments.clone()).unwrap(),
        tool_call: ToolCall::new(
            CallId::from_wire("create-file-trigger"),
            ToolFunction::new(ToolName::new("scheduled_tasks").unwrap(), arguments),
        ),
    });
    timeout(deadline, entered).await.unwrap().unwrap();
    let admission = timeout(Duration::from_secs(1), send_message(second, "Hello")).await;
    resume.send(()).unwrap();
    assert!(
        matches!(admission, Ok(Ok(MessageOutcome::Accepted(_)))),
        "the other Bot's message should be admitted while validation is paused"
    );
    assert!(
        matches!(dispatched.try_recv(), Ok(RuntimeCommand::Message(message)) if message.bot == second)
    );
    assert!(
        matches!(timeout(deadline, dispatched.recv()).await, Ok(Some(RuntimeCommand::ArmScheduled { bot, .. })) if bot == first)
    );
    writer_task.abort();
}
