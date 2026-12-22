use metheus_protocol::collaboration::{
    CollaborationAction, CollaborationDecision, CollaborationProgress, CollaborationSource,
};
use serde_json::{from_value, json};

#[test]
fn source_identity_survives_a_withheld_title() {
    let source: CollaborationSource = from_value(json!({
        "documentId":"070a92eb-4746-44c1-a59a-7d6e00117381", "documentRevision":42, "title":null
    }))
    .unwrap();
    assert_eq!(source.document_revision, 42);
    assert!(source.title.is_none());
}

#[test]
fn completed_answers_require_one_explicit_method_per_live_citation() {
    let mut card = json!({
        "status":"completed", "text":"Check the count.", "report":{"status":"queued"},
        "citations":[{"botId":"2950be12-f4aa-4617-9fc1-10a6cd9631c4", "afterUtf16":16,
            "documentId":"070a92eb-4746-44c1-a59a-7d6e00117381", "documentRevision":42,
            "title":"Minutes", "locator":{"chunkIndex":0}}]
    });
    assert!(from_value::<CollaborationProgress>(card.clone()).is_err());
    for invalid in [
        json!([]),
        json!(["parser", "vlm"]),
        json!([" "]),
        json!([{"parser":null}]),
    ] {
        card["extraction_methods"] = invalid;
        assert!(
            from_value::<CollaborationProgress>(card.clone()).is_err(),
            "{card}"
        );
    }
    for method in ["unknown", "parser", "os_ocr", "vlm"] {
        card["extraction_methods"] = json!([method]);
        let decoded: CollaborationProgress = from_value(card.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(decoded).unwrap()["extraction_methods"],
            json!([method])
        );
    }
    // Retiring locators retains their extraction history. Document-free answers have neither.
    card["citations"] = json!([]);
    assert!(from_value::<CollaborationProgress>(card.clone()).is_ok());
    card["extraction_methods"] = json!([]);
    assert!(from_value::<CollaborationProgress>(card).is_ok());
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
