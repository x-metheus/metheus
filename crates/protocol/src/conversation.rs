//! Standalone Conversation event payloads shared by the Agent Daemon and clients.

use serde::Serialize;
use specta::Type;
use uuid::Uuid;

/// Set to `1` to receive one unnumbered `caught_up` event after Conversation replay.
pub const CATCH_UP_HEADER: &str = "x-metheus-catch-up";

/// Paired clients opt into initial and changed previews on the workspace stream.
pub const PREVIEWS_HEADER: &str = "x-metheus-conversation-previews";

/// Authored messages still awaiting first dispatch after the daemon's grace period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatWait {
    pub oldest_message_id: i64,
    pub latest_message_id: i64,
    pub message_count: usize,
    pub pending_since_ms: i64,
    pub root_turn_id: Option<Uuid>,
    pub root_blockers: Vec<RootBlockingRequest>,
}

impl ChatWait {
    pub const NAME: &str = "chat_wait";
}

/// A direct foreground tool request that requires human action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct RootBlockingRequest {
    pub kind: RootBlockerKind,
    pub request_id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RootBlockerKind {
    Approval,
    CredentialRequest,
    ComputerHelp,
}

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

/// Localizable description of an interactive root's current step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Thinking,
    Searching,
    Reading,
    Writing,
    RunningCommand,
    UsingComputer,
    UsingApp,
    ContactingService,
    Delegating,
}

/// A snapshot step without a custom phrase. Protocol 15 requires text on ActivityStatus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ActivityStep {
    pub turn_id: Uuid,
    pub kind: ActivityKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

/// The custom phrase currently displayed for an interactive turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ActivityStatus {
    pub turn_id: Uuid,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ActivityKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

/// A live step, or a turn-addressed clear when both kind and text are absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ActivityStatusUpdate {
    pub turn_id: Uuid,
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ActivityKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

impl ActivityStatusUpdate {
    pub const NAME: &str = "activity_status";
}

#[test]
fn kind_only_status_keeps_protocol_15_null_text_and_clear_address() {
    let turn_id = Uuid::nil();
    let mut update = ActivityStatusUpdate {
        turn_id,
        text: None,
        kind: Some(ActivityKind::RunningCommand),
        app: None,
    };
    assert_eq!(
        serde_json::to_value(&update).unwrap(),
        serde_json::json!({"turnId":turn_id,"text":null,"kind":"running_command"})
    );
    update.kind = None;
    assert_eq!(
        serde_json::to_value(update).unwrap(),
        serde_json::json!({"turnId":turn_id,"text":null})
    );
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
