//! Exercise the runtime port against Rig's real Inbox and a held model call.
use super::*;
mod collaboration;
mod replacement;

use frames::Frames;
use rig_core::message::AssistantContent;

struct Fixture {
    rig: Frames,
    commands: mpsc::UnboundedSender<RuntimeCommand>,
    store: Store,
    bot: Uuid,
    _home: steer::RecoveryHome,
}

impl Fixture {
    async fn new() -> Self {
        let home = steer::RecoveryHome::new();
        let store = home.open();
        let bot = store.create_bot("Labels".into()).await.unwrap().id;
        let fixture = Self::from_store(home, store, bot);
        fixture.configure("gpt-4o").await;
        fixture
    }

    fn from_store(home: steer::RecoveryHome, store: Store, bot: Uuid) -> Self {
        let (commands, pending) = mpsc::unbounded_channel();
        let mut rig = Frames::new();
        let root = rig.root;
        rig.world()
            .entity_mut(root)
            .insert((BotAgent(bot), LiveSources::default()));
        let (writer, _) = conversation_writer::channel();
        crate::agent::recovery::register(&mut rig.app, &store);
        rig.app
            .insert_resource(Writer(writer))
            .insert_resource(Conversations {
                roots: HashMap::from([(bot, root)]),
                pending,
                deferred: VecDeque::new(),
                collaborations: HashMap::new(),
                settled: Vec::new(),
            })
            .add_observer(on_delivery)
            .add_systems(PreUpdate, deliver);
        crate::agent::conversation::scheduler::install_steer_order(&mut rig.app);
        Self {
            rig,
            commands,
            store,
            bot,
            _home: home,
        }
    }

    async fn configure(&self, model: &str) {
        let selection = serde_json::from_value(
            json!({"provider":"openai", "model":model, "apiKey":"fixture-key"}),
        )
        .unwrap();
        let confirm = serde_json::from_value(json!({"confirmSwitch":true})).unwrap();
        assert!(matches!(
            self.store
                .update_settings(selection, confirm)
                .await
                .unwrap(),
            metheus_daemon_core::settings::Update::Saved(_)
        ));
    }

    fn request(&self, message_id: i64) -> TurnRequest {
        TurnRequest {
            bot: self.bot,
            history: None,
            message_id,
            text: format!("Label {message_id}"),
            card_response: None,
            attachments: vec![],
            desktop: None,
            stream: None,
            execution: self.store.admit_execution(),
            continuation: None,
        }
    }

    fn card(&self, id: i64) {
        let mut request = self.request(id);
        request.card_response = Some(
            serde_json::from_value(json!({
                "card":{"messageId":id, "cardId":Uuid::new_v4()},
                "selection":{"questionId":"label", "optionId":"blue"},
                "enteredValues":{}, "botAuthored":{"prompt":"Color?", "optionLabel":"Blue"}
            }))
            .unwrap(),
        );
        self.send(request);
    }

    fn send(&self, request: TurnRequest) {
        self.commands
            .send(RuntimeCommand::Message(request))
            .unwrap();
    }

    fn turn(&self) -> Entity {
        self.rig
            .app
            .world()
            .get::<ActiveTurn>(self.rig.root)
            .unwrap()
            .turn()
    }

    fn inputs(&self) -> Vec<i64> {
        self.rig
            .app
            .world()
            .get::<TurnDelivery>(self.turn())
            .unwrap()
            .messages
            .iter()
            .map(|input| input.source.message_id)
            .collect()
    }

    fn model(&self) -> String {
        self.rig
            .app
            .world()
            .get::<Connection>(self.rig.root)
            .unwrap()
            .spec
            .reference()
    }

    fn assert_replies(&self, expected: &[&str]) {
        let world = self.rig.app.world();
        assert!(world.get::<ActiveTurn>(self.rig.root).is_none());
        let history = world.get::<Conversation>(self.rig.root).unwrap();
        let replies: Vec<_> = history
            .messages()
            .iter()
            .filter_map(|entry| match &**entry {
                Message::Assistant(reply) if !reply.text().is_empty() => Some(reply.text()),
                _ => None,
            })
            .collect();
        assert_eq!(replies, expected);
    }

    fn assert_pending_card_note(&self) {
        let history = self
            .rig
            .app
            .world()
            .get::<Conversation>(self.rig.root)
            .unwrap();
        let last = history.messages().len() - 1;
        assert_eq!(
            history.author(last),
            Some(&Author::plugin("metheus-daemon"))
        );
        assert!(
            matches!(&*history.messages()[last], Message::User { content }
            if content[0].as_text().unwrap().contains("pending card submission"))
        );
    }

    fn finish(&mut self) {
        self.reply("Done");
    }

    fn reply(&mut self, text: &str) {
        self.rig
            .answer(self.rig.root, vec![AssistantContent::text(text)]);
        self.rig.app.update();
        assert!(
            self.rig
                .app
                .world()
                .get::<ActiveTurn>(self.rig.root)
                .is_none()
        );
        self.rig.app.update();
    }
}

fn tool(id: &str, name: &str, args: serde_json::Value) -> AssistantContent {
    AssistantContent::ToolCall(ToolCall::new(
        CallId::from_wire(id),
        ToolFunction::new(ToolName::new(name).unwrap(), args),
    ))
}

#[tokio::test(start_paused = true)]
async fn scheduling_race_chat_overtakes_two_same_frame_cards_without_skipping_writes() {
    let mut fixture = Fixture::new().await;
    let root = fixture.rig.root;
    fixture.send(fixture.request(1));
    fixture.rig.app.update();
    fixture.rig.answer(
        root,
        vec![
            tool("first", "fixture_write", json!({"label":"A"})),
            tool("second", "fixture_write", json!({"label":"B"})),
        ],
    );
    fixture.rig.app.update();
    // Both clicks arrive while the second write is still waiting for the first.
    fixture.card(2);
    fixture.card(3);
    fixture.rig.app.update();
    for (index, result) in [(0, "Wrote A"), (1, "Wrote B")] {
        let world = fixture.rig.world();
        let (call, position) = world
            .query_filtered::<(Entity, &InReply), (With<ToolRequest>, With<Started>, Without<Outcome>)>()
            .single(world)
            .expect("one running write");
        assert_eq!(position.at().index, index);
        if index == 1 {
            assert_eq!(fixture.inputs(), [1]);
            fixture.send(fixture.request(4));
            let world = fixture.rig.world();
            world.run_schedule(PreUpdate);
            let notes: Vec<_> = world
                .query::<&Incoming>()
                .iter(world)
                .filter(|input| input.author == Author::plugin("metheus-daemon"))
                .map(|input| input.mode)
                .collect();
            assert_eq!(notes, [DeliveryMode::Inform]);
            fixture.rig.app.update();
        }
        fixture.rig.release(call, result);
        fixture.rig.app.update();
    }
    assert_eq!(fixture.inputs(), [1, 4]);
    fixture.assert_pending_card_note();
    fixture.reply("Labels written");
    assert_eq!(fixture.inputs(), [2]);
    fixture.reply("First selection");
    assert_eq!(fixture.inputs(), [3]);
    fixture.reply("Second selection");
    fixture.assert_replies(&["Labels written", "First selection", "Second selection"]);
}

#[tokio::test(start_paused = true)]
async fn scheduling_race_wait_decides_once_with_a_report_steer_and_card_in_one_pass() {
    use rig_basics::subagents::{Awaiting, Awaits, Report, Request, WAIT};

    for report_first in [true, false] {
        let mut fixture = Fixture::new().await;
        let root = fixture.rig.root;
        let reader = fixture.rig.child();
        let other = fixture.rig.child();
        let request = |child, name: &str| Request {
            id: RequestId(name.into()),
            to: fixture
                .rig
                .app
                .world()
                .get::<AgentId>(child)
                .unwrap()
                .clone(),
        };
        let reading = request(reader, "read");
        let outstanding = request(other, "compare");
        fixture
            .rig
            .world()
            .entity_mut(root)
            .insert(Awaiting(vec![reading.clone(), outstanding.clone()]));
        fixture.send(fixture.request(1));
        fixture.rig.app.update();
        fixture.rig.answer(
            root,
            vec![tool("hold", WAIT, json!({"agent":reading.to.0}))],
        );
        fixture.rig.app.update();
        let world = fixture.rig.world();
        let wait = world
            .query_filtered::<Entity, With<Awaits>>()
            .single(world)
            .unwrap();

        // Place the report on either side of the runtime's delivery pass, then
        // let Rig accept all inputs together with the wait still open.
        fixture.card(2);
        fixture.send(fixture.request(3));
        let world = fixture.rig.world();
        if !report_first {
            world.run_schedule(PreUpdate);
        }
        let author = Author::agent(reading.to, Some(reading.id));
        world.spawn((
            Incoming::new("Alder 471", DeliveryMode::Steer).with_author(author),
            ForAgent(root),
            Report,
        ));
        if report_first {
            world.run_schedule(PreUpdate);
        }
        assert!(world.get::<Awaits>(wait).is_some());
        fixture.rig.pass();
        assert!(fixture.rig.world().get::<Awaits>(wait).is_none());
        fixture.rig.app.update();
        assert_eq!(fixture.inputs(), [1, 3]);
        let world = fixture.rig.app.world();
        assert_eq!(world.get::<Awaiting>(root).unwrap().0, [outstanding]);
        let history = world.get::<Conversation>(root).unwrap();
        let results: Vec<_> = history
            .messages()
            .iter()
            .filter_map(|entry| match &**entry {
                Message::User { content } => Some(content),
                _ => None,
            })
            .flatten()
            .filter_map(UserContent::as_tool_result)
            .collect();
        assert_eq!(results.len(), 1);
        let result = results[0].content[0].as_text().unwrap();
        let winner = if report_first {
            "sent you a message"
        } else {
            "new user message"
        };
        assert!(result.contains(winner), "{result}");
        assert_eq!(
            history
                .entries()
                .filter_map(|entry| entry.author?.request.as_ref())
                .filter(|request| request.0 == "read")
                .count(),
            1
        );
        fixture.reply("Alder checked");
        assert_eq!(fixture.inputs(), [2]);
        fixture.reply("Selection handled");
        fixture.assert_replies(&["Alder checked", "Selection handled"]);
    }
}

#[tokio::test(start_paused = true)]
async fn chat_joins_starting_and_active_chat_until_the_turn_enters_summary() {
    let mut fixture = Fixture::new().await;
    fixture.send(fixture.request(1));
    fixture.send(fixture.request(2));
    fixture.rig.app.update();
    assert_eq!(fixture.inputs(), [1, 2]);
    let turn = fixture.turn();
    fixture.send(fixture.request(3));
    fixture.rig.app.update();
    fixture
        .rig
        .answer(fixture.rig.root, vec![AssistantContent::text("Draft")]);
    fixture.rig.app.update();
    assert_eq!(fixture.turn(), turn);
    assert_eq!(fixture.inputs(), [1, 2, 3]);
    fixture.rig.world().entity_mut(turn).insert(ToolFreeSummary);
    fixture.send(fixture.request(4));
    fixture.rig.app.update();
    fixture.finish();
    assert_eq!(fixture.inputs(), [4]);
}

#[tokio::test(start_paused = true)]
async fn queued_manual_retry_reserves_the_next_start_but_allows_live_steering() {
    let mut fixture = Fixture::new().await;
    fixture.send(fixture.request(1));
    fixture.rig.app.update();
    let active = fixture.turn();
    let retry = UserMessageSource {
        bot: fixture.bot,
        message_id: 2,
    };
    fixture
        .commands
        .send(RuntimeCommand::Recover(retry))
        .unwrap();
    fixture.rig.app.update();
    fixture.send(fixture.request(3));
    fixture.rig.app.update();
    fixture
        .rig
        .answer(fixture.rig.root, vec![AssistantContent::text("Draft")]);
    fixture.rig.app.update();
    assert_eq!(fixture.turn(), active);
    assert_eq!(fixture.inputs(), [1, 3]);
    let queue = &fixture.rig.app.world().resource::<Conversations>().deferred;
    assert!(
        matches!(queue.front(), Some(RuntimeCommand::Recover(source)) if source.message_id == 2)
    );
    assert_eq!(queue.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn live_steering_keeps_the_pending_card_note_across_a_queued_manual_retry() {
    let mut fixture = Fixture::new().await;
    fixture.send(fixture.request(1));
    fixture.rig.app.update();
    let active = fixture.turn();
    fixture.card(2);
    fixture
        .commands
        .send(RuntimeCommand::Recover(UserMessageSource {
            bot: fixture.bot,
            message_id: 3,
        }))
        .unwrap();
    fixture.rig.app.update();
    fixture.send(fixture.request(4));
    fixture.rig.app.update();
    fixture
        .rig
        .answer(fixture.rig.root, vec![AssistantContent::text("Draft")]);
    fixture.rig.app.update();
    assert_eq!(fixture.turn(), active);
    assert_eq!(fixture.inputs(), [1, 4]);
    fixture.assert_pending_card_note();
    let queue = &fixture.rig.app.world().resource::<Conversations>().deferred;
    assert!(
        matches!(&queue[0], RuntimeCommand::Message(request) if request.card_response.is_some())
    );
    assert!(matches!(&queue[1], RuntimeCommand::Recover(source) if source.message_id == 3));
}

#[tokio::test(start_paused = true)]
async fn starting_and_active_chat_overtake_a_card_with_a_plugin_note() {
    for active in [false, true] {
        let mut fixture = Fixture::new().await;
        fixture.send(fixture.request(1));
        if active {
            fixture.rig.app.update();
        }
        fixture.card(2);
        fixture.send(fixture.request(3));
        fixture.rig.app.update();
        if active {
            fixture
                .rig
                .answer(fixture.rig.root, vec![AssistantContent::text("Draft")]);
            fixture.rig.app.update();
        }
        assert_eq!(fixture.inputs(), [1, 3]);
        fixture.assert_pending_card_note();
        fixture.finish();
        assert_eq!(fixture.inputs(), [2]);
    }
}

#[tokio::test(start_paused = true)]
async fn chat_waits_for_report_only_and_continuation_turns() {
    let mut fixture = Fixture::new().await;
    let root = fixture.rig.root;
    fixture.rig.world().spawn((
        Incoming::new("Swatch inspected", DeliveryMode::Steer)
            .with_author(Author::plugin("report")),
        ForAgent(root),
    ));
    fixture.send(fixture.request(1));
    fixture.rig.app.update();
    assert!(
        fixture
            .rig
            .app
            .world()
            .get::<TurnDelivery>(fixture.turn())
            .is_none()
    );
    fixture.finish();
    assert_eq!(fixture.inputs(), [1]);
    let mut continuation = fixture.request(2);
    continuation.continuation = Some(Box::new(Continuation {
        messages: vec![2],
        completed_effects: vec![],
    }));
    fixture.send(continuation);
    fixture.finish();
    assert_eq!(fixture.inputs(), [2]);
    fixture.send(fixture.request(3));
    fixture.rig.app.update();
    fixture.finish();
    assert_eq!(fixture.inputs(), [3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deletion_drops_the_reserved_turn_and_held_input_before_the_next_frame() {
    let mut fixture = Fixture::new().await;
    let (writer, commands) = conversation_writer::channel();
    let worker = tokio::spawn(conversation_writer::run(
        fixture.store.clone(),
        Arc::new(fixture.commands.clone()),
        NoPlanning,
        commands,
        Recall::start(&Handle::current(), None, fixture.store.clone()),
        Default::default(),
    ));
    crate::agent::tool_observability::add(&mut fixture.rig.app);
    fixture.rig.app.insert_resource(Writer(writer.clone()));
    fixture.card(1);
    let (tx, rx) = mpsc::channel(1);
    let mut queued = fixture.request(2);
    queued.stream = Some(ReplySink::new(tx));
    fixture.send(queued);
    fixture.rig.app.update();
    assert!(!rx.is_closed());
    let (reply, deleted) = tokio::sync::oneshot::channel();
    fixture
        .commands
        .send(RuntimeCommand::DeleteBot {
            bot: fixture.bot,
            reply,
        })
        .unwrap();
    fixture.rig.app.update();
    assert!(deleted.await.unwrap().unwrap());
    assert!(rx.is_closed());
    assert!(
        fixture
            .rig
            .app
            .world()
            .get_entity(fixture.rig.root)
            .is_err()
    );
    fixture
        .commands
        .send(RuntimeCommand::ReplyCommitted {
            bot: fixture.bot,
            source: None,
            duties: Some(Some("Late reply".into())),
        })
        .unwrap();
    fixture.rig.app.update();
    assert!(
        fixture
            .store
            .conversation(fixture.bot)
            .await
            .unwrap()
            .is_none()
    );
    writer.drain();
    worker.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn shutdown_releases_held_streams_and_discards_late_commands() {
    let mut fixture = Fixture::new().await;
    fixture.card(1);
    let (tx, mut rx) = mpsc::channel(1);
    let mut queued = fixture.request(2);
    queued.stream = Some(ReplySink::new(tx));
    fixture.send(queued);
    fixture.rig.app.update();
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    let shutdown = fixture.store.shutdown().clone();
    shutdown.request();
    deliver_during_shutdown(fixture.rig.world(), &shutdown);
    assert!(rx.is_closed());
    assert!(
        fixture
            .rig
            .app
            .world()
            .get_entity(fixture.rig.root)
            .is_err()
    );
    let (tx, rx) = mpsc::channel(1);
    let mut late = fixture.request(3);
    late.stream = Some(ReplySink::new(tx));
    fixture.send(late);
    deliver_during_shutdown(fixture.rig.world(), &shutdown);
    assert!(rx.is_closed());
}

#[tokio::test(start_paused = true)]
async fn scheduling_race_queued_chat_and_card_resolve_each_switch_with_a_deferred_report() {
    use crate::agent::conversation::scheduler;
    use crate::agent::recovery::{DeliveredReports, ResolvedDelegations};
    use metheus_daemon_core::store::work::{DelegationId, Report, ReportCoverage, SubagentId};

    let mut fixture = Fixture::new().await;
    let root = fixture.rig.root;
    let (writer, writes) = conversation_writer::channel();
    fixture.rig.app.insert_resource(Writer(writer));
    scheduler::install_reports(&mut fixture.rig.app);
    fixture.card(1);
    fixture.card(2);
    fixture.rig.app.update();
    let coverage = ReportCoverage {
        named: Report {
            agent: SubagentId(Uuid::new_v4()),
            request: DelegationId(Uuid::new_v4()),
        },
        additional: vec![],
    };
    let report = fixture
        .rig
        .world()
        .spawn((
            ForAgent(root),
            Incoming::new("Alder 471", DeliveryMode::Steer)
                .with_author(Author::agent("reader", Some(RequestId("read".into())))),
            ResolvedDelegations {
                coverage: coverage.clone(),
                outcome: Ok(()),
            },
        ))
        .id();
    scheduler::defer_report(fixture.rig.world(), root, report);
    fixture.send(fixture.request(3));
    fixture.rig.app.update();
    fixture.configure("gpt-4.1-mini").await;
    fixture.rig.app.update();
    assert_eq!(fixture.model(), "openai/gpt-4o");
    assert_eq!(fixture.inputs(), [1]);
    assert!(fixture.rig.world().get::<Incoming>(report).is_none());

    fixture
        .rig
        .answer(root, vec![AssistantContent::text("First selection")]);
    fixture.rig.app.update();
    // Inspect the actual delivery mode after the scheduler grants chat the root,
    // before Rig consumes the reinserted Incoming in the next AgentPass.
    fixture.rig.world().run_schedule(PreUpdate);
    assert_eq!(
        fixture.rig.world().get::<Incoming>(report).unwrap().mode,
        DeliveryMode::Inform
    );
    fixture.rig.app.update();
    assert_eq!(fixture.inputs(), [3]);
    assert_eq!(fixture.model(), "openai/gpt-4.1-mini");
    let chat = fixture.turn();
    assert_eq!(
        fixture.rig.world().get::<DeliveredReports>(chat).unwrap().0,
        [coverage]
    );
    fixture.configure("gpt-4.1").await;
    fixture.rig.app.update();
    assert_eq!(fixture.model(), "openai/gpt-4.1-mini");
    fixture.reply("Alder result received");
    assert_eq!(fixture.inputs(), [2]);
    assert_eq!(fixture.model(), "openai/gpt-4.1");
    fixture.reply("Second selection");
    fixture.assert_replies(&[
        "First selection",
        "Alder result received",
        "Second selection",
    ]);
    assert!(
        writes.is_empty(),
        "a report delivered in chat must not also call consumed_report"
    );
}

#[tokio::test(start_paused = true)]
async fn only_the_turn_acquiring_the_root_picks_up_a_model_switch() {
    let mut fixture = Fixture::new().await;
    fixture.card(1);
    fixture.card(2);
    fixture.rig.app.update();
    fixture.configure("gpt-4.1-mini").await;
    fixture.rig.app.update();
    assert_eq!(fixture.model(), "openai/gpt-4o");
    fixture.finish();
    assert_eq!(fixture.model(), "openai/gpt-4.1-mini");
    fixture.send(fixture.request(3));
    fixture.rig.app.update();
    fixture.configure("gpt-4.1").await;
    fixture.finish();
    assert_eq!(fixture.inputs(), [3]);
    assert_eq!(fixture.model(), "openai/gpt-4.1");
    fixture.configure("gpt-4o").await;
    fixture.send(fixture.request(4));
    fixture.rig.app.update();
    assert_eq!(fixture.model(), "openai/gpt-4.1");
}

#[tokio::test(start_paused = true)]
async fn same_frame_cards_get_independent_turns_and_resolve_the_model_at_each_start() {
    let mut fixture = Fixture::new().await;
    fixture.card(1);
    fixture.card(2);
    fixture.rig.app.update();
    assert_eq!(fixture.inputs(), [1]);
    let first = fixture.turn();
    fixture.configure("gpt-4.1-mini").await;
    fixture.rig.app.update();
    assert_eq!(fixture.model(), "openai/gpt-4o");
    fixture.finish();
    assert_ne!(fixture.turn(), first);
    assert_eq!(fixture.inputs(), [2]);
    assert_eq!(fixture.model(), "openai/gpt-4.1-mini");
}

#[tokio::test(start_paused = true)]
async fn chat_waits_for_the_running_card_then_starts_before_other_pending_cards() {
    let mut fixture = Fixture::new().await;
    fixture.card(1);
    fixture.card(2);
    fixture.rig.app.update();
    let first = fixture.turn();
    fixture.send(fixture.request(3));
    fixture.card(4);
    fixture.rig.app.update();
    assert_eq!(fixture.inputs(), [1]);
    fixture.finish();
    assert_ne!(fixture.turn(), first);
    assert_eq!(fixture.inputs(), [3]);
    fixture.assert_pending_card_note();
    fixture.finish();
    assert_eq!(fixture.inputs(), [2]);
    fixture.finish();
    assert_eq!(fixture.inputs(), [4]);
}

#[tokio::test(start_paused = true)]
async fn same_frame_tool_completion_waits_for_incoming_steer_before_next_model_call() {
    use rig_core::message::ToolName;
    use rig_ecs::tools::ToolRequest;

    let mut fixture = Fixture::new().await;
    let root = fixture.rig.root;

    // Start the turn and invoke the held fixture_write tool.
    fixture.send(fixture.request(1));
    fixture.rig.app.update();
    assert_eq!(fixture.inputs(), [1]);
    fixture.rig.answer(
        root,
        vec![AssistantContent::tool_call(
            "save",
            ToolName::new("fixture_write").unwrap(),
            json!({}),
        )],
    );
    fixture.rig.app.update();
    let call = {
        let world = fixture.rig.world();
        world
            .query_filtered::<Entity, With<ToolRequest>>()
            .single(world)
            .expect("one open fixture_write call")
    };

    // Release the tool AND admit a steering chat message before the next single
    // frame so PreUpdate spawns msg 2 (Without<Started>) in the same frame that
    // Stage::Arrive receives the completed tool Outcome.
    fixture.rig.release(call, "saved");
    fixture.send(fixture.request(2));
    fixture.rig.app.update();

    // The follow-up model call must already contain msg 2 without needing a
    // second carry-on model call.
    assert_eq!(fixture.inputs(), [1, 2]);
    fixture.reply("Archived and noted.");
    fixture.rig.app.update();
    assert!(fixture.rig.world().get::<ActiveTurn>(root).is_none());
}

#[tokio::test(start_paused = true)]
async fn same_frame_model_reply_waits_for_incoming_steer_before_carry_on() {
    let mut fixture = Fixture::new().await;
    let root = fixture.rig.root;

    // Start the turn with msg 1 and let msg 2 become Started in the root inbox.
    fixture.send(fixture.request(1));
    fixture.rig.app.update();
    fixture.send(fixture.request(2));
    fixture.rig.app.update();
    assert_eq!(fixture.inputs(), [1]);

    // Queue msg 3 and msg 4 in the same frame that the first model call returns
    // plain text. Carry-on must wait for PreUpdate + Stage::Start so the next
    // model request delivers [2, 3, 4] together instead of splitting [2] alone.
    fixture.send(fixture.request(3));
    fixture.send(fixture.request(4));
    fixture
        .rig
        .answer(root, vec![AssistantContent::text("Let me check.")]);
    fixture.rig.app.update();

    assert_eq!(fixture.inputs(), [1, 2, 3, 4]);
    fixture.reply("Saved.");
    fixture.rig.app.update();
    assert!(fixture.rig.world().get::<ActiveTurn>(root).is_none());
}
