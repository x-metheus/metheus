//! Native HTTP and SSE wire types shared by the Agent Daemon and Target Device.
//!
//! The desktop reads these frames directly from the daemon. They have no WebView IPC bindings.

use std::{fmt, marker::PhantomData};

use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::ProblemBody;

/// Base path for the native Target Device tool channel.
pub const CHANNEL_PATH: &str = "/api/desktop-tools";

/// Header carrying the paired device's native credential proof.
pub const NATIVE_CREDENTIAL_HEADER: &str = "x-metheus-native-credential";

/// Header set by the trusted TLS terminator for native credential delivery.
pub const TRUSTED_HTTPS_INGRESS_HEADER: &str = "x-metheus-desktop-https-ingress";

/// Header carrying the single confirmation challenge for an outcome-unknown repeat.
pub const NATIVE_CONFIRMATION_HEADER: &str = "x-metheus-native-confirmation";

/// Maximum JSON body size in bytes for an authorization response delivering credentials.
pub const MAX_CREDENTIAL_PAYLOAD_BYTES: usize = 512 * 1024;

/// Maximum JSON body size in bytes for a Target Device result POST.
pub const MAX_RESULT_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;

/// Query parameters sent when opening the native Target Device channel.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Presence {
    /// Operating system of the Target Device, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    /// Request credential delivery over an authenticated native HTTPS channel.
    #[serde(default)]
    pub credentials: bool,
}

/// Platforms advertised by a Target Device.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    /// Linux.
    Linux,
    /// macOS.
    MacOs,
    /// Windows.
    Windows,
}

/// Identifies the authenticated device and the session opened by the daemon.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Ready {
    /// Paired device ID.
    pub device: Uuid,
    /// Session ID used for authorization, result submission, and disconnect.
    pub session: Uuid,
}

impl Ready {
    /// SSE event name for the session's first frame.
    pub const EVENT: &str = "ready";
}

/// Cancels an outstanding call in the current session.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cancel {
    /// Call ID to cancel.
    pub id: Uuid,
}

impl Cancel {
    /// SSE event name for a call cancellation.
    pub const EVENT: &str = "cancel";
}

/// A typed tool call sent as the JSON body of a [`Request::EVENT`] frame.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    /// Identifier used to authorize, cancel, or report this call within its session.
    pub id: Uuid,
    /// Operation name and its typed arguments.
    #[serde(flatten)]
    pub operation: Operation,
    /// Credential metadata shown during native consent for a shell operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_detail: Option<CredentialDetail>,
    /// Additional confirmation required before repeating a call with an unknown outcome.
    #[serde(flatten)]
    pub approval: Approval,
}

impl Call {
    /// Creates an ordinary call without credential attachments.
    #[must_use]
    pub const fn new(id: Uuid, operation: Operation) -> Self {
        Self {
            id,
            operation,
            credential_detail: None,
            approval: Approval::Ordinary,
        }
    }
}

impl<'de> Deserialize<'de> for Call {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Request::deserialize(deserializer)? {
            Request::Call(call) => Ok(call),
            Request::Refused { message, .. } => Err(serde::de::Error::custom(message)),
        }
    }
}

/// The desktop's interpretation of a `request` event.
///
/// A malformed envelope fails deserialization and invalidates the event channel. A valid
/// envelope with invalid arguments or unusable credential metadata keeps the call ID so the
/// desktop can report a per-call refusal and keep the channel open.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(try_from = "Object<WireRequest>")]
pub enum Request {
    /// A decoded call ready for local validation and approval.
    Call(Call),
    /// A call that the desktop should refuse before seeking approval.
    Refused {
        /// Identifier to use when submitting the refusal.
        id: Uuid,
        /// Reason safe to return to the daemon.
        message: String,
    },
}

impl Request {
    /// SSE event name for a new call.
    pub const EVENT: &str = "request";

    /// Call ID used for cancellation or result submission.
    #[must_use]
    pub const fn id(&self) -> Uuid {
        match self {
            Self::Call(call) => call.id,
            Self::Refused { id, .. } => *id,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireRequest {
    id: Uuid,
    name: OperationName,
    // Keep the JSON intact until decoding the specific arguments so Serde still sees
    // duplicate fields and an argument error cannot discard the call ID.
    arguments: Box<RawValue>,
    credential_detail: Option<Object<CredentialDetail>>,
    #[serde(default)]
    outcome_unknown: bool,
    confirmation: Option<Uuid>,
}

impl TryFrom<Object<WireRequest>> for Request {
    type Error = &'static str;

    fn try_from(Object(wire): Object<WireRequest>) -> Result<Self, Self::Error> {
        let approval = match (wire.outcome_unknown, wire.confirmation) {
            (false, None) => Approval::Ordinary,
            (true, Some(confirmation)) => Approval::OutcomeUnknown { confirmation },
            _ => return Err("invalid desktop approval challenge"),
        };
        let Ok(operation) = wire.name.decode(&wire.arguments) else {
            return Ok(Self::Refused {
                id: wire.id,
                message: "Invalid desktop tool arguments.".into(),
            });
        };
        let credential_detail = wire.credential_detail.map(|Object(detail)| detail);
        if credential_detail
            .as_ref()
            .is_some_and(|detail| !matches!(operation, Operation::Shell(_)) || !detail.is_usable())
        {
            return Ok(Self::Refused {
                id: wire.id,
                message: "The credential attachment is missing its approval details.".into(),
            });
        }
        Ok(Self::Call(Call {
            id: wire.id,
            operation,
            credential_detail,
            approval,
        }))
    }
}

// Serde allows positional arrays for derived structs. Native call objects need field names.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

/// An operation and the arguments specific to it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "name",
    content = "arguments",
    rename_all = "lowercase",
    deny_unknown_fields
)]
pub enum Operation {
    /// Read text or an image from a file.
    Read(ReadArgs),
    /// Apply ordered text replacements to a file.
    Edit(EditArgs),
    /// Write the full contents of a file.
    Write(WriteArgs),
    /// Run a command in the Target Device's native shell.
    Shell(ShellArgs),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum OperationName {
    Read,
    Edit,
    Write,
    Shell,
}

impl OperationName {
    fn decode(self, arguments: &RawValue) -> serde_json::Result<Operation> {
        let json = arguments.get();
        match self {
            Self::Read => serde_json::from_str(json).map(|Object(args)| Operation::Read(args)),
            Self::Edit => serde_json::from_str(json).map(|Object(args)| Operation::Edit(args)),
            Self::Write => serde_json::from_str(json).map(|Object(args)| Operation::Write(args)),
            Self::Shell => serde_json::from_str(json).map(|Object(args)| Operation::Shell(args)),
        }
    }
}

/// Arguments for reading text or an image from a file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    /// File path on the Target Device.
    pub path: String,
    /// First text line to read, counting from one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Maximum number of text lines to read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

/// Arguments for applying text replacements to a file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    /// File path on the Target Device.
    pub path: String,
    /// Replacements applied in order to the result of the preceding replacement.
    pub edits: Vec<Replacement>,
}

/// One text replacement in an edit call.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Replacement {
    /// Existing text to match.
    pub old_text: String,
    /// Text inserted in its place.
    pub new_text: String,
    /// Whether to replace every match. Defaults to a single match.
    #[serde(default)]
    pub replace_all: bool,
}

/// Arguments for writing the full contents of a file.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WriteArgs {
    /// File path on the Target Device.
    pub path: String,
    /// New file contents.
    pub content: String,
}

/// Arguments for running a command in the Target Device's native shell.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShellArgs {
    /// Command line for the Target Device's shell.
    pub command: String,
    /// Requested working directory. The desktop requires a directory before approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Requested timeout in seconds, subject to the desktop's execution limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

/// Additional approval required before a Target Device tool may run.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(into = "ApprovalFields")]
pub enum Approval {
    /// Local approval for an ordinary tool call.
    #[default]
    Ordinary,
    /// Explicit confirmation to repeat a call whose outcome is unknown.
    OutcomeUnknown {
        /// Challenge that must accompany the authorization request.
        confirmation: Uuid,
    },
}

impl Approval {
    /// Confirmation challenge to send when authorizing this call.
    #[must_use]
    pub const fn confirmation(self) -> Option<Uuid> {
        match self {
            Self::Ordinary => None,
            Self::OutcomeUnknown { confirmation } => Some(confirmation),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome_unknown: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmation: Option<Uuid>,
}

impl From<Approval> for ApprovalFields {
    fn from(approval: Approval) -> Self {
        match approval {
            Approval::Ordinary => Self {
                outcome_unknown: None,
                confirmation: None,
            },
            Approval::OutcomeUnknown { confirmation } => Self {
                outcome_unknown: Some(true),
                confirmation: Some(confirmation),
            },
        }
    }
}

/// Credential attachment metadata shown before authorization delivers any secret values.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialDetail {
    /// Credential labels in delivery order.
    pub credential_labels: Vec<String>,
    /// Credential field names, in the same order as the labels.
    pub field_names: Vec<String>,
    /// Whether the approved shell command can read the credential values in plaintext.
    pub plaintext_command_access: bool,
}

impl CredentialDetail {
    fn is_usable(&self) -> bool {
        self.plaintext_command_access
            && !self.field_names.is_empty()
            && self.field_names.len() == self.credential_labels.len()
    }
}

/// The status and body of a native tool authorization response.
#[derive(Debug)]
pub enum AuthorizationResponse {
    /// `204 No Content` for an approved call without credentials.
    Authorized,
    /// `200 OK` with a JSON array of plaintext values in attachment order.
    Credentials(CredentialPayload),
    /// `404 Not Found` for a missing or stale call, invalid proof, or invalid challenge.
    Unavailable,
    /// `409 Conflict` when a credential changed or the call no longer passes its dispatch guard.
    Conflict,
    /// `503 Service Unavailable` with a coded Vault problem. The daemon fails the pending
    /// dispatch and releases no credential values.
    VaultProtection(ProblemBody),
}

impl AuthorizationResponse {
    /// HTTP status code that carries this outcome.
    #[must_use]
    pub const fn status_code(&self) -> u16 {
        match self {
            Self::Authorized => 204,
            Self::Credentials(_) => 200,
            Self::Unavailable => 404,
            Self::Conflict => 409,
            Self::VaultProtection(_) => 503,
        }
    }
}

/// Ordered credentials delivered after successful native consent over trusted HTTPS.
///
/// Values are zeroized on drop. The desktop checks the count against the approved call
/// before using the payload.
#[derive(Deserialize, Serialize)]
#[serde(transparent)]
pub struct CredentialPayload(Vec<Zeroizing<String>>);

impl CredentialPayload {
    /// Wraps credential values in the same order as the approved field names.
    #[must_use]
    pub const fn new(values: Vec<Zeroizing<String>>) -> Self {
        Self(values)
    }

    /// Returns the zeroizing values in their original order.
    #[must_use]
    pub fn into_values(self) -> Vec<Zeroizing<String>> {
        self.0
    }
}

impl fmt::Debug for CredentialPayload {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CredentialPayload")
            .finish_non_exhaustive()
    }
}

/// Result submitted by the Target Device for one tool call.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Execution {
    /// The authorized operation completed and returned content.
    Completed {
        /// Ordered output items from the tool.
        output: CompletedOutput,
    },
    /// Local consent was denied.
    Denied {},
    /// The desktop declined to execute the call.
    Refused {
        /// Reason execution was refused.
        message: String,
    },
    /// The authorized operation failed to complete.
    Failed {
        /// Execution failure reported by the desktop.
        message: String,
    },
}

/// One text or image item returned by a completed operation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContentItem {
    /// Text returned by the tool.
    Text {
        /// Text content.
        text: String,
    },
    /// Inline image returned by the tool.
    Image {
        /// Verified image MIME type, such as `image/png`.
        mime_type: String,
        /// Base64-encoded image bytes.
        data: String,
    },
}

/// A non-empty array of content items in the order returned by the tool.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "Vec<ContentItem>")]
pub struct CompletedOutput(Vec<ContentItem>);

impl CompletedOutput {
    /// Borrows the output items in their original order.
    #[must_use]
    pub fn as_slice(&self) -> &[ContentItem] {
        &self.0
    }

    /// Returns the output items in their original order.
    #[must_use]
    pub fn into_items(self) -> Vec<ContentItem> {
        self.0
    }
}

impl From<ContentItem> for CompletedOutput {
    fn from(item: ContentItem) -> Self {
        Self(vec![item])
    }
}

impl TryFrom<Vec<ContentItem>> for CompletedOutput {
    type Error = EmptyOutput;

    fn try_from(items: Vec<ContentItem>) -> Result<Self, Self::Error> {
        if items.is_empty() {
            return Err(EmptyOutput);
        }
        Ok(Self(items))
    }
}

/// An attempt to create a completed result with zero content items.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmptyOutput;

impl fmt::Display for EmptyOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("completed output must contain at least one item")
    }
}

impl std::error::Error for EmptyOutput {}
