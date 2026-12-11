use std::path::Path;
use std::time::SystemTime;

use bevy_ecs::message::Messages;
use rig_core::completion::CompletionRequest;
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::message::Message;
use rig_ecs::retry::Verdict;
use rig_harness::prelude::*;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use super::headless_app;
use super::host_tools::WorkspaceRoot;
use metheus_daemon_core::conversation_writer;
use metheus_daemon_core::store::Store;

fn model_call_frame_fixture(scratch: &Path, event: StreamEvent) -> (App, Entity) {
    let database = scratch.join("metheus.sqlite3");
    std::fs::File::create_new(&database).expect("create fixture database");
    let store = Store::open(&database).expect("open fixture store");
    let (writer, _commands) = conversation_writer::channel();
    let (_requests, pending) = mpsc::unbounded_channel();
    let mut app = headless_app(pending, writer, Handle::current(), scratch, &store);
    app.insert_resource(WorkspaceRoot(scratch.to_owned()));
    let world = app.world_mut();
    let agent = world.spawn_empty().id();
    let turn = world.spawn(TurnOf(agent)).id();
    let effect = world
        .spawn((
            ModelRequest::new(CompletionRequest::new(Message::user("Reply"))),
            CallOf(turn),
            ForAgent(agent),
            Recovery::default(),
            Started {
                at: SystemTime::now(),
            },
        ))
        .id();
    // Let the kernel reach a quiet pass before injecting any stream events.
    app.update();
    let mut delta = Some(StreamDelta {
        effect,
        agent: Some(agent),
        event,
    });
    app.add_systems(
        AgentPass,
        (move |mut deltas: MessageWriter<StreamDelta>| {
            if let Some(delta) = delta.take() {
                deltas.write(delta);
            }
        })
        .in_set(Stage::Arrive),
    );
    (app, effect)
}

fn fail_and_assert_no_retry(app: &mut App, effect: Entity) {
    let report = ErrorReport::new(ErrorKind::Provider, "fixture failure").with_retryable(true);
    app.world_mut()
        .entity_mut(effect)
        .insert(Outcome(Err(report)));
    app.update();

    let verdict = app.world().get::<RetryVerdict>(effect);
    assert!(
        matches!(verdict, Some(RetryVerdict(Verdict::GaveUp(_)))),
        "a call that streamed should give up after a retryable failure, got {verdict:?}"
    );
    assert!(
        app.world().get::<Holds>(effect).is_none(),
        "Commit should not schedule a retry after the call streamed"
    );
}

#[tokio::test]
async fn model_call_gives_up_when_a_delta_and_failure_arrive_together() {
    let scratch = tempfile::tempdir().expect("create fixture directory");
    let (mut app, effect) = model_call_frame_fixture(
        scratch.path(),
        StreamEvent::Text {
            part: Part::new(0),
            text: "Partial reply".into(),
        },
    );
    // Arrive sees the failure and emits the delta on this update.
    fail_and_assert_no_retry(&mut app, effect);
}

#[tokio::test]
async fn model_call_gives_up_after_a_stream_only_frame_and_expired_delta() {
    let scratch = tempfile::tempdir().expect("create fixture directory");
    let (mut app, effect) = model_call_frame_fixture(
        scratch.path(),
        StreamEvent::Arguments {
            part: Part::new(0),
            json: "{".into(),
        },
    );
    app.update();
    assert_eq!(app.world().resource::<Messages<StreamDelta>>().len(), 1);

    // Age the delta out independently of the clock that drives Bevy's fixed updates.
    let mut deltas = app.world_mut().resource_mut::<Messages<StreamDelta>>();
    deltas.update();
    deltas.update();
    assert!(
        deltas.is_empty(),
        "the stream-only frame's delta should have expired before the failure"
    );
    fail_and_assert_no_retry(&mut app, effect);
}

#[test]
fn scheduling_tool_schema_exposes_script_and_legacy_prechecks() {
    let schema =
        rig_core::tool::args_schema::<metheus_daemon_core::store::scheduled_tasks::Arguments>();
    let variants = schema["properties"]["precheck"]["oneOf"]
        .as_array()
        .unwrap();
    let fields = |kind| {
        &variants
            .iter()
            .find(|variant| variant["properties"]["kind"]["const"] == kind)
            .unwrap()["properties"]
    };
    assert_eq!(fields("script")["expression"]["type"], "string");
    assert_eq!(
        fields("script")["inputs"]["items"]["properties"]["path"]["type"],
        "string"
    );
    assert_eq!(fields("file_sha256")["expectedSha256"]["type"], "string");
}
