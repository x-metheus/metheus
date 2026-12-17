//! Run one real Rig pass at a time at the races where `App::update` would drain several.
use super::*;
use crate::agent::redirect;
use rig_basics::subagents::{
    Awaiting, Awaits, Lifecycle, Report, Request, SubagentsPlugin, Subtask, WAIT,
};
use rig_core::catalog::ModelSpec;
use rig_core::completion::{CompletionResponse, Usage};
use rig_core::message::Origin;
use rig_core::providers::registry::ProviderId;
use rig_core::serve::ErasedHandler;
use rig_ecs::effects::Handler;
use rig_ecs::prelude::AgentPlugin;
use rig_ecs::spawn::{self, Origin as SpawnOrigin};
use serde_json::Value;

pub struct Frames {
    pub app: App,
    pub root: Entity,
}

#[derive(Component)]
struct ModelBarrier(Entity);

impl Frames {
    pub fn new() -> Self {
        let mut app = App::new();
        app.add_plugins(AgentPlugin).add_observer(
            |built: On<Add<ModelRequest>>, mut commands: Commands| {
                let hold = commands.spawn(HoldOf(built.entity)).id();
                commands.entity(built.entity).insert(ModelBarrier(hold));
            },
        );
        app.init_resource::<ConversationTools>()
            .add_open_tool(
                "fixture_write",
                "Write the label",
                ToolOptions::default(),
                |called: On<ToolCalled<Value>>, mut commands: Commands| {
                    commands.entity(called.call).insert(OpenWrite);
                },
            )
            .add_observer(redirect_input);
        rig_harness::load::<SubagentsPlugin>(&mut app, "rig-basics", "");
        redirect::install(&mut app);
        let (model, _) = model::ScriptedModel::new();
        let connection = Connection {
            spec: ModelSpec::new(ProviderId::catalog("openai").unwrap(), "test-reviewer")
                .with_tools(true)
                .into(),
            handler: Handler(ErasedHandler::new(model)),
        };
        let root = spawn_root(app.world_mut(), (connection, BotAgent(Uuid::new_v4()))).id();
        app.finish();
        app.cleanup();
        app.update();
        Self { app, root }
    }

    pub fn world(&mut self) -> &mut World {
        self.app.world_mut()
    }

    pub fn steer(&mut self, agent: Entity, text: &str) -> Entity {
        self.world()
            .spawn((
                Incoming::new(text, DeliveryMode::Steer).literal(),
                ForAgent(agent),
            ))
            .id()
    }

    pub fn start(&mut self, agent: Entity, text: &str) {
        self.steer(agent, text);
        self.app.update();
    }

    /// Release the preparation barrier and stand in for the async transport.
    pub fn dispatch(&mut self) -> Entity {
        let world = self.world();
        let (call, hold) = world
            .query_filtered::<(Entity, &ModelBarrier), Without<SupersededBy>>()
            .single(world)
            .map(|(call, barrier)| (call, barrier.0))
            .unwrap();
        world.despawn(hold);
        world
            .entity_mut(call)
            .remove::<ModelBarrier>()
            .insert(Started {
                at: std::time::SystemTime::now(),
            });
        call
    }

    /// Stage the outcome as if it had just arrived, without racing an async executor.
    pub fn answer(&mut self, agent: Entity, content: Vec<AssistantContent>) {
        let world = self.world();
        let (call, hold) = world
            .query::<(Entity, &ForAgent, &ModelBarrier)>()
            .iter(world)
            .find_map(|(call, target, hold)| (target.0 == agent).then_some((call, hold.0)))
            .expect("model request held for this agent");
        let response = CompletionResponse::new(
            content,
            Usage::default(),
            Origin::new("test.api", "openai", "test-reviewer"),
            Value::Null,
        );
        world.despawn(hold);
        world
            .entity_mut(call)
            .remove::<ModelBarrier>()
            .insert(Outcome(Ok(Answered::Completion(Arc::new(response)))));
    }

    pub fn child(&mut self) -> Entity {
        self.child_of(self.root)
    }

    fn child_of(&mut self, root: Entity) -> Entity {
        let world = self.world();
        let connection = world.get::<Connection>(root).unwrap().clone();
        let child = spawn::spawn(world, SpawnOrigin::ChildOf(root), AgentSpec::default()).unwrap();
        world.entity_mut(child).insert((
            connection,
            Subtask,
            Lifecycle::Working,
            AgentTitle("Label writer".into()),
        ));
        child
    }

    fn chat(&mut self, text: &str) -> Entity {
        let root = self.root;
        let bot = self.world().get::<BotAgent>(root).unwrap().0;
        let input = self.steer(root, text);
        self.world()
            .entity_mut(input)
            .insert(UserMessageOrigin(UserMessageSource { bot, message_id: 2 }));
        input
    }

    fn wait_for(&mut self, agent: Entity, targets: &[Entity]) {
        let calls = targets
            .iter()
            .enumerate()
            .map(|(i, &target)| {
                let id = self.app.world().get::<AgentId>(target).unwrap();
                tool(&format!("wait-{i}"), WAIT, json!({"agent": id.0}))
            })
            .collect();
        self.answer(agent, calls);
    }

    // A single pass accepts the input. The next update drains runnable work
    // without advancing paused time, so either debounce would fail this check.
    fn expect_immediate_resume(&mut self, waiter: Entity, input: Entity, calls: &[Entity]) {
        let accepted = tokio::time::Instant::now();
        self.pass();
        assert!(self.world().get::<Started>(input).is_some());
        for &call in calls {
            assert!(self.world().get::<Awaits>(call).is_none());
        }
        assert!(accepted.elapsed() <= Duration::from_millis(250));
        let detached = tokio::time::Instant::now();
        self.app.update();
        let world = self.world();
        assert!(
            world
                .query_filtered::<&ForAgent, With<ModelBarrier>>()
                .iter(world)
                .any(|agent| agent.0 == waiter)
        );
        assert!(detached.elapsed() <= Duration::from_millis(250));
    }

    fn wait_results(&self, agent: Entity) -> Vec<&str> {
        let history = self.app.world().get::<Conversation>(agent).unwrap();
        history
            .messages()
            .iter()
            .filter_map(|entry| match &**entry {
                Message::User { content } => Some(content),
                _ => None,
            })
            .flatten()
            .filter_map(UserContent::as_tool_result)
            .filter(|result| result.name.as_str() == WAIT)
            .map(|result| result.content[0].as_text().unwrap())
            .collect()
    }

    pub fn conflicting_writes(&mut self, child: Entity) -> [Entity; 2] {
        self.start(child, "Write both labels.");
        self.answer(
            child,
            ["first", "second"]
                .into_iter()
                .map(|id| tool(id, "fixture_write", json!({})))
                .collect(),
        );
        self.app.update();
        let world = self.world();
        let first = world
            .query_filtered::<Entity, With<OpenWrite>>()
            .single(world)
            .expect("one open write");
        let second = world
            .query_filtered::<Entity, With<Waiting>>()
            .single(world)
            .expect("one waiting write");
        [first, second]
    }

    pub fn release(&mut self, call: Entity, result: &str) {
        self.world()
            .entity_mut(call)
            .take::<OpenWrite>()
            .expect("write is running");
        self.world()
            .entity_mut(call)
            .insert(Outcome::from(ToolResult::success(result.into())));
    }

    /// Dispatch the real redirect tool, then stop before the child can accept its Correction.
    pub fn correction(&mut self, child: Entity, text: &str) -> Entity {
        let id = self.world().get::<AgentId>(child).unwrap().0.clone();
        self.start(self.root, text);
        self.answer(
            self.root,
            vec![tool(
                "change",
                redirect::REDIRECT_WORK,
                json!({
                    "agent": id, "text": text, "evidence": text
                }),
            )],
        );
        self.pass();
        let world = self.world();
        world
            .query_filtered::<(Entity, &ForAgent, &Incoming), Without<Started>>()
            .iter(world)
            .find_map(|(entity, target, incoming)| {
                (target.0 == child && incoming.author.kind == AuthorKind::Agent).then_some(entity)
            })
            .expect("redirect_work queued a parent-authored Correction")
    }

    pub fn pass(&mut self) {
        self.world().run_schedule(AgentPass);
    }
}

#[tokio::test(start_paused = true)]
async fn chat_ends_all_open_waits_and_schedules_the_next_step_immediately() {
    let mut rig = Frames::new();
    let root = rig.root;
    let a = rig.child();
    let b = rig.child();
    let nested = rig.child_of(a);
    rig.world()
        .entity_mut(a)
        .insert(Lifecycle::WaitingOn(nested));
    let request = Request {
        id: RequestId("check-b".into()),
        to: rig.world().get::<AgentId>(b).unwrap().clone(),
    };
    rig.world()
        .entity_mut(root)
        .insert(Awaiting(vec![request.clone()]));
    rig.start(root, "Check both labels.");
    rig.wait_for(root, &[a, a, b]);
    rig.app.update();
    let world = rig.world();
    let calls: Vec<_> = world
        .query_filtered::<Entity, With<Awaits>>()
        .iter(world)
        .collect();
    assert_eq!(calls.len(), 3);
    let input = rig.chat("Send an update now.");
    rig.expect_immediate_resume(root, input, &calls);
    let world = rig.world();
    assert_eq!(world.get::<Awaiting>(root).unwrap().0, [request]);
    assert!(
        matches!(world.get::<Lifecycle>(a), Some(Lifecycle::WaitingOn(target)) if *target == nested)
    );
    let results = rig.wait_results(root);
    assert_eq!(results.len(), 3);
    for result in results {
        assert!(result.contains("new user message") && result.contains("background"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_parent_correction_but_not_coordination_detaches_a_nested_wait() {
    let mut rig = Frames::new();
    let child = rig.child();
    let reader = rig.child_of(child);
    rig.start(child, "Check the label.");
    rig.wait_for(child, &[reader]);
    rig.app.update();
    let root = rig.root;
    let world = rig.world();
    let wait = world
        .query_filtered::<Entity, With<Awaits>>()
        .single(world)
        .unwrap();
    let parent = world.get::<AgentId>(root).unwrap().clone();
    world.spawn((
        Incoming::new("Keep checking.", DeliveryMode::Steer)
            .with_author(Author::agent(parent, None)),
        ForAgent(child),
    ));
    rig.app.update();
    assert!(rig.world().get::<Awaits>(wait).is_some());
    let correction = rig.correction(child, "Check the other box instead.");
    rig.expect_immediate_resume(child, correction, &[wait]);
    let results = rig.wait_results(child);
    assert_eq!(results.len(), 1);
    assert!(results[0].contains("parent correction") && results[0].contains("background"));
}

#[tokio::test(start_paused = true)]
async fn pending_input_detaches_a_wait_inserted_after_acceptance_only_once() {
    for nested in [false, true] {
        let mut rig = Frames::new();
        let waiter = if nested { rig.child() } else { rig.root };
        let reader = rig.child_of(waiter);
        rig.start(waiter, "Check the label.");
        rig.wait_for(waiter, &[reader]);
        rig.app.update();
        let world = rig.world();
        let call = world
            .query_filtered::<Entity, With<Awaits>>()
            .single(world)
            .unwrap();
        // Hold back the relationship that Rig's on_wait queues on a started call.
        let pending = world.entity_mut(call).take::<Awaits>().unwrap();
        let input = if nested {
            rig.correction(waiter, "Change the label.")
        } else {
            rig.chat("Any progress?")
        };
        rig.pass();
        let world = rig.world();
        assert!(world.get::<Started>(input).is_some());
        assert!(!world.get::<Decision>(call).unwrap().is_decided());
        world.entity_mut(call).insert(pending);
        world.flush();
        assert!(world.get::<Awaits>(call).is_none());
        rig.app.update();
        assert_eq!(rig.wait_results(waiter).len(), 1);
        rig.wait_for(waiter, &[reader]);
        rig.app.update();
        let world = rig.world();
        assert_eq!(world.query::<&Awaits>().single(world).unwrap().0, reader);
    }
}

#[tokio::test(start_paused = true)]
async fn same_pass_steer_and_report_settle_once_in_acceptance_order() {
    for nested in [false, true] {
        for report_first in [true, false] {
            let mut rig = Frames::new();
            let waiter = if nested { rig.child() } else { rig.root };
            let reader = rig.child_of(waiter);
            let request = Request {
                id: RequestId("label".into()),
                to: rig.world().get::<AgentId>(reader).unwrap().clone(),
            };
            rig.world()
                .entity_mut(waiter)
                .insert(Awaiting(vec![request.clone()]));
            rig.start(waiter, "Read the label.");
            rig.wait_for(waiter, &[reader]);
            rig.app.update();
            let report = |rig: &mut Frames| {
                let author = Author::agent(request.to, Some(request.id));
                rig.world()
                    .spawn((
                        Incoming::new("Label 317", DeliveryMode::Steer).with_author(author),
                        ForAgent(waiter),
                        Report,
                    ))
                    .id()
            };
            let steer = |rig: &mut Frames| {
                if nested {
                    rig.correction(waiter, "Check the other box.")
                } else {
                    rig.chat("Any news?")
                }
            };
            let (report, input) = if report_first {
                let report = report(&mut rig);
                // The redirect tool needs its own pass before acceptance.
                let hold = rig.world().spawn(HoldOf(report)).id();
                let input = steer(&mut rig);
                rig.world().despawn(hold);
                (report, input)
            } else {
                let input = steer(&mut rig);
                (report(&mut rig), input)
            };
            rig.pass();
            for input in [report, input] {
                assert!(rig.world().get::<Started>(input).is_some());
            }
            rig.app.update();
            let results = rig.wait_results(waiter);
            assert_eq!(results.len(), 1);
            let expected = if report_first {
                "sent you a message"
            } else if nested {
                "parent correction"
            } else {
                "new user message"
            };
            assert!(results[0].contains(expected), "{results:?}");
            let world = rig.world();
            assert!(world.get::<Awaiting>(waiter).unwrap().0.is_empty());
            let history = world.get::<Conversation>(waiter).unwrap();
            assert_eq!(
                history
                    .entries()
                    .filter_map(|entry| entry.author?.request.as_ref())
                    .filter(|id| id.0 == "label")
                    .count(),
                1
            );
        }
    }
}

#[derive(Component, Debug)]
struct OpenWrite;

fn tool(id: &str, name: &str, args: Value) -> AssistantContent {
    AssistantContent::ToolCall(ToolCall::new(
        CallId::from_wire(id),
        ToolFunction::new(ToolName::new(name).unwrap(), args),
    ))
}

// This minimal kernel has no Conversation writer. Its parent turn has one authored entry.
fn redirect_input(
    added: On<Add<ToolRequest>>,
    calls: Query<(&ToolRequest, &CallOf, &ForAgent)>,
    turns: Query<&Turn>,
    roots: Query<(&BotAgent, &Conversation)>,
    mut commands: Commands,
) {
    let (request, call, agent) = calls.get(added.entity).unwrap();
    if request.call.function.name.as_str() == redirect::REDIRECT_WORK {
        let (bot, history) = roots.get(agent.0).unwrap();
        commands.entity(added.entity).insert(ModelUserInput::single(
            history,
            turns.get(call.0).unwrap().start,
            UserMessageSource {
                bot: bot.0,
                message_id: 1,
            },
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn a_correction_can_land_in_the_pass_that_unblocks_a_waiting_write() {
    let mut rig = Frames::new();
    let child = rig.child();
    let [first, second] = rig.conflicting_writes(child);
    let correction = rig.correction(child, "Use the blue label instead.");
    assert!(rig.world().get::<Started>(correction).is_none());
    assert!(rig.world().get::<Waiting>(second).is_some());
    assert!(rig.world().get::<Started>(second).is_none());
    rig.release(first, "first write completed");
    rig.pass();
    assert!(rig.world().get::<Started>(correction).is_some());
    assert!(rig.world().get::<Settled>(first).is_some());
    assert!(rig.world().get::<Waiting>(second).is_none());
    assert!(rig.world().get::<Started>(second).is_none());
    assert!(rig.world().get::<OpenWrite>(second).is_none());
}

#[tokio::test(start_paused = true)]
async fn a_plain_reply_commits_in_the_pass_that_accepts_steer() {
    let mut rig = Frames::new();
    let root = rig.root;
    rig.start(root, "Read the label.");
    let turn = rig.world().get::<ActiveTurn>(root).unwrap().turn();
    rig.answer(root, vec![AssistantContent::text("Green")]);
    let steer = rig.steer(root, "The blue one.");
    rig.pass();
    assert!(rig.world().get::<Started>(steer).is_some());
    assert!(rig.world().get::<TurnOutcome>(turn).is_none());
    let history = rig.world().get::<Conversation>(root).unwrap();
    assert!(
        matches!(&*history.messages()[1], Message::Assistant(reply) if reply.text() == "Green")
    );
    assert!(
        matches!(&*history.messages()[2], Message::User {content} if content[0].as_text() == Some("The blue one."))
    );
}
