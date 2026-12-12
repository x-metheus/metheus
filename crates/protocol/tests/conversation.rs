use metheus_protocol::conversation::{
    AttachmentWarning, AttachmentWarningCode, ReplyFragment, ReplySegment,
};
use serde_json::json;
use uuid::Uuid;

#[test]
fn a_fragment_snapshot_and_discard_address_the_same_reply_segment() {
    let turn_id = Uuid::from_u128(17);
    let fragment = ReplyFragment {
        turn_id,
        segment: 2,
        text: "Partial".into(),
    };
    assert_eq!(ReplyFragment::NAME, "fragment");
    assert_eq!(ReplyFragment::SNAPSHOT_NAME, "fragment_snapshot");
    assert_eq!(ReplySegment::DISCARDED_NAME, "fragment_discarded");
    assert_eq!(
        serde_json::to_value(&fragment).unwrap(),
        json!({"turnId": turn_id, "segment": 2, "text": "Partial"})
    );
    assert_eq!(
        serde_json::to_value(fragment.position()).unwrap(),
        json!({"turnId": turn_id, "segment": 2})
    );
}

#[test]
fn attachment_warnings_identify_the_attachment_and_explain_why_it_was_skipped() {
    let id = Uuid::from_u128(42);
    assert_eq!(AttachmentWarning::NAME, "attachment_warning");
    for (reason, code, message) in [
        (
            AttachmentWarningCode::Unavailable,
            "attachment_unavailable",
            "attachment content is missing, invalid, or exceeds its limits",
        ),
        (
            AttachmentWarningCode::FormatUnsupported,
            "attachment_format_unsupported",
            "the daemon does not support this attachment format",
        ),
        (
            AttachmentWarningCode::ModelUnsupported,
            "attachment_model_unsupported",
            "the selected model does not accept image attachments",
        ),
    ] {
        assert_eq!(
            serde_json::to_value(AttachmentWarning::new(id, reason)).unwrap(),
            json!({"attachmentId": id, "code": code, "message": message})
        );
    }
}
