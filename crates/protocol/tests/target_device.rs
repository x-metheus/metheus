use metheus_protocol::operation::{
    EditArgs, Operation, ReadArgs, Replacement, ShellArgs, WriteArgs,
};
use metheus_protocol::target_device::{
    Approval, AuthorizationResponse, Call, Cancel, CompletedOutput, ContentItem, CredentialDetail,
    CredentialPayload, Execution, MAX_RESULT_PAYLOAD_BYTES, Platform, Presence, Ready, Request,
};
use metheus_protocol::{Problem, ProblemBody};
use serde_json::{Value, json};
use uuid::Uuid;

const CALL_ID: Uuid = Uuid::from_u128(1);

#[test]
fn presence_negotiates_platform_and_credential_delivery() {
    let presence = Presence {
        platform: Some(Platform::MacOs),
        credentials: true,
    };
    let wire = json!({ "platform": "macos", "credentials": true });
    assert_eq!(serde_json::to_value(presence).unwrap(), wire);
    assert_eq!(serde_json::from_value::<Presence>(wire).unwrap(), presence);
    assert_eq!(
        serde_json::from_value::<Presence>(json!({})).unwrap(),
        Presence::default()
    );
}

#[test]
fn authorization_status_distinguishes_vault_protection_from_stale_consent() {
    let wire = json!(["fixture-one", "fixture-two"]);
    let payload = serde_json::from_value::<CredentialPayload>(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&payload).unwrap(), wire);
    assert!(!format!("{payload:?}").contains("fixture-one"));

    let problem = ProblemBody::new(Problem::VaultKeyUnavailable, "Vault key unavailable".into());
    let protection = AuthorizationResponse::VaultProtection(problem.clone());
    assert_eq!(AuthorizationResponse::Authorized.status_code(), 204);
    assert_eq!(
        AuthorizationResponse::Credentials(payload).status_code(),
        200
    );
    assert_eq!(AuthorizationResponse::Unavailable.status_code(), 404);
    assert_eq!(AuthorizationResponse::Conflict.status_code(), 409);
    assert_eq!(protection.status_code(), 503);
    assert_eq!(
        serde_json::to_value(problem).unwrap(),
        json!({
            "code": "vault_key_unavailable", "message": "Vault key unavailable"
        })
    );
}

#[test]
fn sse_event_names_and_bodies_identify_sessions_and_calls() {
    let device = Uuid::from_u128(2);
    let session = Uuid::from_u128(3);
    let ready = Ready { device, session };
    let cancel = Cancel { id: CALL_ID };
    assert_eq!(
        [Ready::EVENT, Request::EVENT, Cancel::EVENT],
        ["ready", "request", "cancel"]
    );
    let ready_json = json!({ "device": device, "session": session });
    assert_eq!(serde_json::to_value(ready).unwrap(), ready_json);
    assert_eq!(serde_json::from_value::<Ready>(ready_json).unwrap(), ready);
    let cancel_json = json!({ "id": CALL_ID });
    assert_eq!(serde_json::to_value(cancel).unwrap(), cancel_json);
    assert_eq!(
        serde_json::from_value::<Cancel>(cancel_json).unwrap(),
        cancel
    );
}

#[test]
fn a_completed_result_requires_content_and_preserves_text_and_image_order() {
    let result = Execution::Completed {
        output: CompletedOutput::try_from(vec![
            ContentItem::Text {
                text: "Image description".into(),
            },
            ContentItem::Image {
                mime_type: "image/png".into(),
                data: "iVBORw0KGgo=".into(),
            },
            ContentItem::Text {
                text: "Image footer".into(),
            },
        ])
        .unwrap(),
    };
    let wire = json!({ "status": "completed", "output": [
        { "type": "text", "text": "Image description" },
        { "type": "image", "mime_type": "image/png", "data": "iVBORw0KGgo=" },
        { "type": "text", "text": "Image footer" }
    ]});
    assert_eq!(serde_json::to_value(&result).unwrap(), wire);
    assert_eq!(serde_json::from_value::<Execution>(wire).unwrap(), result);
    assert!(CompletedOutput::try_from(Vec::new()).is_err());
    assert!(
        serde_json::from_value::<Execution>(json!({ "status": "completed", "output": [] }))
            .is_err()
    );
    assert!(
        serde_json::from_value::<Execution>(json!({
            "status": "completed", "output": [{ "type": "json", "value": {} }]
        }))
        .is_err()
    );
    assert_eq!(MAX_RESULT_PAYLOAD_BYTES, 6 * 1024 * 1024);
}

#[test]
fn denial_refusal_and_execution_failure_have_distinct_wire_statuses() {
    for (result, wire) in [
        (Execution::Denied {}, json!({ "status": "denied" })),
        (
            Execution::Refused {
                message: "Path unavailable".into(),
            },
            json!({
                "status": "refused", "message": "Path unavailable"
            }),
        ),
        (
            Execution::Failed {
                message: "Command timed out".into(),
            },
            json!({
                "status": "failed", "message": "Command timed out"
            }),
        ),
    ] {
        assert_eq!(serde_json::to_value(&result).unwrap(), wire);
        assert_eq!(serde_json::from_value::<Execution>(wire).unwrap(), result);
    }
    assert!(
        serde_json::from_value::<Execution>(json!({ "status": "denied", "message": "unexpected" }))
            .is_err()
    );
}

#[test]
fn malformed_envelopes_cannot_be_dispatched_or_refused_as_calls() {
    for wire in [
        json!({ "id": "invalid", "name": "read", "arguments": { "path": "file" } }),
        json!({ "id": CALL_ID, "name": "unknown", "arguments": {} }),
        json!({ "id": CALL_ID, "name": "read" }),
        json!({ "id": CALL_ID, "name": "read", "arguments": {}, "outcomeUnknown": true }),
        json!({ "id": CALL_ID, "name": "read", "arguments": {}, "confirmation": CALL_ID }),
        json!([CALL_ID, "read", { "path": "file" }, null, false, null]),
    ] {
        assert!(
            serde_json::from_str::<Request>(&wire.to_string()).is_err(),
            "{wire}"
        );
    }
}

#[test]
fn invalid_arguments_or_credential_metadata_refuse_only_the_identified_call() {
    let mut credentialed_read = json!({
        "id": CALL_ID,
        "name": "read",
        "arguments": { "path": "file" },
        "credentialDetail": {
            "credentialLabels": ["Credential"],
            "fieldNames": ["token"],
            "plaintextCommandAccess": true
        }
    });
    assert!(matches!(
        serde_json::from_str::<Request>(&credentialed_read.to_string()).unwrap(),
        Request::Refused { id: CALL_ID, .. }
    ));
    credentialed_read["name"] = json!("shell");
    credentialed_read["arguments"] = json!({ "command": "pwd", "cwd": "Documents" });
    credentialed_read["credentialDetail"]["fieldNames"] = json!([]);
    assert!(matches!(
        serde_json::from_str::<Request>(&credentialed_read.to_string()).unwrap(),
        Request::Refused { id: CALL_ID, .. }
    ));
    for arguments in [
        r#"{"path":42}"#,
        r#"["file",null,null]"#,
        r#"{"path":"one","path":"two"}"#,
        r#"{"path":"file","legacy":true}"#,
        r#""{\"path\":\"file\"}""#,
    ] {
        let wire = format!(r#"{{"id":"{CALL_ID}","name":"read","arguments":{arguments}}}"#);
        assert_eq!(
            serde_json::from_str::<Request>(&wire).unwrap(),
            Request::Refused {
                id: CALL_ID,
                message: "Invalid desktop tool arguments.".into()
            },
            "{wire}"
        );
    }
}

fn assert_call_round_trip(call: Call, wire: Value) {
    assert_eq!(serde_json::to_value(&call).unwrap(), wire);
    assert_eq!(
        serde_json::from_str::<Request>(&wire.to_string()).unwrap(),
        Request::Call(call.clone())
    );
    assert_eq!(serde_json::from_value::<Call>(wire).unwrap(), call);
}

#[test]
fn read_call_round_trips_with_typed_arguments() {
    let call = Call::new(
        CALL_ID,
        Operation::Read(ReadArgs {
            path: "Documents/notes.txt".into(),
            offset: Some(2),
            limit: Some(15),
        }),
    );
    assert_call_round_trip(
        call,
        json!({
            "id": CALL_ID,
            "name": "read",
            "arguments": { "path": "Documents/notes.txt", "offset": 2, "limit": 15 }
        }),
    );
}

#[test]
fn edit_call_preserves_replacement_order_and_flags() {
    let call = Call::new(
        CALL_ID,
        Operation::Edit(EditArgs {
            path: "Documents/notes.txt".into(),
            edits: vec![
                Replacement {
                    old_text: "draft".into(),
                    new_text: "ready".into(),
                    replace_all: false,
                },
                Replacement {
                    old_text: "ready".into(),
                    new_text: "published".into(),
                    replace_all: true,
                },
            ],
        }),
    );
    assert_call_round_trip(
        call,
        json!({
            "id": CALL_ID,
            "name": "edit",
            "arguments": {
                "path": "Documents/notes.txt",
                "edits": [
                    { "old_text": "draft", "new_text": "ready", "replace_all": false },
                    { "old_text": "ready", "new_text": "published", "replace_all": true }
                ]
            }
        }),
    );
}

#[test]
fn write_call_preserves_empty_file_content() {
    let call = Call::new(
        CALL_ID,
        Operation::Write(WriteArgs {
            path: "Documents/empty.txt".into(),
            content: String::new(),
        }),
    );
    assert_call_round_trip(
        call,
        json!({
            "id": CALL_ID,
            "name": "write",
            "arguments": { "path": "Documents/empty.txt", "content": "" }
        }),
    );
}

#[test]
fn shell_call_preserves_native_consent_metadata_and_confirmation_challenge() {
    let confirmation = Uuid::from_u128(4);
    let mut call = Call::new(
        CALL_ID,
        Operation::Shell(ShellArgs {
            command: "pwd".into(),
            cwd: Some("Documents".into()),
            timeout_secs: Some(10),
        }),
    );
    assert!(!call.requires_native_approval());
    call.approval = Approval::OutcomeUnknown { confirmation };
    assert!(call.requires_native_approval());
    call.approval = Approval::Ordinary;
    call.credential_detail = Some(CredentialDetail {
        credential_labels: vec!["First credential".into(), "Second credential".into()],
        field_names: vec!["token".into(), "username".into()],
        plaintext_command_access: true,
    });
    assert!(call.requires_native_approval());
    call.approval = Approval::OutcomeUnknown { confirmation };
    assert_call_round_trip(
        call,
        json!({
            "id": CALL_ID,
            "name": "shell",
            "arguments": { "command": "pwd", "cwd": "Documents", "timeout_secs": 10 },
            "credentialDetail": {
                "credentialLabels": ["First credential", "Second credential"],
                "fieldNames": ["token", "username"],
                "plaintextCommandAccess": true
            },
            "outcomeUnknown": true,
            "confirmation": confirmation
        }),
    );
}
