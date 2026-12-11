use std::fmt;

/// Identifies an assistant entry within a live Conversation for reply settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReplyEntryId(pub(crate) u64);

impl ReplyEntryId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }
}

impl fmt::Display for ReplyEntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Committed events use this format as the SQLite idempotency key.
        write!(f, "m{}", self.0)
    }
}
