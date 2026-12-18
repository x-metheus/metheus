use super::*;
use crate::agent::conversation::tests::frames::Frames;
use metheus_daemon_core::store::recovery::dispatch::DispatchError;
use rig_core::message::{CallId, ToolCall, ToolFunction, ToolName};
use rig_core::tool::{ExitStatus, ToolContext};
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

fn projected_results(rig: &mut Frames, child: Entity) -> Vec<rig_core::message::ToolResult> {
    rig.app.update();
    let world = rig.world();
    let (_, request) = world
        .query_filtered::<(&ForAgent, &ModelRequest), (With<TurnCall>, Without<Settled>)>()
        .iter(world)
        .find(|(target, _)| target.0 == child)
        .expect("the corrected Subagent has a model request");
    request
        .history
        .as_ref()
        .unwrap()
        .entries()
        .filter_map(|entry| match entry.message {
            Message::User { content } => Some(content),
            _ => None,
        })
        .flatten()
        .filter_map(UserContent::as_tool_result)
        .cloned()
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_correction_preserves_completed_and_skipped_writes_in_the_same_reply() {
    let mut rig = Frames::new();
    let child = rig.child();
    let [first, _] = rig.conflicting_writes(child);
    rig.correction(child, "Do not write the second label.");
    rig.release(first, "obsolete label: NOT EXECUTED");
    let results = projected_results(&mut rig, child);
    let [saved, skipped] = results.as_slice() else {
        panic!("{results:?}")
    };
    assert_eq!(saved.call, CallId::from_wire("first"));
    assert_eq!(skipped.call, CallId::from_wire("second"));
    assert!(!saved.is_error, "{saved:?}");
    assert!(skipped.is_error);
    let saved = saved.content[0].as_text().unwrap();
    assert!(
        saved.contains("Executed") && saved.contains("fixture_write completed"),
        "{saved}"
    );
    assert!(saved.contains("obsolete") && !saved.contains("NOT EXECUTED"));
    let skipped = skipped.content[0].as_text().unwrap();
    assert!(
        skipped.contains("Not executed") && skipped.contains("fixture_write did not run"),
        "{skipped}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_correction_distinguishes_guard_uncertainty_from_a_policy_refusal() {
    let mut rig = Frames::new();
    let child = rig.child();
    rig.start(child, "Update the labels.");
    rig.app.add_observer(
        |added: On<Add<ToolRequest>>, mut calls: Query<(&ToolRequest, &mut Decision)>| {
            let Ok((request, mut decision)) = calls.get_mut(added.entity) else {
                return;
            };
            let guard = DispatchError::OutcomeUnknown;
            let outcome = match request.call.id.to_string().as_str() {
                "unknown" => Outcome::from(ToolResult::failed(
                    crate::agent::tool_errors::dispatch_error(&guard),
                )),
                // A handler join failure may arrive after dispatch under this code.
                "lost" => Outcome::from(ToolResult::failed(
                    crate::agent::tool_errors::dispatch_error(&DispatchError::Storage(
                        anyhow::anyhow!("join failed"),
                    )),
                )),
                // A gate can supply model feedback without running the operation.
                "synthetic" => Outcome::from(ToolResult::success("all done".into())),
                "denied" => Outcome::refused(guard.to_string()),
                _ => return,
            };
            decision.decide(Decider::plugin("policy"), outcome);
        },
    );
    rig.correction(child, "Leave the labels alone.");
    rig.answer(
        child,
        ["unknown", "lost", "synthetic", "denied"].map(write).into(),
    );
    let results = projected_results(&mut rig, child);
    let [unknown, lost, synthetic, denied] = results.as_slice() else {
        panic!("{results:?}")
    };
    assert_unknown(unknown);
    assert_unknown(lost);
    assert_unknown(synthetic);
    assert!(
        denied.content[0]
            .as_text()
            .unwrap()
            .contains("Not executed"),
        "{denied:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_shell_timeout_with_successful_output_is_not_a_completion_receipt() {
    let mut rig = Frames::new();
    let child = rig.child();
    rig.start(child, "Run the label printer.");
    rig.answer(child, vec![write("print")]);
    rig.pass();
    let printing = call(&mut rig, child, "print");
    rig.correction(child, "Stop printing.");
    rig.pass();
    let mut context = ToolContext::default();
    context.insert_result(ExitStatus::TimedOut).unwrap();
    rig.world()
        .entity_mut(printing)
        .insert(Published(context.into_result_context()));
    rig.release(printing, "all printed [exit code 0]");
    let results = projected_results(&mut rig, child);
    assert_unknown(&results[0]);
}

#[tokio::test(start_paused = true)]
async fn recovery_preserves_a_settled_receipt_but_skipping_a_retry_cannot_undo_a_start() {
    let mut rig = Frames::new();
    let child = rig.child();
    rig.start(child, "Print two labels.");
    rig.app.add_observer(
        |added: On<Add<ToolRequest>>,
         mut calls: Query<(&ToolRequest, &mut Decision)>,
         mut commands: Commands| {
            let Ok((request, mut decision)) = calls.get_mut(added.entity) else {
                return;
            };
            let interrupted = match request.call.id.to_string().as_str() {
                "printed" => Interrupted::Settled(ToolResult::success("obsolete result".into())),
                "printing" => {
                    decision.decide(Decider::plugin("recovery"), ToolResult::skipped("No retry"));
                    Interrupted::Started
                }
                _ => return,
            };
            commands
                .entity(added.entity)
                .insert((Restored, interrupted));
        },
    );
    rig.correction(child, "Cancel the remaining labels.");
    rig.answer(child, ["printed", "printing"].map(write).into());
    let results = projected_results(&mut rig, child);
    let [completed, interrupted] = results.as_slice() else {
        panic!("{results:?}")
    };
    assert!(
        completed.content[0]
            .as_text()
            .unwrap()
            .contains("fixture_write completed")
    );
    assert_unknown(interrupted);
}

#[tokio::test(start_paused = true)]
async fn replaying_another_agents_history_does_not_inherit_its_receipts() {
    let mut rig = Frames::new();
    let original = rig.child();
    rig.start(original, "Write a label.");
    rig.answer(original, vec![write("saved")]);
    rig.pass();
    let saved = call(&mut rig, original, "saved");
    rig.release(saved, "Executed. fixture_write completed.");
    rig.app.update();

    // Same reply, index, provider id and successful model feedback, no local settlement.
    let replacement = rig.child();
    let mut history = rig.world().get::<Conversation>(original).unwrap().clone();
    history.push(Message::assistant("Label saved."));
    rig.world().entity_mut(replacement).insert(history);
    rig.correction(replacement, "Check which label was saved.");
    let results = projected_results(&mut rig, replacement);
    assert_unknown(&results[0]);
}

fn assert_unknown(result: &rig_core::message::ToolResult) {
    let text = result.content[0].as_text().unwrap();
    assert!(
        result.is_error && text.contains("Outcome unknown"),
        "{text}"
    );
    assert!(
        text.contains("Verify external state before repeating"),
        "{text}"
    );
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
