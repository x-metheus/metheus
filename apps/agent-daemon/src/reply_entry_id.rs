use std::fmt;

/// Identifies an assistant entry within a live Conversation for reply settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ReplyEntryId(pub(crate) u64);

impl fmt::Display for ReplyEntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Committed events use this format as the SQLite idempotency key.
        write!(f, "m{}", self.0)
    }
}
