use metheus_protocol::conversation::{AttachmentWarning, AttachmentWarningCode};
use serde_json::json;
use uuid::Uuid;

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
