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

/// Reject a complete trusted body column or complete trusted table copy.
/// Every supply unit comes from a distinct physical cell in one revision.
pub(super) fn copied_cells(
    answer: &str,
    _document_id: uuid::Uuid,
    _document_revision: i64,
    cells: &[PhysicalCell],
) -> bool {
    let Some(first_row) = cells.iter().map(|cell| cell.row).min() else {
        return false;
    };
    let body = cells
        .iter()
        .filter(|cell| cell.row > first_row)
        .collect::<Vec<_>>();
    if body.is_empty() {
        return false;
    }

    let mut tables = HashMap::<TableKey, Vec<&PhysicalCell>>::new();
    for cell in &body {
        tables
            .entry(TableKey {
                sheet: cell.sheet.clone(),
                section_path: cell.section_path.clone(),
            })
            .or_default()
            .push(cell);
    }
    if tables.values().any(|table| covered(answer, table)) {
        return true;
    }

    tables.values().any(|table| {
        let mut columns = HashMap::<u32, Vec<&PhysicalCell>>::new();
        for cell in table {
            columns.entry(cell.column).or_default().push(cell);
        }
        columns
            .values()
            .any(|column| column.len() > 1 && covered(answer, column))
    })
}
