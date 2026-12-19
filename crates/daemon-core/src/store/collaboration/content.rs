//! The only transferable model output is short prose. No markup, handles,
//! tables or verbatim excerpts. These checks cannot establish factual accuracy.
use super::*;
use crate::store::knowledge::markdown;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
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

static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{Alphabetic}\pN]+").expect("word pattern"));

type Cell<'a> = &'a [&'a str];
type Counts<'a> = HashMap<Cell<'a>, usize>;

#[derive(Default)]
struct Table<'a> {
    head: Counts<'a>,
    columns: Vec<Vec<Option<Cell<'a>>>>,
}

/// An unmatched source cell prevents complete coverage. Each occurrence needs
/// a separate mention, even when the same value appears in multiple rows.
fn covered<'a>(mentions: &Counts<'a>, cells: impl Iterator<Item = Option<Cell<'a>>>) -> bool {
    let mut needed = Counts::new();
    let mut total = 0;
    for cell in cells {
        let Some(cell) = cell else { return false };
        let count = needed.entry(cell).or_default();
        *count += 1;
        if *count > mentions.get(cell).copied().unwrap_or_default() {
            return false;
        }
        total += 1;
    }
    total >= BULK
}

/// Each source occurrence can account for at most one output occurrence.
fn bulk_cells(mentions: &Counts<'_>, sources: &[&Counts<'_>]) -> bool {
    mentions
        .iter()
        .map(|(cell, n)| {
            let available = sources.iter().filter_map(|source| source.get(cell)).sum();
            (*n).min(available)
        })
        .sum::<usize>()
        >= BULK
}

struct CellMatches<'a> {
    text: &'a str,
    words: Vec<regex::Match<'a>>,
    tokens: &'a [&'a str],
    longest: Vec<usize>,
}

impl<'a> CellMatches<'a> {
    fn record(&mut self, value: &str, counts: &mut Counts<'a>) -> Option<Cell<'a>> {
        let value = value.to_lowercase();
        let cell: Vec<_> = WORD.find_iter(&value).map(|word| word.as_str()).collect();
        if cell.is_empty() {
            return None;
        }
        let mut matched = None;
        for (i, part) in self.tokens.windows(cell.len()).enumerate() {
            if part == cell {
                matched = Some(part);
                // Prefer a whole name within a list item over joining
                // neighboring items into another name.
                let rank = |len: usize| {
                    let text = &self.text[self.words[i].start()..self.words[i + len - 1].end()];
                    (!text.contains(LIST_SEPARATORS), len)
                };
                if self.longest[i] == 0 || rank(cell.len()) > rank(self.longest[i]) {
                    self.longest[i] = cell.len();
                }
            }
        }
        if let Some(part) = matched {
            *counts.entry(part).or_default() += 1;
        }
        matched
    }

    fn counts(&self, spans: &[Range<usize>]) -> Counts<'a> {
        let mut counts = Counts::new();
        for span in spans {
            *counts.entry(&self.tokens[span.clone()]).or_default() += 1;
        }
        counts
    }

    fn bulk(&self, body: &Counts<'a>, tables: &HashMap<Vec<String>, Table<'a>>) -> bool {
        let mut spans = Vec::new();
        let mut index = 0;
        while index < self.tokens.len() {
            let length = self.longest[index];
            if length > 0 {
                spans.push(index..index + length);
            }
            index += length.max(1);
        }
        if spans.len() < BULK {
            return false;
        }
        let mentions = self.counts(&spans);
        if bulk_cells(&mentions, &[body])
            || tables.values().any(|table| {
                bulk_cells(&mentions, &[&table.head])
                    || covered(&mentions, table.columns.iter().flatten().copied())
                    || table
                        .columns
                        .iter()
                        .any(|column| covered(&mentions, column.iter().copied()))
            })
        {
            return true;
        }

        // For a partial copy, count a possible label alongside body examples
        // only when they are peers in an uninterrupted list.
        spans
            .chunk_by(|left, right| {
                self.text[self.words[left.end - 1].end()..self.words[right.start].start()]
                    .chars()
                    .all(|c| c.is_whitespace() || LIST_SEPARATORS.contains(&c))
            })
            .any(|list| {
                if list.len() < BULK {
                    return false;
                }
                let sequence = self.counts(list);
                tables
                    .values()
                    .any(|table| bulk_cells(&sequence, &[body, &table.head]))
            })
    }
}

/// Each position borrows its longest complete match from the answer. Repeated
/// mentions share a single source count, including across passage boundaries.
pub(super) fn copied<'a>(answer: &str, passages: impl IntoIterator<Item = &'a str>) -> bool {
    let lower = answer.to_lowercase();
    let words: Vec<_> = WORD.find_iter(&lower).collect();
    let tokens: Vec<_> = words.iter().map(|word| word.as_str()).collect();
    let mut matches = CellMatches {
        text: &lower,
        words,
        tokens: &tokens,
        longest: vec![0; tokens.len()],
    };
    let mut body = HashMap::new();
    let mut tables = HashMap::new();
    for passage in passages {
        if copied_block(answer, passage) {
            return true;
        }
        if tokens.len() < BULK || !passage.contains('|') {
            continue;
        }
        markdown::tables(passage, |head, rows| {
            // Table windows repeat the same first record, never the body.
            let table = tables.entry(head.to_vec()).or_insert_with(|| {
                let mut table = Table::default();
                for value in head {
                    table
                        .columns
                        .push(vec![matches.record(value, &mut table.head)]);
                }
                table
            });
            for row in rows {
                for (column, value) in table.columns.iter_mut().zip(row) {
                    column.push(matches.record(value, &mut body));
                }
            }
        });
    }
    matches.bulk(&body, &tables)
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
        Ok(passages.is_some_and(|texts| !copied(text, texts.iter().map(String::as_str))))
    }
}
