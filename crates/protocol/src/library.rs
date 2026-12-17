//! Bot Library query responses and Conversation Sync invalidation payload.

use serde::{Deserialize, Serialize};
use specta::Type;
use specta_typescript::Number;
use uuid::Uuid;

/// Destination of a raw request body sent to `POST /bots/{bot}/uploads`.
/// Send a UUID `Idempotency-Key` and the UTF-8 basename encoded as unpadded
/// base64url in `X-Metheus-Filename`. Content-Type may be application/octet-stream.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum UploadTarget {
    Chat,
    Library,
}

/// A chat upload has no document until message submission. Retry returns the same IDs.
#[derive(Debug, Deserialize, Serialize, Type)]
pub struct UploadReceipt {
    pub asset_id: Uuid,
    pub document_id: Option<Uuid>,
    pub filename: String,
    pub media_type: String,
    pub byte_size: u32,
}

pub const MAX_DOCUMENT_BYTES: usize = 25 * 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Applied before ranking or paging a Bot's Library.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum LibraryFilter {
    #[default]
    All,
    Media,
    Files,
}

/// A reference to evidence retrieved in this reply's turn. Recheck Bot access and
/// the exact revision before opening. The reference conveys no file access.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCitation {
    /// Insert the citation immediately after this many UTF-16 units of message text.
    pub after_utf16: u32,
    pub bot_id: Uuid,
    pub document_id: Uuid,
    #[specta(type = Number)]
    pub document_revision: i64,
    pub title: String,
    pub locator: LibraryLocator,
}

/// The most specific available location. Page, slide and row numbers are one-based.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryLocator {
    /// Zero-based. Structured range reads can have no indexed chunk.
    pub chunk_index: Option<u32>,
    pub section_path: Option<String>,
    pub page_number: Option<u32>,
    pub slide_number: Option<u32>,
    pub sheet: Option<String>,
    pub row_start: Option<u32>,
    pub row_end: Option<u32>,
    /// A1-style range on `sheet` for verified cell evidence.
    pub cell_range: Option<String>,
}

/// Operations supported by the current source, independent of indexing progress.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum LibraryAction {
    Preview,
    Open,
    Disconnect,
    Remove,
}

/// Public metadata only. Asset paths, content hashes and Workspace authorization stay private.
#[derive(Debug, Serialize, Type)]
pub struct LibraryItem {
    pub document_id: Uuid,
    #[specta(type = Number)]
    pub document_revision: i64,
    pub title: String,
    pub kind: String,
    pub caption: Option<String>,
    pub filename: Option<String>,
    pub source_uri: Option<String>,
    pub origin: String,
    pub storage_mode: String,
    pub asset_id: Option<Uuid>,
    pub media_type: Option<String>,
    #[specta(type = Option<Number>)]
    pub byte_size: Option<i64>,
    /// Unix milliseconds.
    #[specta(type = Number)]
    pub created_at: i64,
    /// Creation time with its saved or Daemon host offset (RFC 3339).
    pub created_local: String,
    /// Unix milliseconds.
    #[specta(type = Number)]
    pub updated_at: i64,
    pub source_status: String,
    pub parse_status: &'static str,
    pub ocr_status: String,
    pub embed_status: String,
    pub available_actions: Vec<LibraryAction>,
}

/// The authoritative revision and a single page of visible documents.
#[derive(Debug, Serialize, Type)]
pub struct LibraryPage {
    pub bot_id: Uuid,
    #[specta(type = Number)]
    pub library_revision: i64,
    /// Current time in the same calendar as `created_local` (RFC 3339).
    pub local_now: String,
    pub items: Vec<LibraryItem>,
    pub next_cursor: Option<String>,
    /// Only present for a text search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<crate::SearchMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

/// A single visible document at the returned Library revision.
#[derive(Debug, Serialize, Type)]
pub struct LibraryMetadata {
    pub bot_id: Uuid,
    #[specta(type = Number)]
    pub library_revision: i64,
    pub item: LibraryItem,
}

/// Invalidate the matching Bot's Library after a committed mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Type)]
pub struct LibraryChanged {
    pub bot_id: Uuid,
    #[specta(type = Number)]
    pub library_revision: i64,
}

impl LibraryChanged {
    pub const NAME: &str = "library_changed";
}
