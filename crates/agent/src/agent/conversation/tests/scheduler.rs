//! Exercise the runtime port against Rig's real Inbox and a held model call.
use super::*;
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
                settled: Vec::new(),
            })
            .add_observer(on_delivery)
            .add_systems(PreUpdate, deliver);
        let fixture = Self {
            rig,
            commands,
            store,
            bot,
            _home: home,
        };
        fixture.configure("gpt-4o").await;
        fixture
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
        self.rig
            .answer(self.rig.root, vec![AssistantContent::text("Done")]);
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
