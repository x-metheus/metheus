//! Physical-cell coverage for structured evidence supplied by the Knowledge seam.

use crate::store::knowledge::markdown::PhysicalCell;
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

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

type Span = (usize, usize);

fn spans_overlap(left: Span, right: Span) -> bool {
    left.0 < right.1 && right.0 < left.1
}

fn span_is_free(span: Span, occupied: &HashSet<Span>) -> bool {
    occupied
        .iter()
        .all(|occupied_span| !spans_overlap(span, *occupied_span))
}

fn exact_occurrences(answer: &str, values: impl Iterator<Item = String>) -> Vec<(String, Span)> {
    let values = values.filter(|value| !value.is_empty()).collect::<Vec<_>>();
    let mut occurrences = Vec::new();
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
            let end = offset + value.len();
            occurrences.push((value.clone(), (offset, end)));
            start = end;
        } else {
            start += character.len_utf8();
        }
    }
    occurrences
}

fn compact(value: &str) -> Vec<char> {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn compact_occurrences(answer: &str, value: &[char]) -> Vec<Span> {
    if value.is_empty() {
        return Vec::new();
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
    let mut occurrences = Vec::new();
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
            occurrences.push((before, after));
            start = end;
        } else {
            start += 1;
        }
    }
    occurrences
}

/// Maximum recursive allocation states before the matcher fails closed.
const MAX_COMPACT_ALLOCATION_STATES: usize = 4096;

#[cfg(test)]
static ALLOCATION_LIMIT_HITS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn allocation_limit_hits() -> usize {
    ALLOCATION_LIMIT_HITS.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllocationLimit {
    Exceeded,
}

/// Search has a fixed state budget. Exhaustion rejects the evidence rather than
/// widening admissibility when a complete allocation cannot be established.
fn allocate_compact(
    requirements: &[Vec<char>],
    candidates_by_value: &HashMap<Vec<char>, Vec<usize>>,
    candidates: &[Span],
    assigned: &mut [Option<usize>],
    failed_states: &mut HashSet<Vec<usize>>,
    states: &mut usize,
    index: usize,
) -> Result<bool, AllocationLimit> {
    if index == requirements.len() {
        return Ok(true);
    }
    let state = assigned[..index]
        .iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    if failed_states.contains(&state) {
        return Ok(false);
    }
    if *states >= MAX_COMPACT_ALLOCATION_STATES {
        return Err(AllocationLimit::Exceeded);
    }
    *states += 1;
    let Some(candidate_ids) = candidates_by_value.get(&requirements[index]) else {
        failed_states.insert(state);
        return Ok(false);
    };
    for &candidate_id in candidate_ids {
        let candidate = candidates[candidate_id];
        if assigned[..index]
            .iter()
            .flatten()
            .any(|assigned_id| spans_overlap(candidate, candidates[*assigned_id]))
        {
            continue;
        }
        assigned[index] = Some(candidate_id);
        match allocate_compact(
            requirements,
            candidates_by_value,
            candidates,
            assigned,
            failed_states,
            states,
            index + 1,
        ) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(limit) => return Err(limit),
        }
        assigned[index] = None;
    }
    failed_states.insert(state);
    Ok(false)
}

/// Exact punctuation matches occupy answer occurrences before compact matches
/// can consume any remaining occurrence with changed punctuation.
fn covered(answer: &str, cells: &[&PhysicalCell]) -> bool {
    let normalized_answer = normalized(answer);
    let mut needed = HashMap::<String, usize>::new();
    for cell in cells {
        *needed.entry(normalized(&cell.value)).or_default() += 1;
    }

    let exact_candidates = exact_occurrences(&normalized_answer, needed.keys().cloned());
    let mut occupied = HashSet::<Span>::new();
    let mut exact_used = HashMap::<String, usize>::new();
    for (value, span) in exact_candidates {
        let used = exact_used.entry(value.clone()).or_default();
        if *used < needed[&value] && span_is_free(span, &occupied) {
            occupied.insert(span);
            *used += 1;
        }
    }

    let compact_values = needed.keys().map(|value| compact(value));
    let mut compact_candidates = HashMap::<Vec<char>, HashSet<Span>>::new();
    for value in compact_values {
        compact_candidates
            .entry(value.clone())
            .or_default()
            .extend(compact_occurrences(&normalized_answer, &value));
    }

    let mut requirements = Vec::new();
    for (value, count) in needed {
        let exact_count = exact_used.get(&value).copied().unwrap_or_default();
        requirements.extend(std::iter::repeat_n(
            compact(&value),
            count.saturating_sub(exact_count),
        ));
    }
    if requirements.is_empty() {
        return true;
    }

    let mut candidates = Vec::new();
    let mut candidates_by_value = HashMap::<Vec<char>, Vec<usize>>::new();
    for (value, spans) in compact_candidates {
        for span in spans {
            if span_is_free(span, &occupied) {
                let candidate_id = candidates.len();
                candidates.push(span);
                candidates_by_value
                    .entry(value.clone())
                    .or_default()
                    .push(candidate_id);
            }
        }
    }
    let mut required_by_value = HashMap::<Vec<char>, usize>::new();
    for value in &requirements {
        *required_by_value.entry(value.clone()).or_default() += 1;
    }
    if requirements.len() > candidates.len()
        || required_by_value.iter().any(|(value, count)| {
            candidates_by_value.get(value).map_or(0, std::vec::Vec::len) < *count
        })
    {
        return false;
    }
    requirements.sort_by_key(|value| candidates_by_value.get(value).map_or(0, std::vec::Vec::len));
    let mut assigned = vec![None; requirements.len()];
    let mut failed_states = HashSet::new();
    let mut states = 0;
    let allocation = allocate_compact(
        &requirements,
        &candidates_by_value,
        &candidates,
        &mut assigned,
        &mut failed_states,
        &mut states,
        0,
    );
    if allocation.is_err() {
        #[cfg(test)]
        ALLOCATION_LIMIT_HITS.fetch_add(1, Ordering::Relaxed);
    }
    allocation.unwrap_or(true)
}

fn copied_view(answer: &str, cells: &[&PhysicalCell]) -> bool {
    if cells.is_empty() {
        return false;
    }
    if covered(answer, cells) {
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
