//! Recognize disjoint mentions before applying source occurrence limits.
use super::{BULK, LIST_SEPARATORS, markdown};
use regex::Regex;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

/// Collapse whitespace only in the comparison copy. Punctuation and the
/// distinction between adjacent and separated symbols remain significant.
fn normalized(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// An endpoint cannot divide a grapheme or a lexical run. Word ranges also
/// support the prior punctuation-tolerant reading (e.g. an escaped pipe).
fn words(text: &str) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (start, cluster) in text.grapheme_indices(true) {
        if !cluster.starts_with(char::is_alphanumeric) {
            continue;
        }
        let end = start + cluster.len();
        if let Some(last) = spans.last_mut().filter(|last| last.end == start) {
            last.end = end;
        } else {
            spans.push(start..end);
        }
    }
    spans
}

type Value = usize;
type Counts = HashMap<Value, usize>;

#[derive(Clone, Copy)]
struct Hit {
    value: Value,
    end: usize,
}

/// Only two choices per start, independent of the number of repeated cells.
/// Prefer the longest intact value. Keep the old word-only interpretation
/// independently so approximate spellings cannot hide a previously caught copy.
struct Candidates<'a> {
    text: &'a str,
    words: Vec<Range<usize>>,
    boundary: Vec<bool>,
    literal: Vec<Option<Hit>>,
    keys: HashMap<String, Value>,
    patterns: Vec<Vec<String>>,
}

impl<'a> Candidates<'a> {
    fn new(text: &'a str) -> Self {
        let words = words(text);
        let mut boundary = vec![false; text.len() + 1];
        for (start, _) in text.grapheme_indices(true) {
            boundary[start] = true;
        }
        boundary[text.len()] = true;
        for word in &words {
            boundary[word.start + 1..word.end].fill(false);
        }
        Self {
            text,
            words,
            boundary,
            literal: vec![None; text.len()],
            keys: HashMap::new(),
            patterns: Vec::new(),
        }
    }

    fn recognize(&mut self, cell: &str) -> Value {
        let cell = normalized(cell);
        let parts: Vec<_> = words(&cell).into_iter().map(|r| &cell[r]).collect();
        let key = if parts.is_empty() {
            cell.clone()
        } else {
            parts.join(" ")
        };
        let value = *self.keys.entry(key).or_insert_with(|| {
            self.patterns
                .push(parts.iter().map(|s| (*s).to_owned()).collect());
            self.patterns.len() - 1
        });
        for (start, _) in self.text.char_indices() {
            let end = start + cell.len();
            if self.boundary[start]
                && self.text[start..].starts_with(&cell)
                && self.boundary[end]
                && (!parts.is_empty() || !self.decoration(start..end))
                && self.literal[start].is_none_or(|hit| hit.end < end)
            {
                self.literal[start] = Some(Hit { value, end });
            }
        }
        value
    }

    /// Only eligible cells may compete for a lossy match. A manager in a
    /// different column cannot join two names across a changed separator.
    fn word_matches(&self, values: impl Iterator<Item = Value>, loose: &mut [Option<Hit>]) {
        loose.fill(None);
        for value in values {
            let parts = &self.patterns[value];
            if parts.is_empty() {
                continue;
            }
            for span in self.words.windows(parts.len()) {
                if !span.iter().map(|r| &self.text[r.clone()]).eq(parts) {
                    continue;
                }
                let start = span[0].start;
                let end = span[span.len() - 1].end;
                let rank = |end| (!self.text[start..end].contains(LIST_SEPARATORS), end);
                if loose[start].is_none_or(|hit| rank(hit.end) < rank(end)) {
                    loose[start] = Some(Hit { value, end });
                }
            }
        }
    }

    /// Punctuation between two items is not itself a third item, even when
    /// that punctuation occurs in a different column. A run of marks can be data.
    fn decoration(&self, span: Range<usize>) -> bool {
        static PUNCTUATION: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^\pP+$").expect("punctuation"));
        let left = &self.text[..span.start];
        let right = &self.text[span.end..];
        let item = |c: char| !PUNCTUATION.is_match(c.encode_utf8(&mut [0; 4]));
        left.ends_with(char::is_alphanumeric)
            || right.starts_with(char::is_alphanumeric)
            || (PUNCTUATION.is_match(&self.text[span])
                && left.trim_end().ends_with(item)
                && right.trim_start().starts_with(item))
    }

    /// A whole name owns its interior even after its source supply runs out.
    /// Never add counts from alternative interpretations of the same range.
    fn mentions(&self, preferred: &[Option<Hit>], fallback: &[Option<Hit>]) -> Vec<(usize, Hit)> {
        let mut mentions = Vec::new();
        let mut start = 0;
        while start < self.text.len() {
            if let Some(hit) = preferred[start].or(fallback[start]) {
                mentions.push((start, hit));
                start = hit.end;
            } else {
                start += 1;
            }
        }
        mentions
    }
}

#[derive(Default)]
struct Table {
    head: Counts,
    columns: Vec<Vec<Value>>,
    fragments: Vec<Value>,
}

fn counts(values: impl Iterator<Item = Value>) -> Counts {
    let mut counts = Counts::new();
    for value in values {
        *counts.entry(value).or_default() += 1;
    }
    counts
}

fn covered(
    candidates: &Candidates<'_>,
    cells: impl Iterator<Item = Value>,
    scratch: &mut [Option<Hit>],
) -> bool {
    let needed = counts(cells);
    if needed.values().sum::<usize>() < BULK {
        return false;
    }
    candidates.word_matches(needed.keys().copied(), scratch);
    let spans = candidates.mentions(&candidates.literal, scratch);
    let mentions = counts(spans.iter().map(|(_, hit)| hit.value));
    needed
        .iter()
        .all(|(value, n)| mentions.get(value).is_some_and(|seen| seen >= n))
}

fn bulk(mentions: &Counts, sources: &[&Counts]) -> bool {
    mentions
        .iter()
        .map(|(cell, n)| {
            let available = sources.iter().filter_map(|source| source.get(cell)).sum();
            (*n).min(available)
        })
        .sum::<usize>()
        >= BULK
}

/// Intern equivalent spellings once. Each nonempty physical slot contributes
/// one unit of supply, even when no spelling occurs in the answer.
fn inventory(view: &[markdown::Table], candidates: &mut Candidates<'_>) -> (Counts, Vec<Table>) {
    let mut body = Counts::new();
    let mut tables = Vec::new();
    for source in view {
        let mut table = Table::default();
        for (row, values) in std::iter::once(&source.head)
            .chain(&source.rows)
            .enumerate()
        {
            let counts = if row == 0 { &mut table.head } else { &mut body };
            for (column, value) in values.iter().enumerate() {
                if value.trim().is_empty() {
                    continue;
                }
                let key = candidates.recognize(value);
                *counts.entry(key).or_default() += 1;
                if table.columns.len() <= column {
                    table.columns.resize_with(column + 1, Vec::new);
                }
                table.columns[column].push(key);
            }
        }
        for value in source.fragments.iter().filter(|v| !v.trim().is_empty()) {
            let key = candidates.recognize(value);
            table.fragments.push(key);
            *body.entry(key).or_default() += 1;
        }
        tables.push(table);
    }
    (body, tables)
}

fn copied(text: &str, view: &[markdown::Table]) -> bool {
    let mut candidates = Candidates::new(text);
    let (body, tables) = inventory(view, &mut candidates);
    let literal = &candidates.literal;
    let mut loose = vec![None; text.len()];
    if tables.iter().any(|table| {
        covered(
            &candidates,
            table
                .columns
                .iter()
                .flatten()
                .chain(&table.fragments)
                .copied(),
            &mut loose,
        ) || table.columns.iter().any(|column| {
            column.len() >= BULK && covered(&candidates, column.iter().copied(), &mut loose)
        })
    }) {
        return true;
    }
    candidates.word_matches(0..candidates.patterns.len(), &mut loose);
    [(literal, &loose), (&loose, literal)]
        .into_iter()
        .any(|(preferred, fallback)| {
            let spans = candidates.mentions(preferred, fallback);
            if spans.len() < BULK {
                return false;
            }
            let mentions = counts(spans.iter().map(|(_, hit)| hit.value));
            if bulk(&mentions, &[&body])
                || tables.iter().any(|table| bulk(&mentions, &[&table.head]))
            {
                return true;
            }

            // Only an uninterrupted list can combine a possible label with a partial
            // set of body examples. Complete copies above need no particular order.
            spans
                .chunk_by(|(_, left), (right, _)| {
                    text[left.end..*right]
                        .chars()
                        .all(|c| c.is_whitespace() || LIST_SEPARATORS.contains(&c))
                })
                .any(|list| {
                    if list.len() < BULK {
                        return false;
                    }
                    let sequence = counts(list.iter().map(|(_, hit)| hit.value));
                    tables
                        .iter()
                        .any(|table| bulk(&sequence, &[&body, &table.head]))
                })
        })
}

pub(super) fn copied_cells(answer: &str, views: &[Vec<markdown::Table>]) -> bool {
    let lower = normalized(answer);
    views
        .iter()
        .any(|view| !view.is_empty() && copied(&lower, view))
}
