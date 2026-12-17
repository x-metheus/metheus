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
async fn an_answerless_detached_turn_settles_without_a_failure_notification() {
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
    // A detached Turn has no Conversation work rows.
    assert!(matches!(
        store
            .update_settings(provider("gpt-4.1-mini"), Default::default())
            .await
            .unwrap(),
        metheus_daemon_core::settings::Update::ConfirmationRequired
    ));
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
    assert!(events.is_empty());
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

#[test]
fn interim_text_ignores_only_same_step_top_level_purpose_echoes() {
    use rig_core::message::AssistantContent;
    let text = "Checking reports";
    let project = |name: &str, args: serde_json::Value| {
        let function = ToolFunction::new(ToolName::new(name).unwrap(), args);
        interim_text(&AssistantMessage::new(vec![
            AssistantContent::text(format!("  {text}  ")),
            AssistantContent::ToolCall(ToolCall::new(CallId::from_wire("a"), function)),
        ]))
    };
    assert_eq!(
        project("mcp_call", json!({"purpose":" Checking reports\n"})),
        None
    );
    for (name, args) in [
        ("mcp_call", json!({"arguments":{"purpose":text}})),
        ("message", json!({"purpose":text})),
        ("read", json!({"purpose":text})),
        ("web_search", json!({"purpose":" "})),
        ("web_fetch", json!({"purpose":"Different purpose"})),
    ] {
        assert_eq!(project(name, args).as_deref(), Some(text), "{name}");
    }
}

#[test]
fn a_steered_post_subscriber_joins_at_the_next_model_step() {
    let mut turn = ReplyTurn {
        id: Uuid::new_v4(),
        evidence: Default::default(),
        started_reports: 0,
        model: None,
        last_interim: None,
    };
    let (first_tx, _first) = mpsc::channel(4);
    let mut delivery = TurnDelivery {
        streams: vec![ReplySink::new(first_tx)],
        ..Default::default()
    };
    turn.begin_model_step(EffectId::from_raw(1), delivery.streams.len());
    let original_step = turn.model.unwrap();
    let (steered_tx, _steered) = mpsc::channel(4);
    delivery.streams.push(ReplySink::new(steered_tx));
    assert_eq!(delivery.admitted_streams(original_step).len(), 1);
    turn.begin_model_step(EffectId::from_raw(2), delivery.streams.len());
    assert_eq!(delivery.admitted_streams(turn.model.unwrap()).len(), 2);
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
