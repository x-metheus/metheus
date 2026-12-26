use super::*;
use rig_core::completion::{CompletionResponse, Usage};
use rig_core::message::Origin;
use tokio::time::{Instant, advance};

fn completion(content: Vec<AssistantContent>) -> Outcome {
    Outcome(Ok(Answered::Completion(Arc::new(CompletionResponse::new(
        content,
        Usage::default(),
        Origin::new("test.api", "openai", "gpt-4o"),
        serde_json::Value::Null,
    )))))
}

#[tokio::test(start_paused = true)]
async fn continuous_chat_is_delivered_at_three_seconds_even_after_a_memory_hold() {
    let mut fixture = Fixture::thinking().await;
    fixture.chat(2);
    fixture.tick(800).await;
    assert_eq!(fixture.inputs(), [1]);
    fixture.rig.dispatch();
    for id in 3..=5 {
        fixture.chat(id);
        fixture.tick(700).await;
    }
    fixture.tick(99).await;
    assert_eq!(fixture.inputs(), [1]);
    fixture.tick(1).await;
    assert_eq!(fixture.inputs(), [1, 2, 3, 4, 5]);
}

#[tokio::test(start_paused = true)]
async fn a_message_accepted_while_held_needs_no_further_chat_to_trigger_replacement() {
    let mut fixture = Fixture::thinking().await;
    fixture.chat(2);
    fixture.tick(1200).await;
    assert_eq!(fixture.inputs(), [1]);
    fixture.rig.dispatch();
    fixture.rig.app.update();
    assert_eq!(fixture.inputs(), [1, 2]);
}

#[tokio::test(start_paused = true)]
async fn only_an_accepted_assistant_step_restores_the_two_replacements() {
    let mut fixture = Fixture::thinking().await;
    fixture.rig.dispatch();
    fixture.chat(2);
    fixture.tick(1000).await;
    assert_eq!(fixture.inputs(), [1, 2]);
    // Exercise Rig's own retry path, with just the transport backoff shortened.
    use rig_core::error::{ErrorKind, ErrorReport};
    use rig_ecs::retry::Verdict;
    fixture.rig.app.add_systems(
        AgentPass,
        (|mut retries: Query<&mut RetryVerdict>| {
            for mut retry in &mut retries {
                assert!(matches!(retry.0, Verdict::Retry(_)));
                retry.0 = Verdict::Retry(Duration::ZERO);
            }
        })
        .in_set(ReviewSystems::Edit),
    );
    let first = fixture.rig.dispatch();
    let failure = ErrorReport::new(ErrorKind::Provider, "fixture failure").with_retryable(true);
    fixture
        .rig
        .world()
        .entity_mut(first)
        .insert(Outcome(Err(failure)));
    fixture.rig.app.update();
    fixture.rig.app.update();
    fixture.rig.dispatch();
    fixture.chat(3);
    fixture.tick(1000).await;
    assert_eq!(fixture.inputs(), [1, 2, 3]);
    let active = fixture.rig.dispatch();
    fixture.chat(4);
    fixture.tick(5000).await;
    assert_eq!(fixture.inputs(), [1, 2, 3]);
    fixture
        .rig
        .world()
        .entity_mut(active)
        .insert(completion(vec![AssistantContent::text("First draft")]));
    fixture.rig.app.update();
    assert_eq!(fixture.inputs(), [1, 2, 3, 4]);
    fixture.rig.dispatch();
    fixture.chat(5);
    fixture.tick(1000).await;
    assert_eq!(fixture.inputs(), [1, 2, 3, 4, 5]);
}

#[tokio::test(start_paused = true)]
async fn losing_eligibility_while_the_timer_runs_keeps_the_original_request() {
    let directory = tempfile::tempdir().unwrap();
    let home = metheus_daemon_instance::DaemonHome::at(directory.path())
        .unwrap()
        .lock()
        .unwrap();
    for guard in [
        "backoff",
        "reply",
        "refusal",
        "repairs",
        "staged",
        "card",
        "continuation",
        "summary",
        "report",
        "effect",
        "withdrawn",
        "shutdown",
        "side_call",
        "not_root",
        "scheduled",
    ] {
        let mut fixture = Fixture::thinking().await;
        let call = fixture.rig.dispatch();
        fixture.chat(2);
        let turn = fixture.turn();
        let root = fixture.rig.root;
        let world = fixture.rig.world();
        assert!(world.get::<WakeAt>(call).is_some(), "{guard}");
        match guard {
            "backoff" => {
                world.spawn((
                    HoldOf(call),
                    rig_ecs::turn::Backoff::after(1, Duration::from_secs(60)),
                ));
            }
            "reply" => {
                world.get_mut::<Turn>(turn).unwrap().reply = Some(EffectId::from_raw(123));
            }
            "refusal" => {
                world.entity_mut(turn).insert(ContextRefusal::AfterTools);
            }
            "repairs" => {
                world.entity_mut(turn).insert(Repairing);
            }
            "staged" => {
                let index = world.get::<Turn>(turn).unwrap().index;
                let mut staged = StagedReply::new(index);
                fixture
                    .store
                    .recover_library_deletions(&home)
                    .await
                    .unwrap();
                let workspace = tempfile::tempdir().unwrap();
                std::fs::write(workspace.path().join("a.txt"), b"draft").unwrap();
                let workspace_path = workspace.path().canonicalize().unwrap();
                let dir = metheus_private_fs::open_absolute_dir(&workspace_path).unwrap();
                let file = fixture
                    .store
                    .knowledge_index(fixture.bot)
                    .stage_workspace_file(dir, "a.txt".into())
                    .await
                    .unwrap();
                staged.for_turn_mut(index).attachments.push(file);
                world.entity_mut(root).insert(staged);
            }
            "card" => {
                world.entity_mut(turn).insert(CardResponseInput);
            }
            "continuation" => {
                world.entity_mut(turn).insert(ContinueWork(Continuation {
                    messages: vec![1],
                    completed_effects: vec![],
                }));
            }
            "summary" => {
                world.entity_mut(turn).insert(ToolFreeSummary);
            }
            "report" => {
                world.entity_mut(turn).remove::<TurnDelivery>();
            }
            "effect" => {
                world
                    .get_mut::<ReplyTurn>(turn)
                    .unwrap()
                    .begin_model_step(EffectId::from_raw(123), 0);
            }
            "shutdown" => {
                let shutdown = fixture.store.shutdown().clone();
                shutdown.request();
                world.insert_resource(ShutdownState(shutdown));
            }
            "side_call" => {
                world.entity_mut(call).remove::<TurnCall>();
            }
            "scheduled" => {
                use crate::agent::execution_permissions::RunScope;
                use metheus_daemon_core::execution_scope::{ExecutionScope, PermissionMode};
                world.entity_mut(call).insert(RunScope(ExecutionScope {
                    task: Uuid::new_v4(),
                    run: Uuid::new_v4(),
                    mode: PermissionMode::Normal,
                    request: None,
                    reporting_mode: Default::default(),
                    precheck_failure: false,
                }));
            }
            "not_root" => {
                world.entity_mut(root).remove::<BotAgent>();
            }
            "withdrawn" => {
                let input = world
                    .query_filtered::<Entity, (
                        With<Incoming>,
                        With<UserMessageOrigin>,
                        Without<DeliveredIn>,
                    )>()
                    .single(world)
                    .unwrap();
                world.despawn(input);
            }
            _ => unreachable!(),
        }
        fixture.tick(1000).await;
        let world = fixture.rig.world();
        assert!(world.get::<SupersededBy>(call).is_none(), "{guard}");
        assert!(world.get::<WakeAt>(call).is_none(), "{guard}");
        assert!(world.get::<Started>(call).is_some(), "{guard}");
    }
}

#[tokio::test(start_paused = true)]
async fn settlement_or_a_terminal_outcome_in_the_expiry_pass_wins_over_resend() {
    for terminal in ["outcome", "settled", "turn_outcome", "superseded"] {
        let mut fixture = Fixture::thinking().await;
        let call = fixture.rig.dispatch();
        fixture.chat(2);
        let turn = fixture.turn();
        // Apply after Commit has run so that we test the expiry decision
        // against a still-present call, before Rig processes the result.
        fixture.rig.app.add_systems(
            AgentPass,
            (move |mut commands: Commands| match terminal {
                "outcome" => {
                    commands.entity(call).insert(Outcome::refused("stopped"));
                }
                "settled" => {
                    commands.entity(call).insert(Settled);
                }
                "turn_outcome" => {
                    commands
                        .entity(turn)
                        .insert(TurnOutcome::Failed("stopped".into()));
                }
                "superseded" => {
                    let successor = commands.spawn_empty().id();
                    commands.entity(call).insert(SupersededBy(successor));
                }
                _ => unreachable!(),
            })
            .in_set(rig_ecs::stage::Stage::Start),
        );
        advance(Duration::from_secs(1)).await;
        // The kernel skips Start on quiet passes. A non-chat input wakes it.
        fixture.rig.steer(fixture.rig.root, "coordination");
        fixture.rig.pass();
        let world = fixture.rig.world();
        assert!(world.get::<WakeAt>(call).is_none(), "{terminal}");
        assert_eq!(
            world.query::<&TurnCall>().iter(world).count(),
            1,
            "{terminal}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn settlement_tool_completion_and_deletion_leave_no_call_alarm() {
    let mut fixture = Fixture::thinking().await;
    let root = fixture.rig.root;
    let first = fixture.rig.dispatch();
    fixture.chat(2);
    let world = fixture.rig.world();
    assert!(world.get::<WakeAt>(first).is_some());
    world
        .entity_mut(first)
        .insert(completion(vec![tool("check", "fixture_write", json!({}))]));
    fixture.rig.app.update();
    let world = fixture.rig.world();
    assert!(world.get::<WakeAt>(first).is_none());
    let write = world
        .query_filtered::<Entity, With<ToolRequest>>()
        .single(world)
        .unwrap();
    // Rig settles the obsolete write as skipped because chat already arrived.
    assert!(world.get::<Settled>(write).is_some());
    assert_eq!(fixture.inputs(), [1, 2]);
    let second = fixture.rig.dispatch();
    fixture.chat(3);
    let world = fixture.rig.world();
    assert!(world.get::<WakeAt>(second).is_some());
    world.despawn(root);
    fixture.tick(3000).await;
    let world = fixture.rig.world();
    assert!(world.get_entity(second).is_err());
    assert!(world.query::<&WakeAt>().iter(world).next().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_late_answer_cannot_commit_text_or_launch_tools_and_the_old_deadline_is_inert() {
    let mut fixture = Fixture::thinking().await;
    fixture
        .rig
        .app
        .add_observer(|old: On<Add<SupersededBy>>, mut commands: Commands| {
            commands.entity(old.entity).insert(completion(vec![
                AssistantContent::text("Obsolete"),
                tool("obsolete", "fixture_write", json!({})),
            ]));
        });
    let first = fixture.rig.dispatch();
    fixture.chat(2);
    fixture.tick(800).await;
    rig_harness::successor::resend(first).apply(fixture.rig.world());
    fixture.rig.app.update();
    let active = fixture.rig.dispatch();
    fixture.chat(3);
    fixture.tick(200).await;
    assert_eq!(fixture.inputs(), [1, 2]);
    let world = fixture.rig.world();
    assert_eq!(world.query::<&ToolRequest>().iter(world).count(), 0);
    world
        .entity_mut(active)
        .insert(completion(vec![AssistantContent::text("Current")]));
    fixture.rig.app.update();
    fixture.finish();
    fixture.assert_replies(&["Current", "Done"]);
}

impl Fixture {
    async fn thinking() -> Self {
        let mut fixture = Self::new().await;
        // The scheduler fixture has no writer worker. Track the live effect as
        // on_model_request does, without trying to persist synthetic work IDs.
        fixture.rig.app.add_observer(on_turn).add_observer(
            |built: On<Add<ModelRequest>>,
             calls: Query<(&CallOf, &Effect), With<TurnCall>>,
             mut turns: Query<&mut ReplyTurn>| {
                let (&CallOf(turn), effect) = calls.get(built.entity).unwrap();
                turns
                    .get_mut(turn)
                    .unwrap()
                    .begin_model_step(effect.id(), 0);
            },
        );
        crate::agent::conversation::replacement::install(&mut fixture.rig.app);
        fixture.chat(1);
        fixture
    }

    fn chat(&mut self, id: i64) {
        self.send(self.request(id));
        self.rig.app.update();
    }

    async fn tick(&mut self, millis: u64) {
        advance(Duration::from_millis(millis)).await;
        self.rig.app.update();
    }
}

#[tokio::test(start_paused = true)]
async fn a_quiet_second_rebuilds_once_on_the_pinned_connection() {
    let mut fixture = Fixture::thinking().await;
    fixture.rig.dispatch();
    fixture.configure("gpt-4.1-mini").await;
    fixture.chat(2);
    fixture.tick(750).await;
    fixture.chat(3);
    let last = Instant::now();
    fixture.tick(999).await;
    assert_eq!(fixture.inputs(), [1]);
    fixture.tick(1).await;
    assert_eq!(fixture.inputs(), [1, 2, 3]);
    assert!(last.elapsed() <= Duration::from_millis(1250));
    let next = fixture.rig.dispatch();
    let request = fixture.rig.world().get::<ModelRequest>(next).unwrap();
    assert_eq!(
        request.connection.as_ref().unwrap().spec.reference(),
        "openai/gpt-4o"
    );
}
