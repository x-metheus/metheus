//! Run one real Rig pass at a time at the races where `App::update` would drain several.
use super::*;
use crate::agent::redirect;
use rig_basics::subagents::{Lifecycle, Subtask};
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
        let root = self.root;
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
    // Baseline Rig does not skip agent-authored Steer. BS-08 owns the new gate.
    assert!(rig.world().get::<Started>(second).is_some());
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
