pub(crate) mod frames;
mod loop_breaker;
pub(crate) mod model;
mod scheduler;
pub(crate) mod steer;
mod unpublished_drafts;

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

impl ModelUserInput {
    fn single(history: &Conversation, entry: MessageId, source: UserMessageSource) -> Self {
        Self {
            messages: Arc::new([AuthoredMessage {
                entry,
                source,
                desktop: None,
                original: history
                    .entry(history.index_of(entry).unwrap())
                    .unwrap()
                    .message,
            }]),
            batch_start: 0,
        }
    }
}

impl steer::DeviceSender {
    pub async fn send(
        &self,
        writer: &conversation_writer::ConversationWriter,
        bot: Uuid,
        text: &str,
    ) {
        let input = MessageInput::Text {
            request_id: None,
            text: text.into(),
            submissions: vec![],
        };
        assert!(matches!(
            writer.admit_message(bot, input, Some(self.id), None).await,
            Ok(MessageOutcome::Accepted(_))
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn a_second_device_can_send_while_the_admitted_model_is_held() {
    use rig_core::completion::CompletionRequest;
    use rig_core::effect::EffectKind;
    use rig_core::serve::Dispatch;
    use steer::{DeviceSender, RecoveryHome};

    let home = RecoveryHome::new();
    let store = home.open();
    let bot = store.create_bot("Labels".into()).await.unwrap().id;
    let laptop = DeviceSender::pair(&store, "Laptop").await;
    let phone = DeviceSender::pair(&store, "Phone").await;
    assert_ne!(laptop.id, phone.id);
    let (model, mut calls) = model::ScriptedModel::new();
    let _model = providers::override_model(&store, bot, model).await.unwrap();
    let (tx, mut turns) = mpsc::unbounded_channel();
    let (writer, commands) = conversation_writer::channel();
    let worker = tokio::spawn(conversation_writer::run(
        store.clone(),
        Arc::new(tx),
        NoPlanning,
        commands,
        Recall::start(&Handle::current(), None, store.clone()),
        Default::default(),
    ));
    laptop.send(&writer, bot, "Read the label.").await;
    // Admission has committed before the runtime takes even its first frame.
    let snapshot = store.conversation_snapshot(bot).await.unwrap().unwrap();
    assert_eq!(snapshot.work.len(), 1);
    assert_eq!(snapshot.work[0].status, "queued");
    let Ok(RuntimeCommand::Message(first)) = turns.try_recv() else {
        panic!("expected first message")
    };
    assert_eq!(snapshot.work[0].message_id, first.message_id);
    assert_eq!(first.desktop, Some(laptop.id));
    let connection = providers::resolve(&store.foreground_model().unwrap().unwrap()).unwrap();
    let request = CompletionRequest::new(first.text.clone());
    let run = tokio::spawn(async move {
        connection
            .handler
            .0
            .handle(
                EffectKind::Completion {
                    request: request.into(),
                    stream: true,
                },
                Dispatch::new(EffectId::from_raw(1), true),
            )
            .await
    });
    let mut held = calls.recv().await.unwrap();
    assert!(held.streaming);
    assert!(
        matches!(&**held.request.chat_history.last().unwrap(), Message::User {content} if content[0].as_text() == Some("Read the label."))
    );
    phone.send(&writer, bot, "The blue one.").await;
    let Some(RuntimeCommand::Message(second)) = turns.recv().await else {
        panic!("expected mid-flight message")
    };
    assert_eq!(second.desktop, Some(phone.id));
    assert!(second.message_id > first.message_id);
    assert!(!held.response.is_closed());
    run.abort();
    held.response.closed().await;
    drop((first, second));
    writer.drain();
    worker.await.unwrap();
    drop(store);
    let recovered = home.open();
    use ring::digest::{SHA256, digest};
    assert_eq!(
        recovered
            .authenticate_device(digest(&SHA256, phone.token.as_bytes()))
            .await
            .unwrap(),
        Some(phone.id)
    );
    let history =
        serde_json::to_value(recovered.conversation(bot).await.unwrap().unwrap()).unwrap();
    assert_eq!(history["messages"][1]["text"], "The blue one.");
}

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
    assert!(
        serde_json::to_value(snapshot)
            .unwrap()
            .get("provisional")
            .is_none()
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
fn quoted_instructions_are_bound_to_the_frozen_step_and_can_be_withdrawn() {
    let mut world = World::new();
    world.add_observer(on_delivery);
    let bot = Uuid::new_v4();
    let agent = world.spawn(Conversation::default()).id();
    let turn = world.spawn_empty().id();
    let deliver = |world: &mut World, message_id, text: &str| {
        let id = world
            .get_mut::<Conversation>(agent)
            .unwrap()
            .push(Message::user(text));
        world.spawn((
            ForAgent(agent),
            DeliveredAs(id),
            DeliveredIn(turn),
            UserMessageOrigin(UserMessageSource { bot, message_id }),
        ));
        world.flush();
        id
    };
    let freeze = |world: &World, effect| {
        world
            .get::<TurnDelivery>(turn)
            .unwrap()
            .freeze(
                EffectId::from_raw(effect),
                world.get::<Conversation>(agent).unwrap(),
            )
            .unwrap()
            .authored
    };
    let quote = "Stop the Alder lookup.";
    deliver(&mut world, 31, quote);
    let newest = deliver(&mut world, 36, quote);
    deliver(&mut world, 40, "Don't email the report.");
    deliver(&mut world, 41, "Also include today's date.");
    let first = freeze(&world, 1);
    assert_eq!(first.messages[1].entry, newest);
    assert_eq!(first.authored_evidence(quote, None).unwrap().message_id, 36);
    assert!(first.authored_evidence("lookup.Also", None).is_none());
    deliver(&mut world, 43, "Actually, don't stop the Alder lookup.");
    let second = freeze(&world, 2);
    assert!(second.authored_evidence(quote, None).is_none());
    assert!(second.authored_evidence("Alder lookup.", None).is_none());
    assert_eq!(first.authored_evidence(quote, None).unwrap().message_id, 36);
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Checking."));
    deliver(&mut world, 51, "Use the blue folder.");
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("I'll look."));
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::user("plugin report"));
    let last = freeze(&world, 3);
    assert_eq!(
        last.messages
            .iter()
            .map(|m| m.source.message_id)
            .collect::<Vec<_>>(),
        [31, 36, 40, 41, 43, 51]
    );
    assert_eq!(
        last.authored_evidence("blue folder", None)
            .unwrap()
            .message_id,
        51
    );
    assert!(last.authored_evidence("plugin report", None).is_none());
    assert!(last.authored_evidence("today's date", None).is_none());

    for (index, (message, allowed)) in [
        (
            "I said 'Stop the Alder lookup.' but I take that back",
            false,
        ),
        (
            "Stop the Alder lookup. But I revoke that instruction.",
            false,
        ),
        (
            "Stop the Alder lookup. I withdraw 'Stop the Alder lookup.'",
            false,
        ),
        (
            "Stop the Alder lookup. Don't send mail. Don't stop the lookup.",
            false,
        ),
        ("Stop the Alder lookup. Don't stop the lookup.", false),
        ("Stop the Alder lookup. Scratch that.", false),
        ("Stop the Alder lookup. I take that back.", false),
        ("Stop the Alder lookup. Never mind.", false),
        ("Stop the Alder lookup. Check Birch instead.", false),
        (
            "Stop the Alder lookup, actually stop the Birch lookup instead.",
            false,
        ),
        (
            "Please, stop the Alder lookup. Stop the Birch lookup instead.",
            false,
        ),
        (
            "Stop the Alder lookup. Don't ever stop the Alder lookup.",
            false,
        ),
        ("Stop the Alder lookup. Cancel that.", false),
        ("Stop the Alder lookup. Don't email anyone.", true),
        ("Stop the Alder lookup. Never send the archive.", true),
        ("Don't publish anything. Stop the Alder lookup.", true),
    ]
    .into_iter()
    .enumerate()
    {
        deliver(&mut world, 60 + index as i64, message);
        let input = freeze(&world, 4 + index as u64);
        assert_eq!(
            input.authored_evidence(quote, None).is_some(),
            allowed,
            "{message}"
        );
        assert_eq!(
            input.authored_evidence("Alder lookup.", None).is_some(),
            allowed,
            "partial quote: {message}"
        );
        assert_eq!(
            input.authored_evidence(message, None).is_some(),
            allowed,
            "whole message: {message}"
        );
    }
    assert!(
        freeze(&world, 20)
            .authored_evidence("Don't publish anything.", None)
            .is_some()
    );
    let correction = "Check the Alder label instead.";
    deliver(&mut world, 79, correction);
    let revised = freeze(&world, 21);
    assert!(revised.authored_evidence(correction, None).is_some());
    assert!(revised.authored_evidence(quote, None).is_none());
    let retracted = "I said 'Stop the Alder lookup.' but I revoke that instruction.";
    deliver(&mut world, 80, retracted);
    assert!(
        freeze(&world, 22)
            .authored_evidence(retracted, None)
            .is_none()
    );
    // Subsequent message with adverbial negation revokes both the earlier quote
    // and a verbatim quote of the revocation message itself.
    deliver(&mut world, 81, quote);
    let adverb_msg = "Don't ever stop the Alder lookup.";
    deliver(&mut world, 82, adverb_msg);
    let adverb_revoked = freeze(&world, 23);
    assert!(adverb_revoked.authored_evidence(quote, None).is_none());
    assert!(adverb_revoked.authored_evidence(adverb_msg, None).is_none());
    // Preceding unrelated prohibition in sentence 1 must not hide the
    // affirmative Stop in sentence 2 from a later revocation.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 83, "Don't email anyone. Stop the Alder lookup.");
    deliver(&mut world, 84, "Don't stop the Alder lookup.");
    assert!(freeze(&world, 24).authored_evidence(quote, None).is_none());
    // Standalone "Cancel that <object>." remains valid authorization, while
    // a later bare "Cancel that." revokes an earlier instruction.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    let standalone_cancel = "Cancel that Alder lookup.";
    deliver(&mut world, 85, standalone_cancel);
    assert_eq!(
        freeze(&world, 25)
            .authored_evidence(standalone_cancel, None)
            .unwrap()
            .message_id,
        85
    );
    deliver(&mut world, 86, "Actually, use blue instead.");
    assert_eq!(
        freeze(&world, 26)
            .authored_evidence("Actually, use blue instead.", None)
            .unwrap()
            .message_id,
        86
    );
    deliver(&mut world, 87, "Cancel that.");
    assert!(
        freeze(&world, 27)
            .authored_evidence("use blue instead", None)
            .is_none()
    );
    // Revoking an earlier unrelated instruction ("Email me") in sentence 1 or
    // sentence 2 must NOT reject an independent stop instruction.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 88, "Email me the report.");
    deliver(&mut world, 89, "Don't email anyone. Stop the Alder lookup.");
    assert_eq!(
        freeze(&world, 28)
            .authored_evidence(quote, None)
            .unwrap()
            .message_id,
        89
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 90, "Email me the report.");
    deliver(&mut world, 91, "Stop the Alder lookup. Don't email anyone.");
    assert_eq!(
        freeze(&world, 29)
            .authored_evidence(quote, None)
            .unwrap()
            .message_id,
        91
    );
    // Partial quote of a repeated phrase inside a revoking sentence must NOT
    // authorize the revoked earlier instruction, with or without a comma.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 92, quote);
    deliver(&mut world, 93, "For the Alder lookup please don't stop it.");
    assert!(
        freeze(&world, 30)
            .authored_evidence("Alder lookup", None)
            .is_none()
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 94, quote);
    deliver(
        &mut world,
        95,
        "Regarding the Alder lookup, don't ever stop it.",
    );
    assert!(
        freeze(&world, 31)
            .authored_evidence("Alder lookup", None)
            .is_none()
    );
    // Unrelated earlier withdrawal in the same batch or same sentence must not
    // reject an independent stop instruction, and repeating "Cancel that <X>."
    // resolves to the newest matching message.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(
        &mut world,
        96,
        "Email me the report. Stop the Alder lookup.",
    );
    deliver(&mut world, 97, "Don't email anyone. Stop the Alder lookup.");
    assert_eq!(
        freeze(&world, 32)
            .authored_evidence(quote, None)
            .unwrap()
            .message_id,
        97
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 98, "Email me the report.");
    deliver(
        &mut world,
        99,
        "Stop the Alder lookup, but don't email anyone.",
    );
    assert_eq!(
        freeze(&world, 33)
            .authored_evidence("Stop the Alder lookup", None)
            .unwrap()
            .message_id,
        99
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 100, "Email me the report.");
    deliver(
        &mut world,
        101,
        "Don't email anyone, but stop the Alder lookup.",
    );
    assert_eq!(
        freeze(&world, 34)
            .authored_evidence("stop the Alder lookup.", None)
            .unwrap()
            .message_id,
        101
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 102, standalone_cancel);
    deliver(&mut world, 103, standalone_cancel);
    assert_eq!(
        freeze(&world, 35)
            .authored_evidence(standalone_cancel, None)
            .unwrap()
            .message_id,
        103
    );
    // An explicit later "Cancel that stop request." still revokes an earlier
    // "Stop the Alder lookup." instruction.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 104, quote);
    deliver(&mut world, 105, "Cancel that stop request.");
    assert!(freeze(&world, 36).authored_evidence(quote, None).is_none());
    // Shared subject words ("Alder") in an unrelated earlier instruction must
    // not cause an unrelated prohibition to reject a repeated stop quote.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(
        &mut world,
        106,
        "Email me the Alder report. Stop the Alder lookup.",
    );
    deliver(
        &mut world,
        107,
        "Don't email anyone. Stop the Alder lookup.",
    );
    assert_eq!(
        freeze(&world, 37)
            .authored_evidence(quote, None)
            .unwrap()
            .message_id,
        107
    );
    // Same-message "Cancel that now." and "Cancel that please." still revoke
    // the earlier clause, while a later command targeting a different lookup
    // ("Cancel that Birch lookup.") does not revoke the Alder stop.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 108, "Stop the Alder lookup. Cancel that now.");
    assert!(freeze(&world, 38).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 109, "Stop the Alder lookup, please.");
    deliver(
        &mut world,
        110,
        "Stop the Alder lookup, please. Cancel that please.",
    );
    assert!(
        freeze(&world, 39)
            .authored_evidence("Stop the Alder lookup, please.", None)
            .is_none()
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 111, quote);
    deliver(&mut world, 112, "Cancel that Birch lookup.");
    assert_eq!(
        freeze(&world, 40)
            .authored_evidence(quote, None)
            .unwrap()
            .message_id,
        111
    );
    // Modifiers around an explicit prior-instruction withdrawal still revoke
    // the earlier quote, while repeating "Cancel that plan." stays valid.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 113, quote);
    deliver(&mut world, 114, "Cancel that last stop request.");
    assert!(freeze(&world, 41).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 115, quote);
    deliver(&mut world, 116, "Cancel that stop request immediately.");
    assert!(freeze(&world, 42).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 117, "Cancel that plan.");
    deliver(&mut world, 118, "Cancel that plan.");
    assert_eq!(
        freeze(&world, 43)
            .authored_evidence("Cancel that plan.", None)
            .unwrap()
            .message_id,
        118
    );
    // Meta-instruction withdrawals ("message", "change", verbatim
    // "Cancel that instruction.") revoke prior instructions, while a distinct
    // compound target ("Birch purchase order") does not revoke an Alder stop.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 119, quote);
    deliver(&mut world, 120, "Cancel that message.");
    assert!(freeze(&world, 44).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    let switch_quote = "Switch the Alder report from PDF to CSV.";
    deliver(&mut world, 121, switch_quote);
    deliver(&mut world, 122, "Cancel that change.");
    assert!(
        freeze(&world, 45)
            .authored_evidence(switch_quote, None)
            .is_none()
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 123, standalone_cancel);
    deliver(&mut world, 124, "Cancel that instruction.");
    assert!(
        freeze(&world, 46)
            .authored_evidence("Cancel that instruction.", None)
            .is_none()
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 125, quote);
    deliver(&mut world, 126, quote);
    deliver(&mut world, 127, "Cancel that Birch purchase order.");
    assert_eq!(
        freeze(&world, 47)
            .authored_evidence(quote, None)
            .unwrap()
            .message_id,
        126
    );
    // Trailing modifiers or follow-up clauses after an explicit meta-retraction
    // still revoke the earlier quote, while a prior declarative sentence does
    // not turn "Cancel that Alder lookup." into a self-retraction.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 128, quote);
    deliver(
        &mut world,
        129,
        "Cancel that stop request and continue the Alder lookup.",
    );
    assert!(freeze(&world, 48).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 130, quote);
    deliver(&mut world, 131, "Cancel that stop request at once.");
    assert!(freeze(&world, 49).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 132, "The Alder lookup is running.");
    deliver(&mut world, 133, standalone_cancel);
    assert_eq!(
        freeze(&world, 50)
            .authored_evidence(standalone_cancel, None)
            .unwrap()
            .message_id,
        133
    );
    // Adverb-prefixed imperatives ("Quickly stop...", "Immediately stop...")
    // still detect "Cancel that stop.", while "Cancel that request for the
    // Birch lookup." preserves both independent commands.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    let quick_stop = "Quickly stop the Alder lookup.";
    deliver(&mut world, 134, quick_stop);
    deliver(&mut world, 135, "Cancel that stop.");
    assert!(
        freeze(&world, 51)
            .authored_evidence(quick_stop, None)
            .is_none()
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    let immediate_stop = "Immediately stop the Alder lookup.";
    deliver(&mut world, 136, immediate_stop);
    deliver(&mut world, 137, "Cancel that stop.");
    assert!(
        freeze(&world, 52)
            .authored_evidence(immediate_stop, None)
            .is_none()
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 138, quote);
    let birch_req = "Cancel that request for the Birch lookup.";
    deliver(&mut world, 139, birch_req);
    let both = freeze(&world, 53);
    assert_eq!(both.authored_evidence(quote, None).unwrap().message_id, 138);
    assert_eq!(
        both.authored_evidence(birch_req, None).unwrap().message_id,
        139
    );
    // Repeated cancellation markers in one clause must all be checked so a
    // second "cancel that stop request" still revokes the earlier stop.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 140, quote);
    deliver(
        &mut world,
        141,
        "Cancel that request for the Birch lookup and cancel that stop request.",
    );
    assert!(freeze(&world, 54).authored_evidence(quote, None).is_none());
    // Standalone "Forget that <fact>." authorizes UserMemory deletion, while
    // bare "Forget that." after an instruction still revokes it.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    let forget_fact = "Forget that my preferred name is Élodie.";
    deliver(&mut world, 142, forget_fact);
    assert_eq!(
        freeze(&world, 55)
            .authored_evidence(forget_fact, None)
            .unwrap()
            .message_id,
        142
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 143, quote);
    deliver(&mut world, 144, "Forget that.");
    assert!(freeze(&world, 56).authored_evidence(quote, None).is_none());
    // Adverb-modified "Forget that stop request entirely." and revoking a prior
    // "Forget that..." instruction both reject the earlier quote.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 145, quote);
    deliver(&mut world, 146, "Forget that stop request entirely.");
    assert!(freeze(&world, 57).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 147, forget_fact);
    deliver(
        &mut world,
        148,
        "Cancel that request to forget my preferred name.",
    );
    assert!(
        freeze(&world, 58)
            .authored_evidence(forget_fact, None)
            .is_none()
    );
    // Names and verbs ending in "-ly" ("Emily", "reply") are not treated as
    // generic cancel modifiers.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 149, quote);
    deliver(&mut world, 150, "Cancel that order for Emily.");
    assert_eq!(
        freeze(&world, 59)
            .authored_evidence(quote, None)
            .unwrap()
            .message_id,
        149
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    let reply_quote = "Reply to Alice.";
    deliver(&mut world, 151, reply_quote);
    deliver(&mut world, 152, "Cancel that reply to Alice.");
    assert!(
        freeze(&world, 60)
            .authored_evidence(reply_quote, None)
            .is_none()
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 153, quote);
    deliver(&mut world, 154, "Cancel that stop request instantly.");
    assert!(freeze(&world, 61).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 155, quote);
    deliver(
        &mut world,
        156,
        "Cancel that stop request for the Birch lookup.",
    );
    assert_eq!(
        freeze(&world, 62)
            .authored_evidence(quote, None)
            .unwrap()
            .message_id,
        155
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 157, reply_quote);
    deliver(&mut world, 158, "Cancel that reply to Alice instantly.");
    assert!(
        freeze(&world, 63)
            .authored_evidence(reply_quote, None)
            .is_none()
    );
    // Trailing adverbial phrases ("without delay") do not defeat an explicit
    // revocation, while distinct multiword targets ("Alice Kelly" vs "Alice
    // Smith") never lose authorization to a suffix heuristic.
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 159, quote);
    deliver(
        &mut world,
        160,
        "Cancel that stop request for the Alder lookup without delay.",
    );
    assert!(freeze(&world, 64).authored_evidence(quote, None).is_none());
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    let alice_smith = "Stop the lookup for Alice Smith.";
    deliver(&mut world, 161, alice_smith);
    deliver(&mut world, 162, "Cancel that stop for Alice Kelly.");
    assert_eq!(
        freeze(&world, 65)
            .authored_evidence(alice_smith, None)
            .unwrap()
            .message_id,
        161
    );
    world
        .get_mut::<Conversation>(agent)
        .unwrap()
        .push(Message::assistant("Standing by."));
    deliver(&mut world, 163, alice_smith);
    deliver(&mut world, 164, "Cancel that request for Alice Kelly.");
    assert_eq!(
        freeze(&world, 66)
            .authored_evidence(alice_smith, None)
            .unwrap()
            .message_id,
        163
    );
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
    let input = ModelUserInput::single(
        &history,
        entry,
        UserMessageSource {
            bot: first,
            message_id: message.message_id,
        },
    );
    let agent = world.spawn((BotAgent(first), history)).id();
    let call = world.spawn((Decision::default(), input)).id();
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
