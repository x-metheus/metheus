use super::*;
use futures::{FutureExt, StreamExt};
use metheus_daemon_core::activity_problems::DESKTOP_CREDENTIAL_APPROVAL_REQUIRED;
use metheus_daemon_core::approvals::{Mode, Settings};
use metheus_daemon_core::ephemeral_credentials::OneTimeCapture;
use metheus_daemon_core::host_tools::UNATTENDED;
use metheus_protocol::operation::{EditArgs, ReadArgs, ShellArgs, WriteArgs};
use rig_harness::rig_tools::{overlay::Overlay, workspace::Local};
use ring::digest::{SHA256, digest};
use std::{collections::BTreeMap, fs};
use tokio::time::Instant;

async fn call_for(store: &Store, sessions: &TargetDevices, selector: &str) -> Call {
    Call {
        target: Target {
            place: sessions.resolve(selector).unwrap(),
            approval: DesktopApproval::default(),
        },
        store: store.clone(),
        sessions: sessions.clone(),
        bot: store.create_bot("Worker".into()).await.unwrap().id,
        host: Uuid::new_v4(),
        source: None,
        owner: None,
        unattended: false,
        runtime: Handle::current(),
        seen: Some(Seen::default()),
        files: None,
        scope: None,
        dispatch: Arc::new(std::sync::Mutex::new(
            metheus_daemon_core::execution_dispatch::DispatchContract::admit(
                Uuid::new_v4(),
                selector,
            )
            .unwrap(),
        )),
    }
}

async fn pair(store: &Store) -> Uuid {
    let code = digest(&SHA256, b"code");
    store
        .issue_pairing_code(code, "Laptop".into(), 1, 10)
        .await
        .unwrap();
    store
        .exchange_pairing_code(code, digest(&SHA256, b"token"), None, 2)
        .await
        .unwrap()
        .unwrap()
        .id
}

fn command() -> Operation {
    Operation::Shell(ShellArgs {
        command: "echo sample".into(),
        cwd: Some("Documents".into()),
        timeout_secs: None,
    })
}

async fn refused_shell(
    unattended: bool,
    attachment: Option<(CredentialScope, Attachment)>,
) -> ToolExecutionError {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let id = pair(&store).await;
    let sessions = TargetDevices::new(store.clone());
    let connection = sessions.connect(id, None, false);
    futures::pin_mut!(connection);
    assert_eq!(connection.next().await.unwrap().name, "ready");
    let mut call = call_for(&store, &sessions, &id.to_string()).await;
    call.unattended = unattended;
    let (scope, credentials) = attachment.unzip();
    call.scope = scope;
    let mut context = ToolContext::new().with_scope(Arc::new(call));
    let target = id.to_string();
    let error = tokio::select! {
        result = run(&mut context, None, &target, command(), credentials.into_iter().collect()) => result.unwrap_err(),
        _ = connection.next() => panic!("refused shell reached the device"),
    };
    assert!(connection.next().now_or_never().is_none());
    error
}

#[tokio::test]
async fn invalid_edit_is_reported_before_an_offline_device() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let id = pair(&store).await;
    let call = call_for(&store, &TargetDevices::new(store.clone()), &id.to_string()).await;
    let mut context = ToolContext::new().with_scope(Arc::new(call));
    let edit = Operation::Edit(EditArgs {
        path: "Documents/file".into(),
        edits: vec![],
    });
    let error = run(&mut context, None, &id.to_string(), edit, vec![])
        .await
        .unwrap_err();
    assert_eq!(error.kind(), rig_core::tool::ToolErrorKind::InvalidArgs);
}

#[tokio::test]
async fn scheduled_shell_is_refused_even_on_a_connected_device() {
    let error = refused_shell(true, None).await;
    assert_eq!(
        error.message(),
        "Scheduled Tasks cannot run commands on a paired desktop."
    );
}

fn attachment() -> (CredentialScope, Attachment) {
    let scope = CredentialScope::new();
    let request = serde_json::from_value(json!({
        "kind":"api_token", "persistence":"ephemeral", "label":"Test token",
        "reason":"Test credential delivery", "allowedHosts":[],
        "fields":[{"name":"token", "label":"Token", "secret":true}]
    }))
    .unwrap();
    let (capture, fulfillment) = OneTimeCapture::prepare(
        &request,
        Vec::new(),
        BTreeMap::from([(
            "token".into(),
            serde_json::from_value(json!("fixture")).unwrap(),
        )]),
        Instant::now(),
    )
    .unwrap();
    scope.publish(capture, || Ok(())).unwrap();
    (
        scope,
        Attachment {
            handle: fulfillment.handle,
            field: "token".into(),
        },
    )
}

#[tokio::test]
async fn device_shell_requires_a_credential_delivery_session_before_sending_a_request() {
    let error = refused_shell(false, Some(attachment())).await;
    assert!(error.message().contains("trusted HTTPS"), "{error}");
}

#[tokio::test]
async fn scheduled_device_credentials_report_the_actionable_refusal_before_delivery() {
    let error = refused_shell(true, Some(attachment())).await;
    assert_eq!(error.code(), Some(DESKTOP_CREDENTIAL_APPROVAL_REQUIRED));
}

fn workspace(base: std::path::PathBuf) -> CallPlace {
    CallPlace {
        base,
        confine: true,
        workspace: Arc::new(Local),
        live: None,
        filter: None,
        spill: None,
        seen: None,
        overlaid: false,
    }
}

#[tokio::test]
async fn scheduled_host_shell_cannot_attach_credentials() {
    let directory = tempfile::tempdir().unwrap();
    let place = workspace(directory.path().canonicalize().unwrap());
    let db = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(db.path()).unwrap();
    let sessions = TargetDevices::new(store.clone());
    let mut host = call_for(&store, &sessions, "bot_computer").await;
    host.unattended = true;
    let mut context = ToolContext::new().with_scope(Arc::new(host));
    let error = run(
        &mut context,
        Some(&place),
        "bot_computer",
        command(),
        vec![attachment().1],
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), Some(UNATTENDED));
}

#[tokio::test]
async fn dispatch_rejects_a_changed_selector_and_paths_outside_the_workspace() {
    let directory = tempfile::tempdir().unwrap();
    let place = workspace(directory.path().canonicalize().unwrap());
    let db = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(db.path()).unwrap();
    let sessions = TargetDevices::new(store.clone());
    let host = call_for(&store, &sessions, "bot_computer").await;
    let mut context = ToolContext::new().with_scope(Arc::new(host));
    let err = run(&mut context, Some(&place), "host", command(), vec![])
        .await
        .unwrap_err();
    assert!(err.message().contains("changed after admission"));
    let err = run(
        &mut context,
        Some(&place),
        "bot_computer",
        read("../private.txt"),
        vec![],
    )
    .await
    .unwrap_err();
    assert!(
        err.message()
            .contains("outside the configured Agent Workspace")
    );
}

fn read(path: &str) -> Operation {
    Operation::Read(ReadArgs {
        path: path.into(),
        offset: None,
        limit: None,
    })
}

#[tokio::test]
async fn agent_observations_are_isolated_from_other_agents_and_overlay_writes() {
    let db = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(db.path()).unwrap();
    let sessions = TargetDevices::new(store.clone());
    store
        .save_bot_permissions(Settings::new(Mode::RunAll, vec![], vec![]))
        .await
        .unwrap();
    let host = call_for(&store, &sessions, "bot_computer").await;
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let path = base.join("fixture.txt");
    fs::write(&path, "original").unwrap();
    let place = workspace(base);
    let mut context = ToolContext::new().with_scope(Arc::new(host));
    let mut independent =
        ToolContext::new().with_scope(Arc::new(call_for(&store, &sessions, "bot_computer").await));
    let write = Operation::Write(WriteArgs {
        path: "fixture.txt".into(),
        content: "replacement".into(),
    });
    let output = run(
        &mut context,
        Some(&place),
        "bot_computer",
        read("fixture.txt"),
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(output.render(), "1: original\n");
    assert!(
        run(
            &mut independent,
            Some(&place),
            "bot_computer",
            write.clone(),
            vec![]
        )
        .await
        .is_err()
    );

    let overlay = CallPlace {
        workspace: Arc::new(Overlay::new(place.workspace.clone())),
        overlaid: true,
        ..place.clone()
    };
    run(
        &mut context,
        Some(&overlay),
        "bot_computer",
        write.clone(),
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(
        overlay.workspace.read(&path, 40).unwrap().bytes,
        b"replacement"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "original");
    run(&mut context, Some(&place), "bot_computer", write, vec![])
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
}
