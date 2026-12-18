//! Paired desktop contract. Neither a request's scope nor the deciding device
//! can be supplied by a client.

use serde::{Deserialize, Serialize};
use specta::Type;
use specta_typescript::Number;
use uuid::Uuid;

use crate::library::LibraryCitation;

/// A native timeline item. Only delivered results can contain an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct Collaboration {
    pub id: Uuid,
    #[specta(type = Number)]
    pub version: i64,
    pub direction: CollaborationDirection,
    /// The originating Bot and sole destination for the response.
    pub sender: Uuid,
    pub recipient: Uuid,
    /// Groups requests made under the same instruction.
    #[specta(type = Number)]
    pub originating_message: i64,
    pub task: String,
    pub output: CollaborationOutput,
    pub source: Option<CollaborationSource>,
    /// The participant or authorized source is gone. Disable navigation and
    /// show an unavailable reference even when its private details were erased.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub references_unavailable: bool,
    pub budget: CollaborationBudget,
    /// Unix milliseconds, absent until dispatch.
    #[specta(type = Option<Number>)]
    pub deadline: Option<i64>,
    pub progress: CollaborationProgress,
}

/// Relative to the current Conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CollaborationDirection {
    Outgoing,
    Incoming,
}

/// Read-only result requested of the recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CollaborationOutput {
    Answer,
    Summary,
}

/// A revision in the recipient's Library. Confers no access.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CollaborationSource {
    /// Observed public title. Use the stable identity when unavailable.
    pub title: Option<String>,
    pub document_id: Uuid,
    #[specta(type = Number)]
    pub document_revision: i64,
}

/// Authorized ceilings per target, including queue time after dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CollaborationBudget {
    pub duration_ms: u32,
    pub review: CollaborationLimit,
    pub answer: CollaborationLimit,
    pub report: CollaborationLimit,
}

/// Maximum calls and requested output per call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CollaborationLimit {
    pub calls: u32,
    pub output_tokens: u32,
}

/// How the cited passage was obtained. Unknown must be stated explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(remote = "Self", rename_all = "snake_case")]
pub enum CollaborationExtraction {
    Parser,
    OsOcr,
    Vlm,
    Unknown,
}

impl Serialize for CollaborationExtraction {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for CollaborationExtraction {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::IntoDeserializer;
        Self::deserialize(String::deserialize(deserializer)?.into_deserializer())
    }
}

/// The follow-up can fail independently of successful delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(remote = "Self", tag = "status", rename_all = "snake_case")]
pub enum CollaborationProgress {
    Reviewing,
    AwaitingApproval,
    Queued,
    Running,
    PendingDelivery,
    Completed {
        text: String,
        citations: Vec<LibraryCitation>,
        /// In citation order. Retained for uncertainty warnings when references
        /// become unavailable and citations are erased.
        extraction_methods: Vec<CollaborationExtraction>,
        report: CollaborationReport,
    },
    Stopped {
        reason: CollaborationReason,
    },
}

impl Serialize for CollaborationProgress {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for CollaborationProgress {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let progress = Self::deserialize(deserializer)?;
        if let Self::Completed {
            citations,
            extraction_methods,
            ..
        } = &progress
            && !citations.is_empty()
            && citations.len() != extraction_methods.len()
        {
            return Err(serde::de::Error::custom(
                "each citation requires an extraction method",
            ));
        }
        Ok(progress)
    }
}

/// Status of the originating Bot's follow-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CollaborationReport {
    Queued,
    Running,
    Reported,
    Stopped { reason: CollaborationReason },
}

/// Safe outcomes without provider, model or credential details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CollaborationReason {
    Declined,
    Cancelled,
    TimedOut,
    SourceUnavailable,
    ModelChanged,
    Uncertain,
    Failed,
}

/// The only controls accepted on a native Collaboration Request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CollaborationAction {
    Approve,
    Decline,
    Cancel,
    CancelGroup,
}

/// The version comes from the displayed timeline item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
pub struct CollaborationDecision {
    #[specta(type = Number)]
    pub version: i64,
    pub action: CollaborationAction,
}

impl<'de> Deserialize<'de> for CollaborationDecision {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            version: i64,
            #[serde(deserialize_with = "crate::string_enum")]
            action: CollaborationAction,
        }

        let crate::Object(Fields { version, action }) = crate::Object::deserialize(deserializer)?;
        Ok(Self { version, action })
    }
}
