use metheus_protocol::collaboration::{CollaborationAction, CollaborationDecision};
use serde_json::{from_value, json};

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
    }
    for invalid in [
        json!({"action":"approve"}),
        json!({"version":1, "action":"dispatch"}),
        json!({"version":1, "action":"cancel", "desktop":"spoof"}),
        json!({"version":1, "action":"approve", "scope":{}}),
        json!({"version":1, "action":"approve", "task":"changed"}),
    ] {
        assert!(from_value::<CollaborationDecision>(invalid).is_err());
    }
}
