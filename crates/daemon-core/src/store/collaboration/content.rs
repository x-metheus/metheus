//! The only transferable model output is short prose. No markup, handles,
//! tables or verbatim excerpts. These checks cannot establish factual accuracy.
use super::*;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

static TRANSFER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ix)
        [\p{Cc}\p{Cf}\p{Zl}\p{Zp}\[\]{}<>`|/\\]
        | (?:^|[^\pL\pM\pN])www\.
        | \b(?:bearer|base64)\s+[a-z0-9+_-]+=* | \b(?:file|asset|attachment)-[a-z0-9_]{8,}
        | \b(?:https?|data|file|blob|asset|attachment|download|source|cite|sandbox|metheus|javascript|mailto)\s*:
        | \b(?:download|asset|file|attachment|access|api|bearer|token|handle|signature)(?:[_-]?(?:id|url|token|key|handle))?\s*[=:]
        | [a-z0-9_+-]{32,}
        # Allow a question ending in a dotted name but reject query data.
        | [a-z0-9_-]+\.[a-z]{2,} \? \S* [\pL\pN_~%=&+\#-]
        | (?:[a-z0-9+]{4}\s*){12,}={0,2}
    ").expect("valid transfer pattern")
});

const BULK: usize = 7;

/// Distinguish thousands grouping from compact CSV fields. A full row of
/// seven comma-delimited fields remains bulk even if every field happens
/// to be three digits. The caller has already isolated digits, dots and commas.
fn numeric_fields(value: &str) -> usize {
    let fields = 1 + value.matches(',').count();
    if fields == 1 || fields >= BULK {
        return fields;
    }
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let mut groups = whole.split(',');
    let grouped = groups
        .next()
        .is_some_and(|first| first.chars().count() <= 3)
        && groups.all(|group| group.chars().count() == 3)
        && !fraction.contains([',', '.']);
    if grouped { 1 } else { fields }
}

/// Seven consecutive values form a column even if formatting varies. A
/// repeated unit between numbers (on either side of the cell) is decoration,
/// while intervening prose breaks the run. Do not join parts of a date or ratio.
fn numeric_column(text: &str) -> bool {
    static VALUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\pN+(?:[.,]\pN+)*").expect("valid numeric value"));
    let mut end = 0;
    let mut run = 0;
    let mut plain = 0;
    let mut unit = "";
    for value in VALUE.find_iter(text) {
        let gap = &text[end..value.start()];
        let joined = matches!(gap, "-" | ":");
        if joined
            || !gap
                .chars()
                .all(|c| c.is_whitespace() || ",;，；+−-%％".contains(c))
        {
            plain = 0;
        }
        plain += numeric_fields(value.as_str());

        let between = gap.trim_matches(|c: char| !c.is_alphabetic());
        run = if end == 0 || joined {
            1
        } else if between == unit {
            run + 1
        } else {
            // The previous value and this one start a new pair.
            2
        };
        if run >= BULK || plain >= BULK {
            return true;
        }
        end = value.end();
        unit = between;
    }
    false
}

fn prose(text: &str, limit: usize) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= limit
        && !TRANSFER.is_match(text)
        && !numeric_column(text)
}

pub(in crate::store) fn safe_label(text: &str) -> bool {
    prose(text, 255)
}

const LIST_SEPARATORS: [char; 4] = [',', '，', ';', '；'];

pub(super) fn concise(text: &str) -> bool {
    prose(text, MAX_TASK_CHARS) && text.matches(LIST_SEPARATORS).count() < 16
}

use crate::store::knowledge::evidence::{Passage, PassageEvidence};

mod cells;

pub(super) fn copied<'a>(
    answer: &str,
    passages: impl Iterator<Item = &'a Passage> + Clone,
) -> CopyDecision {
    let mut unverifiable = false;
    for passage in passages {
        match &passage.evidence {
            PassageEvidence::Plain if copied_block(answer, &passage.text) => {
                return CopyDecision::Copied;
            }
            PassageEvidence::Unverifiable => unverifiable = true,
            PassageEvidence::TrustedCells {
                document_id,
                document_revision,
                cells,
            } if cells::copied_cells(answer, *document_id, *document_revision, cells) => {
                return CopyDecision::Copied;
            }
            PassageEvidence::Plain | PassageEvidence::TrustedCells { .. } => {}
        }
    }
    if unverifiable {
        CopyDecision::Unverifiable
    } else {
        CopyDecision::Allowed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CopyDecision {
    Allowed,
    Copied,
    Unverifiable,
}

/// Catch copied prose blocks. Structured evidence is checked by physical identity.
fn copied_block(answer: &str, passage: &str) -> bool {
    if answer.contains(passage.trim()) {
        return true;
    }
    let normalized = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<Vec<_>>()
    };
    let answer = normalized(answer);
    let passage = normalized(passage);
    const BLOCK: usize = 48;
    if passage.len() < BLOCK {
        return passage.len() >= 12 && answer.windows(passage.len()).any(|part| part == passage);
    }
    if answer.len() < BLOCK {
        return false;
    }
    let blocks: HashSet<_> = answer.windows(BLOCK).collect();
    passage.windows(BLOCK).any(|part| blocks.contains(part))
}

impl Answer {
    /// Apply the same bounds on settlement and delivery, including after restart.
    pub(super) fn verify(
        &mut self,
        tx: &Transaction<'_>,
        library: &mut Library,
        scope: &Scope,
        title: Option<&str>,
    ) -> Result<bool> {
        if !concise(&self.text) {
            return Ok(false);
        }
        let end = self.text.encode_utf16().count();
        for citation in &mut self.citations {
            citation.title = title
                .filter(|s| safe_label(s))
                .unwrap_or_default()
                .to_owned();
            if citation.after_utf16 as usize != end
                || citation
                    .locator
                    .section_path
                    .iter()
                    .chain(&citation.locator.sheet)
                    .any(|s| !safe_label(s))
            {
                return Ok(false);
            }
        }
        self.permits_text(tx, library, scope, &self.text)
    }

    /// Only the Daemon sees the cited passages, including when checking A's
    /// follow-up. The delivered answer and its citation offsets stay intact.
    pub(super) fn permits_text(
        &self,
        tx: &Transaction<'_>,
        library: &mut Library,
        scope: &Scope,
        text: &str,
    ) -> Result<bool> {
        let Some(source) = scope.source else {
            return Ok(self.citations.is_empty() && self.extraction_methods.is_empty());
        };
        if self.citations.is_empty() {
            return Ok(false);
        }
        let passages = crate::store::knowledge::LibraryEvidence::verified_passages(
            tx,
            library,
            scope.recipient,
            source.id,
            source.revision,
            &self.citations,
            &self.extraction_methods,
        )?;
        Ok(passages
            .is_some_and(|texts| matches!(copied(text, texts.iter()), CopyDecision::Allowed)))
    }
}
