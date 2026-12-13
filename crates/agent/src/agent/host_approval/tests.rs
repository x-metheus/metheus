use std::fs;

use metheus_daemon_core::approvals::{Mode, Settings};
use metheus_local_tools::Seen;
use rig_core::serve::serve_inline;
use rig_harness::rig_tools::{overlay::Overlay, workspace::Local};
use serde_json::json;

use super::*;

#[tokio::test]
async fn agent_observations_are_isolated_from_other_agents_and_overlay_writes() {
    let db = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(db.path()).unwrap();
    let bot = store.create_bot("Worker".into()).await.unwrap().id;
    store
        .save_bot_permissions(Settings::new(Mode::RunAll, vec![], vec![]))
        .await
        .unwrap();
    let host = Uuid::new_v4();
    let call = async |place: &CallPlace, seen: &Seen, name: &str, args: Value| {
        let runtime = Handle::current();
        let grant = FileGrant::default();
        let handler = ErasedHandler::new(HostCall {
            inner: FileCall::handler(runtime.clone(), place.clone(), seen, grant.clone(), name),
            runtime,
            store: store.clone(),
            host,
            bot,
            source: None,
            place: place.clone(),
            grant,
            owner: None,
        });
        let kind = EffectKind::ToolCall {
            name: name.to_owned(),
            args: args.to_string(),
        };
        let Answered::ToolResult { result } = serve_inline(&handler, kind).await.unwrap() else {
            panic!("expected a file tool result")
        };
        result
    };

    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let path = base.join("fixture.txt");
    fs::write(&path, "original").unwrap();
    let place = CallPlace {
        base,
        confine: true,
        workspace: Arc::new(Local),
        live: None,
        filter: None,
        spill: None,
        seen: None,
        overlaid: false,
    };
    let seen = Seen::default();
    let independent = Seen::default();
    assert!(
        call(
            &place,
            &seen,
            READ,
            json!({"target":"host", "path":"fixture.txt"})
        )
        .await
        .is_success()
    );
    let write = json!({"target":"host", "path":"fixture.txt", "content":"replacement"});
    assert!(
        !call(&place, &independent, WRITE, write.clone())
            .await
            .is_success()
    );

    let overlay = CallPlace {
        workspace: Arc::new(Overlay::new(place.workspace.clone())),
        overlaid: true,
        ..place.clone()
    };
    assert!(
        call(&overlay, &seen, WRITE, write.clone())
            .await
            .is_success()
    );
    assert_eq!(
        overlay.workspace.read(&path, 40).unwrap().bytes,
        b"replacement"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "original");
    assert!(call(&place, &seen, WRITE, write).await.is_success());
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
}
