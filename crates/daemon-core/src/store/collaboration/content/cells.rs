//! Physical-cell coverage for structured evidence supplied by the Knowledge seam.

use crate::store::knowledge::markdown::PhysicalCell;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TableKey {
    sheet: Option<String>,
    section_path: Option<String>,
}

fn normalized(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn word_character(value: Option<char>) -> bool {
    value.is_some_and(|character| character.is_alphanumeric() || character.is_alphabetic())
}

fn boundary(text: &str, start: usize, end: usize, value: &str) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    (!word_character(value.chars().next()) || !word_character(before))
        && (!word_character(value.chars().next_back()) || !word_character(after))
}

fn mentions(answer: &str, values: impl Iterator<Item = String>) -> HashMap<String, usize> {
    let values = values.filter(|value| !value.is_empty()).collect::<Vec<_>>();
    let mut counts = HashMap::new();
    let mut start = 0;
    while start < answer.len() {
        let Some((_, character)) = answer[start..].char_indices().next() else {
            break;
        };
        let offset = start;
        let best = values
            .iter()
            .filter_map(|value| {
                answer[offset..]
                    .starts_with(value)
                    .then_some(value)
                    .filter(|_| boundary(answer, offset, offset + value.len(), value))
            })
            .max_by_key(|value| value.len());
        if let Some(value) = best {
            *counts.entry(value.clone()).or_default() += 1;
            start += value.len();
        } else {
            start += character.len_utf8();
        }
    }
    counts
}

fn covered(answer: &str, cells: &[&PhysicalCell]) -> bool {
    let mut needed = HashMap::<String, usize>::new();
    for cell in cells {
        *needed.entry(normalized(&cell.value)).or_default() += 1;
    }
    let found = mentions(&normalized(answer), needed.keys().cloned());
    needed
        .into_iter()
        .all(|(value, count)| found.get(&value).copied().unwrap_or_default() >= count)
}

fn compact(value: &str) -> Vec<char> {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn compact_mentions(answer: &str, value: &[char]) -> usize {
    if value.is_empty() {
        return 0;
    }
    let mut compact_answer = Vec::new();
    for (start, character) in answer.char_indices() {
        if character.is_alphanumeric() {
            let end = start + character.len_utf8();
            compact_answer.extend(
                character
                    .to_lowercase()
                    .map(|character| (character, start, end)),
            );
        }
    }
    let mut count = 0;
    let mut start = 0;
    while start + value.len() <= compact_answer.len() {
        let end = start + value.len();
        let before = compact_answer[start].1;
        let after = compact_answer[end - 1].2;
        let starts_at_boundary = answer[..before]
            .chars()
            .next_back()
            .is_none_or(|character| !character.is_alphanumeric());
        let ends_at_boundary = answer[after..]
            .chars()
            .next()
            .is_none_or(|character| !character.is_alphanumeric());
        if compact_answer[start..end]
            .iter()
            .map(|entry| entry.0)
            .eq(value.iter().copied())
            && starts_at_boundary
            && ends_at_boundary
        {
            count += 1;
            start = end;
        } else {
            start += 1;
        }
    }
    count
}

/// A compact match with different punctuation is not a provable physical-cell
/// identity. Treat it as copied evidence so a model cannot replace a source
/// separator with whitespace or another separator and pass a partial-view check.
fn has_reidentified_cell(answer: &str, cells: &[&PhysicalCell]) -> bool {
    let normalized_answer = normalized(answer);
    let exact = mentions(
        &normalized_answer,
        cells.iter().map(|cell| normalized(&cell.value)),
    );
    let mut needed = HashMap::<String, usize>::new();
    for cell in cells {
        *needed.entry(normalized(&cell.value)).or_default() += 1;
    }
    let mut compact_groups = HashMap::<Vec<char>, (usize, usize)>::new();
    for (value, count) in needed {
        let exact_count = exact.get(&value).copied().unwrap_or_default();
        let group = compact_groups.entry(compact(&value)).or_default();
        group.0 += count;
        group.1 += exact_count;
    }
    compact_groups.into_iter().any(|(value, (needed, exact))| {
        exact < needed && compact_mentions(&normalized_answer, &value) >= needed
    })
}

fn copied_view(answer: &str, cells: &[&PhysicalCell]) -> bool {
    if cells.is_empty() {
        return false;
    }
    if has_reidentified_cell(answer, cells) || covered(answer, cells) {
        return true;
    }

    let mut columns = HashMap::<u32, Vec<&PhysicalCell>>::new();
    for cell in cells {
        columns.entry(cell.column).or_default().push(cell);
    }
    columns
        .values()
        .any(|column| column.len() > 1 && covered(answer, column))
}

/// Reject complete trusted physical views without assigning a header role.
///
/// CSV has no reliable header metadata. The validator therefore checks the
/// complete physical table and also the conservative view that omits its first
/// physical row. Every supply unit remains a distinct cell in one revision.
pub(super) fn copied_cells(answer: &str, cells: &[PhysicalCell]) -> bool {
    let mut tables = HashMap::<TableKey, Vec<&PhysicalCell>>::new();
    for cell in cells {
        tables
            .entry(TableKey {
                sheet: cell.sheet.clone(),
                section_path: cell.section_path.clone(),
            })
            .or_default()
            .push(cell);
    }

    tables.values().any(|table| {
        if copied_view(answer, table) {
            return true;
        }
        let Some(first_row) = table.iter().map(|cell| cell.row).min() else {
            return false;
        };
        let possible_body = table
            .iter()
            .copied()
            .filter(|cell| cell.row > first_row)
            .collect::<Vec<_>>();
        copied_view(answer, &possible_body)
    })
}
