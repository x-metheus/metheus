//! Shared Markdown input for Bot Library parsers.

use anyhow::{Context, Result, ensure};
use encoding_rs::GB18030;
use std::ops::Range;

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

/// A parser-owned physical cell with an exact span in its generated section.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PhysicalCell {
    pub sheet: Option<String>,
    pub section_path: Option<String>,
    pub row: u32,
    pub column: u32,
    pub value: String,
    pub source_span: Range<usize>,
}

/// Structured evidence classification preserved through chunk publication.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StructuredEvidence {
    #[default]
    Plain,
    Unverifiable,
    TrustedCells(Vec<PhysicalCell>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownSection {
    pub markdown: String,
    pub section_path: Option<String>,
    pub locator: Locator,
    pub extraction_method: ExtractionMethod,
    pub structured_evidence: StructuredEvidence,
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
    let (markdown, structured_evidence) = match extension.as_str() {
        "csv" => csv_table(&text)?,
        "" | "txt" | "text" | "log" => (text, StructuredEvidence::Plain),
        "md" | "markdown" | "mdown" => (text.clone(), markdown_has_table(&text)),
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
            (
                format!("{fence}{language}\n{text}{newline}{fence}"),
                StructuredEvidence::Plain,
            )
        }
    };
    Ok(MarkdownSection {
        markdown,
        section_path: None,
        locator: Locator::Document,
        extraction_method: ExtractionMethod::Parser,
        structured_evidence,
    })
}

fn markdown_has_table(text: &str) -> StructuredEvidence {
    use pulldown_cmark::{Event, Options, Parser, Tag};

    if Parser::new_ext(text, Options::ENABLE_TABLES)
        .any(|event| matches!(event, Event::Start(Tag::Table(_))))
    {
        StructuredEvidence::Unverifiable
    } else {
        StructuredEvidence::Plain
    }
}

fn csv_table(text: &str) -> Result<(String, StructuredEvidence)> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut table = String::new();
    let mut cells = Vec::new();
    for (row, record) in reader.records().enumerate() {
        let record = record?;
        table.push('|');
        for (column, cell) in record.iter().enumerate() {
            table.push(' ');
            let start = table.len();
            table.push_str(
                &cell
                    .replace('\\', "\\\\")
                    .replace('|', "\\|")
                    .replace('\n', "<br>"),
            );
            let end = table.len();
            table.push_str(" |");
            if !cell.is_empty() {
                cells.push(PhysicalCell {
                    sheet: None,
                    section_path: None,
                    row: u32::try_from(row + 1)?,
                    column: u32::try_from(column + 1)?,
                    value: cell.to_owned(),
                    source_span: start..end,
                });
            }
        }
        table.push('\n');
        if row == 0 {
            table.push('|');
            table.push_str(&" --- |".repeat(record.len()));
            table.push('\n');
        }
    }
    Ok((table, StructuredEvidence::TrustedCells(cells)))
}

#[cfg(test)]
mod tests;
