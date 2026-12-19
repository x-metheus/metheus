//! Shared Markdown input for Bot Library parsers.

use anyhow::{Context, Result, ensure};
use encoding_rs::GB18030;

mod chunker;
mod docx;
mod office;
mod pptx;
pub(super) mod spreadsheet;
pub use chunker::ChunkBudget;
pub(super) use docx::parse_docx;
pub(super) use pptx::parse_pptx;

text_enum!(ExtractionMethod {
    Parser => "parser", OsOcr => "os_ocr", Vlm => "vlm",
});

/// A parser supplies one section per source location and extraction method.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Locator {
    #[default]
    Document,
    Page(u32),
    Slide(u32),
    Sheet {
        name: String,
        row_start: u32,
        row_end: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownSection {
    pub markdown: String,
    pub section_path: Option<String>,
    pub locator: Locator,
    pub extraction_method: ExtractionMethod,
}

/// Decode a text asset strictly. GB18030 includes the two-byte GBK repertoire.
pub(super) fn decode_text(bytes: &[u8]) -> Result<std::borrow::Cow<'_, str>> {
    let text = if let Some(utf8) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        std::str::from_utf8(utf8)?.into()
    } else {
        std::str::from_utf8(bytes)
            .map(Into::into)
            .ok()
            .or_else(|| GB18030.decode_without_bom_handling_and_without_replacement(bytes))
            .context("invalid UTF-8 or GB18030 text")?
    };
    ensure!(
        !text.trim().is_empty() && !text.contains('\0') && !text.trim_start().starts_with("%PDF-"),
        "invalid text asset"
    );
    Ok(text)
}

/// Normalize a validated text source into a Markdown section.
pub fn parse_text(filename: &str, bytes: &[u8]) -> Result<MarkdownSection> {
    let text = decode_text(bytes)?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let extension = filename
        .rsplit_once('.')
        .map_or("", |(_, ext)| ext)
        .to_ascii_lowercase();
    let markdown = match extension.as_str() {
        "csv" => csv_table(&text)?,
        "" | "txt" | "text" | "log" | "md" | "markdown" | "mdown" => text,
        // Keep source, JSON and YAML literal, including comments resembling headings.
        language => {
            let language =
                if language.len() <= 32 && language.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    language
                } else {
                    ""
                };
            let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(3.max(longest + 1));
            let newline = if text.ends_with('\n') { "" } else { "\n" };
            format!("{fence}{language}\n{text}{newline}{fence}")
        }
    };
    Ok(MarkdownSection {
        markdown,
        section_path: None,
        locator: Locator::Document,
        extraction_method: ExtractionMethod::Parser,
    })
}

fn csv_table(text: &str) -> Result<String> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut table = String::new();
    for (index, record) in reader.records().enumerate() {
        let record = record?;
        table.push('|');
        for cell in &record {
            table.push(' ');
            table.push_str(
                &cell
                    .replace('\\', "\\\\")
                    .replace('|', "\\|")
                    .replace('\n', "<br>"),
            );
            table.push_str(" |");
        }
        table.push('\n');
        if index == 0 {
            table.push('|');
            table.push_str(&" --- |".repeat(record.len()));
            table.push('\n');
        }
    }
    Ok(table)
}

pub(in crate::store) enum TableRow<'a> {
    Head(&'a [String]),
    Body(&'a [String]),
}

/// CSV and Office render the first record as a heading even without labels.
/// Table windows may repeat that record, but never overlap body rows.
pub(in crate::store) fn table_rows(markdown: &str, mut visit: impl FnMut(TableRow<'_>)) {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let mut row = Vec::new();
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        match (event, row.last_mut()) {
            (Event::Start(Tag::TableCell), _) => row.push(String::new()),
            (Event::Text(text) | Event::Code(text), Some(cell)) => cell.push_str(&text),
            (Event::InlineHtml(tag), Some(cell)) if tag.eq_ignore_ascii_case("<br>") => {
                cell.push(' ')
            }
            (Event::End(end @ (TagEnd::TableHead | TagEnd::TableRow)), _) => {
                visit(if end == TagEnd::TableHead {
                    TableRow::Head(&row)
                } else {
                    TableRow::Body(&row)
                });
                row.clear();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
