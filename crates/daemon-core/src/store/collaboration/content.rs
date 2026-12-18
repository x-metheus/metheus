//! The only transferable model output is short prose. No markup, handles,
//! tables or verbatim excerpts. These checks cannot establish factual accuracy.
use super::*;
use regex::Regex;
use std::sync::LazyLock;

static TRANSFER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ix)
        [\p{Cc}\p{Cf}\p{Zl}\p{Zp}\[\]{}<>`|\\]
        # Explicit roots and dot segments. A bare leading slash begins a
        # path at a prose boundary, including Unicode quotes and punctuation.
        | :/ | ~/ | \.{1,2}/ | (?:^|[^\pL\pM\pN])(?:/\S|www\.)
        # A file component after a slash, including dotfiles. Require a
        # letter in the stem or suffix so dates and decimal ratios survive.
        | / [\pL\pM\pN_.+~-]* (?: \. \pL | \pL [\pL\pM\pN_.+~-]* \. \pN )
        | \b(?:bearer|base64)\s+[a-z0-9/+_-]+=* | \b(?:file|asset|attachment)-[a-z0-9_]{8,}
        | \b(?:https?|data|file|blob|asset|attachment|download|source|cite|sandbox|metheus|javascript|mailto)\s*:
        | \b(?:download|asset|file|attachment|access|api|bearer|token|handle|signature)(?:[_-]?(?:id|url|token|key|handle))?\s*[=:]
        | [a-z0-9_+-]{32,} | [a-z0-9_-]+\.[a-z]{2,}[/\?]
        | (?:[a-z0-9+/]{4}\s*){12,}={0,2}
        # Seven consecutive numeric cells. In verbose mode a literal space
        # disappears even inside a character class. Match Unicode whitespace.
        | (?: [+−-]? [.,]? \pN+ (?:[.,]\pN+)* [%％]?
              (?: \s* [,;，；] \s* | \s+ )
          ){6,} [+−-]? [.,]? \pN
    ").expect("valid transfer pattern")
});

pub(in crate::store) fn safe_label(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= 255 && !TRANSFER.is_match(text)
}

pub(super) fn concise(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= MAX_TASK_CHARS
        && !TRANSFER.is_match(text)
        && text.matches([',', '，', ';', '；']).count() < 16
}

/// Catch copied blocks even when whitespace and punctuation have changed.
pub(super) fn copied(answer: &str, passage: &str) -> bool {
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
    let blocks: std::collections::HashSet<_> = answer.windows(BLOCK).collect();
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
        let Some(source) = scope.source else {
            return Ok(self.citations.is_empty() && self.extraction_methods.is_empty());
        };
        if self.citations.is_empty() {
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
        crate::store::knowledge::LibraryEvidence::verify_passages(
            tx,
            library,
            scope.recipient,
            source.id,
            source.revision,
            &self.citations,
            &self.extraction_methods,
        )
    }
}
