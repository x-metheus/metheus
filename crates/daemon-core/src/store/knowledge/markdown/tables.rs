//! Local views of the evidence already selected for one document revision.
use super::super::{ChunkHit, Document, TEXT_PARSER_VERSION, assets};
use super::ExtractionMethod;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::collections::HashMap;

pub(in crate::store) struct Passage {
    pub text: String,
    format: Format,
}

enum Format {
    Csv { first: bool },
    Office,
    Markdown,
}

impl ChunkHit {
    pub(in crate::store) fn into_passage(self, document: &Document) -> Passage {
        let format = match (self.extraction_method, document.parser_version.as_deref()) {
            (ExtractionMethod::Parser, Some(TEXT_PARSER_VERSION))
                if document.media_type.as_deref() == Some("text/csv") =>
            {
                Format::Csv {
                    first: self.chunk_index == 0,
                }
            }
            (
                ExtractionMethod::Parser,
                Some(assets::DOCX_PARSER_VERSION | assets::PPTX_PARSER_VERSION),
            ) => Format::Office,
            _ => Format::Markdown,
        };
        Passage {
            text: self.text,
            format,
        }
    }
}

#[derive(Default)]
pub(in crate::store) struct Table {
    pub head: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// A window starting inside a row has no trustworthy first column index.
    pub fragments: Vec<String>,
}

/// Generated records and rendered Markdown are alternative readings of the
/// same cells. Never pool their occurrences. A CSV revision has just one table,
/// even if a continuation arrives before its first record or without it.
pub(in crate::store) fn tables<'a>(passages: impl Iterator<Item = &'a Passage>) -> [Vec<Table>; 2] {
    let mut csv = Table::default();
    let mut office = HashMap::<Vec<String>, Table>::new();
    let mut rendered = HashMap::<Vec<String>, Table>::new();
    for passage in passages.filter(|p| p.text.contains('|')) {
        let text = passage.text.as_str();
        let mut office_table = false;
        let mut cell = None;
        let mut row = Vec::new();
        let mut rows = Vec::new();
        for (event, span) in Parser::new_ext(text, Options::ENABLE_TABLES).into_offset_iter() {
            match (event, cell.as_mut()) {
                (Event::Start(Tag::Table(_)), _) if matches!(passage.format, Format::Office) => {
                    office_table = true;
                    office_records(&mut office, &text[span]);
                }
                (Event::Start(Tag::TableCell), _) => {
                    // GFM generates trailing padding and accepts an open last
                    // cell. Neither is a bounded field in the generated formats.
                    let cut = !matches!(passage.format, Format::Markdown)
                        && span.end == text.len()
                        && !text.ends_with(" |");
                    if !span.is_empty() && !cut {
                        cell = Some(String::new());
                    }
                }
                (Event::End(TagEnd::TableCell), _) => {
                    if let Some(value) = cell.take() {
                        row.push(value);
                    }
                }
                (Event::Text(text) | Event::Code(text), Some(cell)) => cell.push_str(&text),
                (Event::InlineHtml(tag), Some(cell)) if tag.eq_ignore_ascii_case("<br>") => {
                    cell.push(' ')
                }
                (Event::End(TagEnd::TableHead | TagEnd::TableRow), _) => {
                    rows.push(std::mem::take(&mut row))
                }
                (Event::End(TagEnd::Table), _) => {
                    let mut records = rows.drain(..);
                    if let Some(head) = records.next() {
                        rendered
                            .entry(head.clone())
                            .or_insert_with(|| Table {
                                head,
                                ..Table::default()
                            })
                            .rows
                            .extend(records);
                    }
                }
                _ => {}
            }
        }
        match passage.format {
            Format::Csv { first } => csv.records(text, first),
            // Oversized Office tables are emitted in their own windows. Do
            // not treat arbitrary pipes inside paragraphs or code as a row.
            Format::Office
                if !office_table
                    && text
                        .lines()
                        .all(|line| line.starts_with("| ") && line.ends_with(" |")) =>
            {
                office.entry(Vec::new()).or_default().records(text, false);
            }
            _ => {}
        }
    }
    let mut generated: Vec<_> = office.into_values().collect();
    if !csv.head.is_empty() || !csv.rows.is_empty() || !csv.fragments.is_empty() {
        generated.push(csv);
    }
    [generated, rendered.into_values().collect()]
}

fn office_records(tables: &mut HashMap<Vec<String>, Table>, text: &str) {
    let mut table = Table::default();
    table.records(text, true);
    let group = tables.entry(table.head.clone()).or_default();
    group.head = table.head;
    group.rows.extend(table.rows);
    group.fragments.extend(table.fragments);
}

impl Table {
    fn records(&mut self, text: &str, first: bool) {
        let mut lines = text.lines().peekable();
        let Some(line) = lines.next() else { return };
        let head = fields(line);
        let divider = line.starts_with("| ")
            && line.ends_with(" |")
            && !head.is_empty()
            && (self.head.is_empty() || self.head == head)
            && lines
                .peek()
                .is_some_and(|&s| s == format!("|{}", " --- |".repeat(head.len())));
        if first || divider {
            if self.head.len() < head.len() {
                self.head = head;
            }
            if divider {
                lines.next();
            }
        } else {
            self.body(line, head);
        }
        for line in lines {
            self.body(line, fields(line));
        }
    }

    fn body(&mut self, line: &str, row: Vec<String>) {
        if row.is_empty() {
            return;
        }
        if line.starts_with("| ") {
            self.rows.push(row);
        } else {
            self.fragments.extend(row);
        }
    }
}

/// Invert csv_table and office::Table only between two visible, unescaped
/// delimiters. A clipped edge is never evidence for a shorter cell.
fn fields(line: &str) -> Vec<String> {
    let mut start = None;
    let mut row = Vec::new();
    for (end, _) in line.match_indices('|') {
        if line[..end]
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count()
            % 2
            != 0
        {
            continue;
        }
        if let Some(begin) = start {
            let field: &str = &line[begin..end];
            if let Some(value) = field.strip_prefix(' ').and_then(|s| s.strip_suffix(' ')) {
                row.push(
                    value
                        .replace("\\|", "|")
                        .replace("\\\\", "\\")
                        .replace("<br>", " "),
                );
            }
        }
        start = Some(end + 1);
    }
    row
}
