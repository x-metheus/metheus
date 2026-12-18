use metheus_protocol::collaboration::{
    CollaborationAction, CollaborationDecision, CollaborationProgress, CollaborationSource,
};
use serde_json::{from_value, json};

#[test]
fn older_cards_remain_readable_without_display_metadata() {
    let source: CollaborationSource = from_value(json!({
        "documentId":"070a92eb-4746-44c1-a59a-7d6e00117381", "documentRevision":42
    }))
    .unwrap();
    assert_eq!(source.document_revision, 42);
    assert!(source.title.is_none());
    let result: CollaborationProgress = from_value(json!({
        "status":"completed", "text":"The count is uncertain.", "citations":[],
        "report":{"status":"queued"}
    }))
    .unwrap();
    let CollaborationProgress::Completed {
        extraction_methods, ..
    } = result
    else {
        panic!()
    };
    assert!(extraction_methods.is_empty());
}

#[test]
fn paired_decisions_bind_only_an_action_and_the_displayed_version() {
    for (name, action) in [
        ("approve", CollaborationAction::Approve),
        ("decline", CollaborationAction::Decline),
        ("cancel", CollaborationAction::Cancel),
        ("cancel_group", CollaborationAction::CancelGroup),
    ] {
        let decision: CollaborationDecision =
            from_value(json!({"version":7, "action":name})).unwrap();
        assert_eq!(decision.action, action);
        assert_eq!(decision.version, 7);
        let object_action = json!({"version":7,"action":{(name):null}});
        assert!(
            from_value::<CollaborationDecision>(object_action).is_err(),
            "{name}"
        );
    }
    for invalid in [
        json!([7, "approve"]),
        json!({"action":"approve"}),
        json!({"version":1, "action":"dispatch"}),
        json!({"version":1, "action":"cancel", "desktop":"spoof"}),
        json!({"version":1, "action":"approve", "scope":{}}),
        json!({"version":1, "action":"approve", "task":"changed"}),
    ] {
        assert!(from_value::<CollaborationDecision>(invalid).is_err());
    }
}
