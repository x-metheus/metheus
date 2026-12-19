//! The only transferable model output is short prose. No markup, handles,
//! tables or verbatim excerpts. These checks cannot establish factual accuracy.
use super::*;
use crate::store::knowledge::markdown;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

static TRANSFER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ix)
        [\p{Cc}\p{Cf}\p{Zl}\p{Zp}\[\]{}<>`|\\]
        # Explicit roots and dot segments. A bare leading slash begins a
        # path at a prose boundary, including Unicode quotes and punctuation.
        | :/ | ~/ | \.{1,2}/ | (?:^|[^\pL\pM\pN])(?:/\S|www\.)
        # A numeric suffix needs a letter in the same token, so decimal
        # ratios and dates are not mistaken for filenames.
        | / [^/\s]* \pL [^/\s]* \. \pN
        | \b(?:bearer|base64)\s+[a-z0-9/+_-]+=* | \b(?:file|asset|attachment)-[a-z0-9_]{8,}
        | \b(?:https?|data|file|blob|asset|attachment|download|source|cite|sandbox|metheus|javascript|mailto)\s*:
        | \b(?:download|asset|file|attachment|access|api|bearer|token|handle|signature)(?:[_-]?(?:id|url|token|key|handle))?\s*[=:]
        | [a-z0-9_+-]{32,}
        # A dotted name can end a question. Require a path or query data
        # for a scheme-less link, even when the query has no equals sign.
        | [a-z0-9_-]+\.[a-z]{2,} (?: / | \? \S* [\pL\pN_~%=/&+\#-] )
        | (?:[a-z0-9+/]{4}\s*){12,}={0,2}
    ").expect("valid transfer pattern")
});

/// Workspace path components can include spaces. Only separate a slash
/// expression from a later, independently delimited mention of the exact
/// selected title. Inspect other suffixes even when that title is present.
fn relative_file(text: &str, title: Option<&str>) -> bool {
    static SUFFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\.\pL").expect("valid filename suffix"));

    let Some(slash) = text.find('/') else {
        return false;
    };
    if !SUFFIX.is_match(&text[slash..]) {
        return false;
    }
    let Some(name) = title.filter(|s| !s.is_empty()) else {
        return true;
    };
    let Some(start) = text[slash..].find(name).map(|offset| slash + offset) else {
        return true;
    };
    let before = &text[..start];
    let after = &text[start + name.len()..];
    if SUFFIX.is_match(&before[slash..]) || SUFFIX.is_match(after) {
        return true;
    }
    !separate_title(before, after)
}

/// Check both ends of the selected title. Quotes must enclose the title
/// itself, and a closing quote cannot hide an attached query or extension.
fn separate_title(before: &str, after: &str) -> bool {
    const QUOTES: &[(char, char)] = &[
        ('"', '"'),
        ('\'', '\''),
        ('“', '”'),
        ('‘', '’'),
        ('«', '»'),
        ('‹', '›'),
        ('「', '」'),
        ('『', '』'),
        ('《', '》'),
    ];
    static END: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:$|\s|[\p{Terminal_Punctuation}&&[^.?]]|[.?](?:$|\s))")
            .expect("valid title boundary")
    });
    for &(open, close) in QUOTES {
        if let Some(prefix) = before.strip_suffix(open) {
            return after.strip_prefix(close).is_some_and(|s| END.is_match(s))
                && slash_expressions(prefix);
        }
    }
    END.is_match(after) && slash_expressions(before) && bare_title_boundary(before)
}

const CLAUSE_BREAK: &[char] = &[
    '(', ')', ',', ';', ':', '?', '!', '（', '）', '，', '；', '：', '？', '！', '。', '、',
];

/// Check every slash token, even before a quoted title or earlier clause break.
/// A choice has two words. Only numeric dates can have a third operand.
fn slash_expressions(prefix: &str) -> bool {
    static EXPRESSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:\pN+(?:/\pN+){1,2}|\pL[\pL\pM]*/\pL[\pL\pM]*)$")
            .expect("valid slash expression")
    });
    prefix
        .split(CLAUSE_BREAK)
        .flat_map(str::split_whitespace)
        .filter(|word| word.contains('/'))
        .all(|word| EXPRESSION.is_match(word))
}

/// In the same clause, a bare title needs an introducing word of its own.
/// A choice also needs a distinct following word. A numeric date or ratio
/// already has its own structure. Punctuation fragments cannot stand in for words.
fn bare_title_boundary(prefix: &str) -> bool {
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\pL[\pL\pM]*$").expect("valid prose word"));
    if !prefix.ends_with(char::is_whitespace) && !prefix.ends_with(CLAUSE_BREAK) {
        return false;
    }
    let clause = prefix.rsplit(CLAUSE_BREAK).next().unwrap_or_default();
    let Some((_, tail)) = clause.rsplit_once('/') else {
        return true;
    };
    let mut words = tail.split_whitespace();
    let Some(operand) = words.next() else {
        return false;
    };
    let title_context = words.next_back().is_some_and(|word| WORD.is_match(word));
    let choice_context = operand.starts_with(char::is_numeric)
        || words.next().is_some_and(|word| WORD.is_match(word));
    title_context && choice_context && words.all(|word| WORD.is_match(word))
}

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
        let joined = gap.contains('/') || matches!(gap, "-" | ":");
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

fn prose(text: &str, limit: usize, title: Option<&str>) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= limit
        && !TRANSFER.is_match(text)
        && !relative_file(text, title)
        && !numeric_column(text)
}

pub(in crate::store) fn safe_label(text: &str) -> bool {
    prose(text, 255, None)
}

pub(super) fn concise(text: &str, title: Option<&str>) -> bool {
    prose(text, MAX_TASK_CHARS, title) && text.matches([',', '，', ';', '；']).count() < 16
}

/// Accumulate matches across the whole evidence set. Keep only the longest
/// complete cell at each answer position so a date or multi-word name cannot
/// also contribute its component words. Space is bounded by the short answer.
pub(super) fn copied<'a>(answer: &str, passages: impl IntoIterator<Item = &'a str>) -> bool {
    fn words(text: &str) -> Vec<&str> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect()
    }

    let lower = answer.to_lowercase();
    let tokens = words(&lower);
    let mut longest = vec![0; tokens.len()];
    for passage in passages {
        if copied_block(answer, passage) {
            return true;
        }
        if tokens.len() < BULK || !passage.contains('|') {
            continue;
        }
        markdown::table_values(passage, |value| {
            let value = value.to_lowercase();
            let cell = words(&value);
            if !cell.is_empty() {
                for (length, part) in longest.iter_mut().zip(tokens.windows(cell.len())) {
                    if part == cell {
                        *length = cell.len().max(*length);
                    }
                }
            }
        });
    }
    let mut distinct = HashSet::new();
    let mut index = 0;
    while index < tokens.len() {
        let length = longest[index];
        if length > 0 {
            distinct.insert(&tokens[index..index + length]);
            if distinct.len() >= BULK {
                return true;
            }
        }
        index += length.max(1);
    }
    false
}

/// Catch copied blocks even when whitespace and punctuation have changed.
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
        if !concise(&self.text, title) {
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
        let passages = crate::store::knowledge::LibraryEvidence::verified_passages(
            tx,
            library,
            scope.recipient,
            source.id,
            source.revision,
            &self.citations,
            &self.extraction_methods,
        )?;
        Ok(passages.is_some_and(|texts| !copied(&self.text, texts.iter().map(String::as_str))))
    }
}
