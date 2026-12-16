//! Durable changes to a Bot's ongoing duties.

use schemars::JsonSchema;
use serde::Deserialize;

use crate::store::work::UserMessageSource;

pub const MAX_DUTIES_BYTES: usize = 8192;

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Add { text: String },
    Replace { passage: String, text: String },
    Remove { passage: String },
}

pub struct Update {
    pub changes: Vec<Change>,
    pub evidence: String,
    pub source: UserMessageSource,
}

impl Update {
    pub(crate) fn apply(&self, current: &str) -> Result<String, &'static str> {
        if self.changes.is_empty() {
            return Err("Provide at least one duty change.");
        }
        let mut edits = Vec::new();
        let mut additions = Vec::new();
        for change in &self.changes {
            let (passage, replacement) = match change {
                Change::Add { text } | Change::Replace { text, .. } if text.trim().is_empty() => {
                    return Err("Provide nonempty duty text or use remove.");
                }
                Change::Add { text } => {
                    additions.push(text);
                    continue;
                }
                Change::Replace { passage, text } => (passage, text.as_str()),
                Change::Remove { passage } => (passage, ""),
            };
            let start = current.find(passage).ok_or("Duty passage not found.")?;
            // Searching from both ends also catches overlapping occurrences, e.g. aa in aaa.
            if passage.is_empty() || current.rfind(passage) != Some(start) {
                return Err("Each duty passage must be nonempty and occur exactly once.");
            }
            edits.push((start, start + passage.len(), replacement));
        }

        edits.sort_unstable_by_key(|edit| edit.0);
        let mut duties = String::new();
        let mut cursor = 0;
        for (start, end, replacement) in edits {
            if start < cursor {
                return Err("Duty passages cannot overlap.");
            }
            duties.push_str(&current[cursor..start]);
            duties.push_str(replacement);
            cursor = end;
        }
        duties.push_str(&current[cursor..]);
        for text in additions {
            if !duties.is_empty() && !duties.ends_with('\n') {
                duties.push('\n');
            }
            duties.push_str(text);
        }
        if duties.len() > MAX_DUTIES_BYTES {
            return Err("Duties would exceed 8192 bytes. Ask the user what to remove.");
        }
        // Separators left after removing the last duty are not a duty.
        if duties.trim().is_empty() {
            duties.clear();
        }
        Ok(duties)
    }
}
