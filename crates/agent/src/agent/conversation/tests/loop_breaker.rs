use super::*;
use frames::Frames;
use serde_json::Value;

fn write(id: &str, args: Value) -> AssistantContent {
    AssistantContent::ToolCall(ToolCall::new(
        CallId::from_wire(id),
        ToolFunction::new(ToolName::new("fixture_write").unwrap(), args),
    ))
}

fn running(rig: &mut Frames) -> Entity {
    let world = rig.world();
    world
        .query_filtered::<Entity, (With<ToolRequest>, With<Started>, Without<Outcome>)>()
        .single(world)
        .expect("one running tool")
}

fn frames() -> Frames {
    let mut rig = Frames::new();
    super::super::loop_breaker::install(&mut rig.app);
    // Let every write start in parallel unless the breaker itself defers it.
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
    rig
}

#[tokio::test(start_paused = true)]
async fn identical_parallel_calls_stop_before_the_fifth_dispatch() {
    let mut rig = frames();
    let root = rig.root;
    rig.start(root, "Write a label.");
    rig.answer(
        root,
        (0..5)
            .map(|i| write(&i.to_string(), json!({"purpose":i})))
            .collect(),
    );
    rig.pass();
    for i in 0..4 {
        let call = running(&mut rig);
        assert_eq!(rig.world().get::<InReply>(call).unwrap().at().index, i);
        rig.release(call, "ok");
        rig.pass();
    }
    rig.pass();
    let world = rig.world();
    let (fifth, _) = world
        .query::<(Entity, &InReply)>()
        .iter(world)
        .find(|(_, place)| place.at().index == 4)
        .unwrap();
    assert!(world.get::<Started>(fifth).is_none());
    assert!(
        world
            .get::<Outcome>(fifth)
            .unwrap()
            .tool_result()
            .is_refused()
    );
    let turn = world.get::<ActiveTurn>(root).unwrap().turn();
    assert!(world.get::<ToolFreeSummary>(turn).is_some());
    let request = world
        .query_filtered::<&ModelRequest, Without<Outcome>>()
        .single(world)
        .unwrap();
    assert_eq!(
        request.request.tool_choice,
        Some(rig_core::message::ToolChoice::None)
    );

    // A provider ignoring tool_choice cannot resume the loop via discovery
    // or by naming an existing tool directly.
    rig.answer(
        root,
        vec![
            AssistantContent::ToolCall(ToolCall::new(
                CallId::from_wire("search"),
                ToolFunction::new(
                    ToolName::new("tool_search").unwrap(),
                    json!({"query":"read"}),
                ),
            )),
            write("ignored", json!({"label":"orange"})),
        ],
    );
    rig.pass();
    rig.pass();
    let world = rig.world();
    assert!(world.get::<Settled>(turn).is_some());
    assert!(world.get::<ToolFreeSummary>(turn).is_none());
    assert_eq!(
        world
            .query_filtered::<Entity, With<ToolRequest>>()
            .iter(world)
            .count(),
        5
    );
}

#[tokio::test(start_paused = true)]
async fn nested_purpose_distinguishes_parallel_calls_and_results_follow_reply_order() {
    let mut rig = frames();
    let root = rig.root;
    rig.start(root, "Write labels.");
    rig.answer(
        root,
        ["blue", "green", "green", "green"]
            .into_iter()
            .enumerate()
            .map(|(i, purpose)| write(&i.to_string(), json!({"arguments":{"purpose":purpose}})))
            .collect(),
    );
    rig.pass();
    let world = rig.world();
    let mut calls = world
        .query::<(Entity, &InReply)>()
        .iter(world)
        .map(|(call, place)| (place.at().index, call))
        .collect::<Vec<_>>();
    calls.sort_unstable();
    let [(_, first), (_, second), (_, third), (_, fourth)] = calls[..] else {
        panic!("expected four calls")
    };
    assert!(world.get::<Started>(first).is_some());
    assert!(world.get::<Started>(second).is_some());
    assert!(world.get::<Started>(third).is_none());
    rig.release(second, "ok");
    rig.pass();
    rig.release(first, "ok");
    rig.pass();
    for call in [third, fourth] {
        assert_eq!(running(&mut rig), call);
        rig.release(call, "ok");
        rig.pass();
        let result = rig.world().get::<Outcome>(call).unwrap().tool_result();
        assert_eq!(
            result.output().render().contains("repeated_tool_call"),
            call == fourth
        );
    }
}

#[tokio::test(start_paused = true)]
async fn distinct_progress_and_dispositions_do_not_count_as_repetitions() {
    use rig_core::tool::ToolErrorKind;
    let mut rig = frames();
    let root = rig.root;
    rig.start(root, "Check progress.");
    let results = [
        ToolResult::success("pending".into()),
        ToolResult::failed(ToolExecutionError::other("pending")),
        ToolResult::failed(ToolExecutionError::new(ToolErrorKind::Timeout, "pending")),
        ToolResult::failed(ToolExecutionError::refused("pending")),
        ToolResult::skipped("pending"),
        ToolResult::success(json!({"state":"running", "completed":1}).into()),
        ToolResult::success(json!({"completed":2, "state":"running"}).into()),
        ToolResult::success(json!({"state":"done", "completed":3}).into()),
    ];
    for (i, result) in results.into_iter().enumerate() {
        for j in 0..2 {
            rig.answer(root, vec![write(&format!("{i}-{j}"), json!({}))]);
            rig.pass();
            let call = running(&mut rig);
            rig.world()
                .entity_mut(call)
                .insert(Outcome::from(result.clone()));
            rig.pass();
            let actual = rig.world().get::<Outcome>(call).unwrap().tool_result();
            assert_eq!(actual.output(), result.output());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn parallel_refusals_already_answered_at_prepare_still_warn_before_commit() {
    let mut rig = frames();
    rig.app.add_systems(
        AgentPass,
        (|calls: Query<Entity, (With<ToolRequest>, Added<Admitted>)>, mut commands: Commands| {
            for call in &calls {
                commands.entity(call).insert(Outcome::refused("denied"));
            }
        })
        .in_set(PrepareSystems::Input),
    );
    let root = rig.root;
    rig.start(root, "Write a label.");
    rig.answer(
        root,
        (0..3).map(|i| write(&i.to_string(), json!({}))).collect(),
    );
    rig.app.update();
    let history = rig.world().get::<Conversation>(root).unwrap();
    let Message::User { content } = &**history.messages().last().unwrap() else {
        panic!("expected results")
    };
    assert!(
        serde_json::to_string(&content[2])
            .unwrap()
            .contains("repeated_tool_call")
    );
}

#[tokio::test(start_paused = true)]
async fn delivered_user_input_and_subagent_corrections_restart_the_streak() {
    for child in [false, true] {
        let mut rig = frames();
        let agent = if child { rig.child() } else { rig.root };
        rig.start(agent, "Write a label.");
        for attempt in 1..=5 {
            rig.answer(agent, vec![write(&attempt.to_string(), json!({}))]);
            rig.app.update();
            let call = running(&mut rig);
            if attempt == 2 {
                let instruction = "Use blue instead.";
                if child {
                    rig.correction(agent, instruction);
                } else {
                    rig.steer(agent, instruction);
                }
                rig.app.update();
            }
            rig.release(call, "ok");
            rig.pass();
            let result = rig.world().get::<Outcome>(call).unwrap().tool_result();
            assert_eq!(
                result.output().render().contains("repeated_tool_call"),
                attempt == 5
            );
            rig.app.update();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn relevant_report_steered_between_results_preserves_the_streak() {
    let mut rig = frames();
    let root = rig.root;
    rig.start(root, "Write a label.");
    for attempt in 1..=3 {
        rig.answer(root, vec![write(&attempt.to_string(), json!({}))]);
        rig.app.update();
        let call = running(&mut rig);
        if attempt == 2 {
            rig.world().spawn((
                Incoming::new("Found the file.", DeliveryMode::Steer)
                    .with_author(Author::agent("reader", Some(RequestId("read".into())))),
                ForAgent(root),
            ));
            rig.app.update();
        }
        rig.release(call, "ok");
        rig.pass();
        let result = rig.world().get::<Outcome>(call).unwrap().tool_result();
        assert_eq!(
            result.output().render().contains("repeated_tool_call"),
            attempt == 3
        );
        rig.app.update();
    }
}

#[tokio::test(start_paused = true)]
async fn third_identical_result_warns_once_despite_changing_call_metadata() {
    let mut rig = frames();
    let root = rig.root;
    rig.start(root, "Write a label.");
    for attempt in 1..=4 {
        let args = json!({"purpose":format!("attempt {attempt}"), "request_id":attempt, "timestamp":attempt, "label":"blue"});
        rig.answer(root, vec![write(&attempt.to_string(), args)]);
        rig.pass();
        let call = running(&mut rig);
        rig.release(call, "ok");
        rig.pass();
        let result = rig.world().get::<Outcome>(call).unwrap().tool_result();
        assert!(result.is_success());
        if attempt == 3 {
            assert!(result.output().render().contains("repeated_tool_call"));
        } else {
            assert_eq!(result.output().as_text(), Some("ok"));
        }
    }
}
