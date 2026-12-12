use std::sync::Arc;

use bevy_ecs::relationship::Relationship;
use metheus_daemon_core::conversation_writer;
use metheus_daemon_core::recall::Recall;
use metheus_daemon_core::runtime_port::test_support::NoPlanning;
use metheus_daemon_core::store::{
    History, Store, notifications::LiveEvent, scheduled_tasks::Stage,
};
use rig_basics::subagents::Request;
use serde_json::json;
use tokio::{runtime::Handle, sync::mpsc};

use super::*;

// A provider cannot deliver a second final answer on an already closed stream.
// Drive Rig's spawn and report events directly, with the real writer and Store.
fn connect_attempt(world: &mut World, root: Entity, brief: &str) -> Author {
    let (entity, request, scope) = world
        .query_filtered::<(Entity, &SpawnSubagent, &RunScope), Without<SpawnedAgent>>()
        .single(world)
        .unwrap();
    let id = request.id.clone().unwrap();
    let parent: SpawnedBy = Relationship::from(root);
    let child = world
        .spawn((
            id.clone(),
            parent,
            Conversation::default(),
            RunScope(scope.0),
        ))
        .id();
    let request = RequestId(brief.to_owned());
    world.get_mut::<Awaiting>(root).unwrap().0.push(Request {
        id: request.clone(),
        to: id.clone(),
    });
    world.entity_mut(entity).insert(SpawnedAgent(child));
    world.flush();
    Author::agent(id, Some(request))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_report_cannot_finish_the_replacement_for_the_same_run() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Watcher".into()).await.unwrap().id;
    store
        .update_settings(
            serde_json::from_value(json!({
                "provider":"openai", "model":"gpt-4o", "apiKey":"test-key"
            }))
            .unwrap(),
            Default::default(),
        )
        .await
        .unwrap();
    let args = serde_json::from_value(json!({
        "action":"create", "name":"Releases", "instructions":"Check releases",
        "timeZone":"Etc/UTC", "recurrence":{"kind":"interval", "seconds":3600},
        "reportingMode":"new_findings"
    }))
    .unwrap();
    let (saved, _) = store.manage_scheduled(bot, args, None).await.unwrap();
    let task = serde_json::from_value(saved["plan"]["id"].clone()).unwrap();
    let plan = store
        .scheduled_plans(Some(bot))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let run = store
        .start_scheduled(bot, task, plan.next_occurrence.unwrap(), History::Live)
        .await
        .unwrap()
        .run
        .unwrap();
    let Stage::Action(action) = run.stage else {
        panic!("expected an Action")
    };
    let model = crate::agent::providers::resolve(action.model.as_ref().unwrap()).unwrap();
    let (writer, commands) = conversation_writer::channel();
    let (runtime, _pending) = mpsc::unbounded_channel();
    let worker = tokio::spawn(conversation_writer::run(
        store.clone(),
        Arc::new(runtime),
        NoPlanning,
        commands,
        Recall::start(&Handle::current(), None, store.clone()),
        Default::default(),
    ));
    let mut app = App::new();
    app.insert_resource(Writer(writer))
        .add_observer(connect_spawned_run)
        .add_observer(on_report);
    crate::agent::recovery::register(&mut app, &store);
    let world = app.world_mut();
    let root = world.spawn((BotAgent(bot), Awaiting::default())).id();
    spawn(world, root, run.id, run.task, None, model, &[]);
    let report = |world: &mut World, author: Author, text: &'static str| {
        world.spawn((
            ForAgent(root),
            Incoming::new(text, DeliveryMode::Inform).with_author(author),
            Report,
        ));
        world.flush();
    };
    let first = connect_attempt(world, root, "initial brief");
    report(world, first.clone(), "Invalid findings");
    let replacement = connect_attempt(world, root, "retry brief");
    report(world, first.clone(), r#"{"findings":[]}"#);
    assert!(store.scheduled_action_is_active(run.id).unwrap());
    assert!(store.live_events_after(0).await.unwrap().is_empty());
    report(world, replacement.clone(), "Still invalid");
    assert!(!store.scheduled_action_is_active(run.id).unwrap());
    report(world, first, "Late failure");
    report(world, replacement, "Duplicate failure");
    let list = json!(store.scheduled_tasks_list(bot).await.unwrap());
    assert_eq!(list["failures"].as_array().unwrap().len(), 1);
    assert_eq!(list["failures"][0]["run"], json!(run.id));
    assert_eq!(
        list["failures"][0]["problem"]["code"],
        "scheduled_action_invalid_findings"
    );
    let events = store.live_events_after(0).await.unwrap();
    let [LiveEvent::Notification(alert)] = events.as_slice() else {
        panic!("expected one failure alert")
    };
    assert_eq!(json!(alert)["destination"], "scheduled_tasks");
    assert_eq!(json!(alert)["kind"], "actionable_failure");
    assert_eq!(json!(alert)["bot"], json!(bot));
    drop(app);
    worker.await.unwrap();
}
