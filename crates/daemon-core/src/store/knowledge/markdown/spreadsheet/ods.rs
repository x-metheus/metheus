//! Stream ODF repetitions. A single small row can otherwise expand to millions of cells.

use anyhow::{Context, Result, ensure};
use xml::{attribute::OwnedAttribute, reader::XmlEvent};

use super::{super::office::Package, MAX_CELLS, MAX_COLUMNS, MAX_ROWS, MAX_TEXT, Workbook};

const TABLE: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
const TEXT: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";
const OFFICE: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";

fn attr<'a>(attrs: &'a [OwnedAttribute], ns: &str, key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| a.name.namespace.as_deref() == Some(ns) && a.name.local_name == key)
        .map(|a| a.value.as_str())
}

fn count(value: Option<&str>, max: u32) -> Result<u32> {
    let n = value.unwrap_or("1").parse()?;
    ensure!((1..=max).contains(&n), "invalid ODS repeat");
    Ok(n)
}

#[derive(Default)]
struct Cell {
    cached: Option<String>,
    text: String,
    paragraph: bool,
    has_text: bool,
}

pub(super) fn read(bytes: &[u8], book: &mut Workbook) -> Result<()> {
    let mut in_sheet = false;
    let mut in_row = false;
    let mut annotation_depth = 0;
    let mut cell = None::<Cell>;
    let (mut row, mut column) = (0, 0);
    let (mut height, mut width) = (0, 0);
    Package::spreadsheet(super::ODS, bytes)?.read_xml("content.xml", |event| {
        // Comments can contain paragraphs too. They are never the stored value.
        if annotation_depth > 0 {
            match event {
                XmlEvent::StartElement { .. } => annotation_depth += 1,
                XmlEvent::EndElement { .. } => annotation_depth -= 1,
                _ => {}
            }
            return Ok(());
        }
        match event {
            XmlEvent::StartElement {
                name, attributes, ..
            } => match (name.namespace.as_deref(), name.local_name.as_str()) {
                (Some(OFFICE), "annotation") => annotation_depth = 1,
                (Some(TABLE), "table") => {
                    ensure!(!in_sheet, "nested ODS sheet");
                    book.start(
                        attr(&attributes, TABLE, "name")
                            .context("missing sheet name")?
                            .into(),
                    )?;
                    in_sheet = true;
                    row = 0;
                }
                (Some(TABLE), "table-row") => {
                    ensure!(in_sheet && !in_row, "invalid ODS row");
                    in_row = true;
                    height = count(
                        attr(&attributes, TABLE, "number-rows-repeated"),
                        1_048_576 - row,
                    )?;
                    column = 0;
                }
                (Some(TABLE), "table-cell" | "covered-table-cell") => {
                    ensure!(in_row && cell.is_none(), "invalid ODS cell");
                    width = count(
                        attr(&attributes, TABLE, "number-columns-repeated"),
                        16_384 - column,
                    )?;
                    let cached = [
                        "value",
                        "date-value",
                        "time-value",
                        "boolean-value",
                        "string-value",
                    ]
                    .into_iter()
                    .find_map(|key| attr(&attributes, OFFICE, key))
                    .map(str::to_owned);
                    cell = Some(Cell {
                        cached,
                        ..Cell::default()
                    });
                }
                (Some(TEXT), tag) => {
                    if let Some(c) = &mut cell {
                        match tag {
                            "p" => {
                                if c.has_text {
                                    c.text.push('\n');
                                }
                                c.has_text = true;
                                c.paragraph = true;
                            }
                            "s" if c.paragraph => {
                                let spaces = count(attr(&attributes, TEXT, "c"), 32767)?;
                                c.text.extend(std::iter::repeat_n(' ', spaces as usize));
                            }
                            "tab" if c.paragraph => c.text.push('\t'),
                            "line-break" if c.paragraph => c.text.push('\n'),
                            _ => {}
                        }
                        ensure!(c.text.len() <= MAX_TEXT, "oversized ODS text");
                    }
                }
                _ => {}
            },
            XmlEvent::Characters(text) => {
                if let Some(c) = &mut cell
                    && c.paragraph
                {
                    c.text.push_str(&text);
                    ensure!(c.text.len() <= MAX_TEXT, "oversized ODS text");
                }
            }
            XmlEvent::EndElement { name } => {
                match (name.namespace.as_deref(), name.local_name.as_str()) {
                    (Some(TEXT), "p") => {
                        if let Some(c) = &mut cell {
                            c.paragraph = false;
                        }
                    }
                    (Some(TABLE), "table-cell" | "covered-table-cell") => {
                        let c = cell.take().context("missing ODS cell")?;
                        if let Some(value) = c.cached.or_else(|| c.has_text.then_some(c.text)) {
                            ensure!(
                                row + height <= MAX_ROWS
                                    && column + width <= MAX_COLUMNS
                                    && (row + height) * (column + width) <= MAX_CELLS as u32
                                    && value.len()
                                        <= (MAX_TEXT - book.text_bytes) / (height * width) as usize,
                                "oversized ODS range"
                            );
                            for r in row + 1..=row + height {
                                for col in column + 1..=column + width {
                                    book.put(r, col, value.clone())?;
                                }
                            }
                        }
                        column += width;
                    }
                    (Some(TABLE), "table-row") => {
                        row += height;
                        in_row = false;
                    }
                    (Some(TABLE), "table") => in_sheet = false,
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    })
}
