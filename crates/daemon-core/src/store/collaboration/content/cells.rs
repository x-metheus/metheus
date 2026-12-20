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

fn copied_view(answer: &str, cells: &[&PhysicalCell]) -> bool {
    if cells.is_empty() || covered(answer, cells) {
        return !cells.is_empty();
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
