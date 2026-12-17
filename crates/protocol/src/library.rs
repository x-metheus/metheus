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

/// Physical page numbers are one-based. Whole-file consent is explicit.
#[derive(Clone, Debug, Default, Deserialize, Serialize, Type)]
#[serde(
    rename_all = "snake_case",
    tag = "kind",
    content = "value",
    deny_unknown_fields
)]
pub enum TranscriptionSelection {
    #[default]
    First,
    Current(u32),
    Pages(Vec<u32>),
    Whole,
}

impl TranscriptionSelection {
    pub fn pages(&self, total: u32) -> Option<Vec<u32>> {
        let mut pages = match self {
            Self::First => (1..=total.min(3)).collect(),
            Self::Current(page) => vec![*page],
            Self::Pages(pages) if pages.len() <= 20 => pages.clone(),
            Self::Whole if total <= 20 => (1..=total).collect(),
            _ => return None,
        };
        pages.sort_unstable();
        (!pages.is_empty()
            && pages[0] > 0
            && pages.last()? <= &total
            && pages.windows(2).all(|pair| pair[0] != pair[1]))
        .then_some(pages)
    }
}

/// A request can open the Daemon's manual approval. It cannot authorize a send.
#[derive(Clone, Debug, Deserialize, Serialize, Type)]
#[serde(deny_unknown_fields)]
pub struct TranscriptionRequest {
    #[specta(type = Number)]
    pub document_revision: i64,
    #[serde(default)]
    pub selection: TranscriptionSelection,
    /// An optional lower ceiling for this approval, including input and output.
    pub max_tokens: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize, Type)]
pub struct TranscriptionPlan {
    pub bot_id: Uuid,
    pub document_id: Uuid,
    #[specta(type = Number)]
    pub document_revision: i64,
    pub filename: String,
    pub provider: String,
    pub model: String,
    pub total_pages: u32,
    pub selected_pages: Vec<u32>,
    pub send_pages: Vec<u32>,
    pub retry_pages: Vec<u32>,
    pub cached_pages: Vec<u32>,
    pub max_tokens: u32,
    pub document_page_limit: u32,
    pub remaining_tokens: u32,
}

/// Reconnect by document. Published coverage survives a provider switch or restart.
#[derive(Debug, Serialize, Type)]
pub struct TranscriptionStatus {
    #[specta(type = Number)]
    pub document_revision: i64,
    pub total_pages: u32,
    pub active_requests: Vec<Uuid>,
    pub completed_pages: Vec<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcription_never_expands_a_page_request_or_silently_splits_consent() {
        use TranscriptionSelection::*;
        assert_eq!(First.pages(24), Some(vec![1, 2, 3]));
        assert_eq!(First.pages(1), Some(vec![1]));
        assert_eq!(Current(7).pages(8), Some(vec![7]));
        assert_eq!(Whole.pages(20).unwrap().len(), 20);
        assert_eq!(Whole.pages(21), None);
        for pages in [vec![], vec![0], vec![1, 1], vec![21], (1..=21).collect()] {
            assert_eq!(Pages(pages).pages(20), None);
        }
    }
}

/// Applied before ranking or paging a Bot's Library.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum LibraryFilter {
    #[default]
    All,
    Media,
    Files,
}

/// A navigation-only reference to a visible Bot and an optional eligible send.
/// Resolve the saved link again before navigating. It grants no document access.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SourceLink {
    pub id: Uuid,
    pub bot_id: Uuid,
    pub bot_name: String,
    #[specta(type = Option<Number>)]
    pub message_id: Option<i64>,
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
    Transcribe,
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
