use super::*;
use futures::{FutureExt, StreamExt};
use metheus_daemon_core::credential_attachments::Attachment;
use metheus_daemon_core::ephemeral_credentials::OneTimeCapture;
use metheus_protocol::operation::ShellArgs;
use ring::digest::{SHA256, digest};
use std::collections::BTreeMap;
use tokio::time::Instant;

async fn refused_shell(
    unattended: bool,
    attachment: Option<AttachmentRequest>,
) -> ToolExecutionError {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let code = digest(&SHA256, b"code");
    store
        .issue_pairing_code(code, "Laptop".into(), 1, 10)
        .await
        .unwrap();
    let device = store
        .exchange_pairing_code(code, digest(&SHA256, b"token"), None, 2)
        .await
        .unwrap()
        .unwrap();
    let sessions = TargetDevices::new(store.clone());
    let connection = sessions.connect(device.id, None, false);
    futures::pin_mut!(connection);
    assert_eq!(connection.next().await.unwrap().name, "ready");
    let place = Place::Device(sessions.resolve_device("Laptop").unwrap().session.unwrap());
    let desktops = Desktops { sessions, store };
    let call = DeviceCall {
        desktops: &desktops,
        name: "Laptop",
        bot: desktops.store.create_bot("Worker".into()).await.unwrap().id,
        source: None,
        approval: DesktopApproval::default(),
        owner: None,
        runtime: &tokio::runtime::Handle::current(),
        unattended,
        attachment,
    };
    let command = Operation::Shell(ShellArgs {
        command: "echo sample".into(),
        cwd: Some("Documents".into()),
        timeout_secs: None,
    });
    let error = tokio::select! {
        result = execution::Handler::Device(call).run(place, command) => result.unwrap_err(),
        _ = connection.next() => panic!("refused shell reached the device"),
    };
    assert!(connection.next().now_or_never().is_none());
    error
}

#[tokio::test]
async fn invalid_edit_is_reported_before_an_offline_device() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let call = DesktopCall {
        desktops: Desktops {
            sessions: TargetDevices::new(store.clone()),
            store,
        },
        target: Target {
            name: "Laptop".into(),
            bot: Uuid::new_v4(),
            source: None,
            device: Uuid::new_v4(),
            session: None,
            approval: DesktopApproval::default(),
        },
        operation: OperationKind::Edit,
        scope: None,
        owner: None,
        unattended: false,
        runtime: tokio::runtime::Handle::current(),
        descriptor: HandlerDescriptor::tool("edit", "Edit", json!({})),
    };
    let kind = EffectKind::ToolCall {
        name: "edit".into(),
        args: json!({"target":"Laptop", "path":"Documents/file", "edits":[]}).to_string(),
    };
    let Answered::ToolResult { result } =
        rig_core::serve::serve_inline(&ErasedHandler::new(call), kind)
            .await
            .unwrap()
    else {
        panic!("expected an edit result")
    };
    assert!(result.is_error_kind(rig_core::tool::ToolErrorKind::InvalidArgs));
}

#[tokio::test]
async fn scheduled_shell_is_refused_even_on_a_connected_device() {
    let error = refused_shell(true, None).await;
    assert_eq!(
        error.message(),
        "Scheduled Tasks cannot run commands on a paired desktop."
    );
}

fn attachment() -> AttachmentRequest {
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
    AttachmentRequest::new(
        vec![Attachment {
            handle: fulfillment.handle,
            field: "token".into(),
        }],
        Some(scope),
    )
    .unwrap()
}

#[tokio::test]
async fn device_shell_requires_a_credential_delivery_session_before_sending_a_request() {
    let error = refused_shell(false, Some(attachment())).await;
    assert!(error.message().contains("trusted HTTPS"), "{error}");
}

#[tokio::test]
async fn scheduled_device_credentials_report_the_actionable_refusal_before_delivery() {
    let error = refused_shell(true, Some(attachment())).await;
    assert_eq!(error.code(), Some(UNATTENDED_CODE));
}
