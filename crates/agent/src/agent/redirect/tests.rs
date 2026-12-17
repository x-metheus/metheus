use super::*;
use crate::agent::conversation::tests::frames::Frames;
use rig_core::message::{CallId, ToolCall, ToolFunction, ToolName};
use serde_json::json;

fn write(id: &str) -> AssistantContent {
    AssistantContent::ToolCall(ToolCall::new(
        CallId::from_wire(id),
        ToolFunction::new(ToolName::new("fixture_write").unwrap(), json!({})),
    ))
}

fn call(rig: &mut Frames, agent: Entity, id: &str) -> Entity {
    let world = rig.world();
    let id = CallId::from_wire(id);
    world
        .query::<(Entity, &ForAgent, &ToolRequest)>()
        .iter(world)
        .find(|(_, target, request)| target.0 == agent && request.call.id == id)
        .expect("model requested this call")
        .0
}

fn assert_skipped(rig: &mut Frames, call: Entity) {
    let world = rig.world();
    assert!(world.get::<Started>(call).is_none());
    assert!(
        world
            .get::<Outcome>(call)
            .unwrap()
            .tool_result()
            .is_skipped()
    );
}

#[tokio::test(start_paused = true)]
async fn a_correction_before_the_old_reply_skips_only_its_writes() {
    let mut rig = Frames::new();
    let child = rig.child();
    rig.start(child, "Write red.");
    let correction = rig.correction(child, "Write blue instead.");
    rig.pass();
    assert!(rig.world().get::<Started>(correction).is_some());
    assert!(rig.world().get::<DeliveredAs>(correction).is_none());

    rig.answer(child, vec![write("red")]);
    rig.pass();
    let old = call(&mut rig, child, "red");
    assert_skipped(&mut rig, old);
    rig.pass();
    assert!(rig.world().get::<DeliveredAs>(correction).is_some());

    rig.answer(child, vec![write("blue")]);
    rig.pass();
    let new = call(&mut rig, child, "blue");
    assert!(rig.world().get::<Started>(new).is_some());
}

#[tokio::test(start_paused = true)]
async fn acceptance_skips_the_newly_unblocked_write_but_leaves_a_sibling_running() {
    let mut rig = Frames::new();
    let child = rig.child();
    let sibling = rig.child();
    let [first, second] = rig.conflicting_writes(child);
    rig.start(sibling, "Write the other label.");
    let correction = rig.correction(child, "Leave my second label blank.");
    assert!(rig.world().get::<Waiting>(second).is_some());
    rig.release(first, "first label saved");
    rig.answer(sibling, vec![write("second")]);
    rig.pass();

    let incoming = rig.world().get::<Incoming>(correction).unwrap();
    assert_eq!(incoming.author.kind, AuthorKind::Agent);
    assert!(rig.world().get::<Started>(correction).is_some());
    assert!(rig.world().get::<Waiting>(second).is_none());
    assert!(rig.world().get::<Started>(second).is_none());
    let independent = call(&mut rig, sibling, "second");
    assert!(rig.world().get::<Started>(independent).is_some());
    rig.pass();
    assert_skipped(&mut rig, second);
}

#[tokio::test(start_paused = true)]
async fn a_held_write_is_skipped_only_after_its_last_hold_releases() {
    let mut rig = Frames::new();
    let child = rig.child();
    let [first, second] = rig.conflicting_writes(child);
    let holds = [(); 2].map(|_| rig.world().spawn(HoldOf(second)).id());
    let correction = rig.correction(child, "Leave the rest blank.");
    rig.pass();
    assert!(rig.world().get::<Started>(correction).is_some());
    assert!(rig.world().get::<Outcome>(first).is_none());
    assert!(!rig.world().get::<Decision>(first).unwrap().is_decided());
    rig.release(first, "first label saved");
    rig.world().despawn(holds[0]);
    rig.pass();
    assert!(rig.world().get::<Waiting>(second).is_none());
    assert!(!rig.world().get::<Decision>(second).unwrap().is_decided());
    rig.world().despawn(holds[1]);
    rig.pass();
    assert_skipped(&mut rig, second);
}

#[tokio::test(start_paused = true)]
async fn a_pending_correction_preserves_prior_answers_and_skips_only_the_replacement() {
    let mut rig = Frames::new();
    let child = rig.child();
    rig.start(child, "Write three labels.");
    rig.correction(child, "Leave the remaining labels blank.");
    rig.pass();

    // Stage the other owners' decisions before Rig gates the old model's reply.
    rig.app.add_observer(
        |added: On<Add<ToolRequest>>,
         mut calls: Query<(&ToolRequest, &CallOf, &ForAgent, &mut Decision), With<InReply>>,
         mut commands: Commands| {
            let Ok((request, turn, target, mut decision)) = calls.get_mut(added.entity) else {
                return;
            };
            match request.call.id.to_string().as_str() {
                "decided" => {
                    decision.decide(Decider::plugin("policy"), Outcome::refused("denied"));
                }
                "restored" => {
                    commands.entity(added.entity).insert((
                        Restored,
                        Interrupted::Settled(ToolResult::success("already written".into())),
                    ));
                }
                "replaced" => {
                    let replacement = commands
                        .spawn((request.clone(), CallOf(turn.0), ForAgent(target.0)))
                        .id();
                    commands
                        .entity(added.entity)
                        .insert(SupersededBy(replacement));
                }
                _ => unreachable!(),
            }
        },
    );
    rig.answer(child, ["decided", "restored", "replaced"].map(write).into());
    rig.pass();
    let decided = call(&mut rig, child, "decided");
    let restored = call(&mut rig, child, "restored");
    let world = rig.world();
    assert!(
        world
            .get::<Outcome>(decided)
            .unwrap()
            .tool_result()
            .is_refused()
    );
    assert!(
        world
            .get::<Outcome>(restored)
            .unwrap()
            .tool_result()
            .is_success()
    );
    let (original, successor) = world
        .query::<(Entity, &SupersededBy)>()
        .single(world)
        .unwrap();
    let replacement = successor.successor();
    assert!(!world.get::<Decision>(original).unwrap().is_decided());
    for call in [decided, restored, original] {
        assert!(world.get::<Started>(call).is_none());
    }
    assert_skipped(&mut rig, replacement);
}

#[tokio::test(start_paused = true)]
async fn acceptance_blocks_every_write_in_a_parallel_reply() {
    let mut rig = Frames::new();
    let child = rig.child();
    let world = rig.world();
    let tool = world
        .query::<(Entity, &ToolDef)>()
        .iter(world)
        .find(|(_, def)| def.0.name.as_str() == "fixture_write")
        .unwrap()
        .0;
    world
        .entity_mut(tool)
        .insert((Footprint(Touches::Independent), DeclaredFootprint));
    rig.start(child, "Write all three labels.");
    let correction = rig.correction(child, "Use a different template.");
    let ids = ["a", "b", "c"];
    rig.answer(child, ids.map(write).into());
    rig.pass();
    assert!(rig.world().get::<Started>(correction).is_some());
    let calls = ids.map(|id| call(&mut rig, child, id));
    for write in calls {
        assert!(rig.world().get::<Waiting>(write).is_none());
        assert!(rig.world().get::<Started>(write).is_none());
    }
    rig.pass();
    for write in calls {
        assert_skipped(&mut rig, write);
    }
}
