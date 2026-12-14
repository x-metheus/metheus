//! Standalone Conversation event payloads shared by the Agent Daemon and clients.

use serde::Serialize;
use specta::Type;
use uuid::Uuid;

/// Set to `1` to receive one unnumbered `caught_up` event after Conversation replay.
pub const CATCH_UP_HEADER: &str = "x-metheus-catch-up";

/// Provisional text for a reply segment, sent as a delta or a reconnect snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReplyFragment {
    pub turn_id: Uuid,
    pub segment: u32,
    pub text: String,
}

impl ReplyFragment {
    pub const NAME: &str = "fragment";
    pub const SNAPSHOT_NAME: &str = "fragment_snapshot";

    #[must_use]
    pub const fn position(&self) -> ReplySegment {
        ReplySegment {
            turn_id: self.turn_id,
            segment: self.segment,
        }
    }
}

/// A discard closes provisional text through this segment of the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ReplySegment {
    pub turn_id: Uuid,
    pub segment: u32,
}

impl ReplySegment {
    pub const DISCARDED_NAME: &str = "fragment_discarded";
}

/// The custom phrase currently displayed for an interactive turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ActivityStatus {
    pub turn_id: Uuid,
    pub text: String,
}

/// A live phrase or a clear addressed to the turn that owned it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ActivityStatusUpdate {
    pub turn_id: Uuid,
    pub text: Option<String>,
}

impl ActivityStatusUpdate {
    pub const NAME: &str = "activity_status";
}

/// Why the Bot received the message without this attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub enum AttachmentWarningCode {
    #[serde(rename = "attachment_unavailable")]
    Unavailable,
    #[serde(rename = "attachment_format_unsupported")]
    FormatUnsupported,
    #[serde(rename = "attachment_model_unsupported")]
    ModelUnsupported,
}

/// A durable warning that does not add an item to the Conversation Timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentWarning {
    attachment_id: Uuid,
    code: AttachmentWarningCode,
    message: &'static str,
}

impl AttachmentWarning {
    pub const NAME: &str = "attachment_warning";

    #[must_use]
    pub const fn new(attachment_id: Uuid, code: AttachmentWarningCode) -> Self {
        let message = match code {
            AttachmentWarningCode::Unavailable => {
                "attachment content is missing, invalid, or exceeds its limits"
            }
            AttachmentWarningCode::FormatUnsupported => {
                "the daemon does not support this attachment format"
            }
            AttachmentWarningCode::ModelUnsupported => {
                "the selected model does not accept image attachments"
            }
        };
        Self {
            attachment_id,
            code,
            message,
        }
    }
}
