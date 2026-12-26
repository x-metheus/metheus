use std::path::Path;
use std::time::SystemTime;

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

fn model_call_fixture(scratch: &Path) -> (App, Entity) {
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
    app.update();
    (app, effect)
}

#[tokio::test]
async fn a_retryable_model_call_is_scheduled_for_retry() {
    let scratch = tempfile::tempdir().unwrap();
    let (mut app, effect) = model_call_fixture(scratch.path());
    let report = ErrorReport::new(ErrorKind::Provider, "fixture failure").with_retryable(true);
    app.world_mut()
        .entity_mut(effect)
        .insert(Outcome(Err(report)));
    app.update();

    let verdict = app.world().get::<RetryVerdict>(effect);
    assert!(
        matches!(verdict, Some(RetryVerdict(Verdict::Retry(_)))),
        "expected a retry for a transient failure, got {verdict:?}"
    );
    assert!(
        app.world().get::<Holds>(effect).is_some(),
        "Commit should schedule a retry"
    );
}
#[test]
fn scheduling_tool_schema_exposes_script_and_file_digest_prechecks() {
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
