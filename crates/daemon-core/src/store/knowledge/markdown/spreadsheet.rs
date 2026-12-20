//! Keep physical coordinates for on-demand reads. Only summaries enter the index.

use std::collections::BTreeMap;
use std::io::Cursor;

use anyhow::{Context, Result, bail, ensure};
use calamine::{Data, Reader, SheetType, Xls, XlsOptions, Xlsx};
use metheus_protocol::library::MAX_DOCUMENT_BYTES;

use super::super::assets::{ODS, XLS, XLSX};
use super::{ExtractionMethod, Locator, MarkdownSection, StructuredEvidence};

mod ods;
mod xls;
mod xlsx;

pub(in crate::store::knowledge) const VERSION: &str = "sheet-v1";
// Bound both the occupied rectangle (including gaps) and expanded strings.
// Spreadsheet repeats and shared strings can greatly exceed the package size.
const MAX_SHEETS: usize = 64;
const MAX_CELLS: usize = 500_000;
const MAX_COLUMNS: u32 = 256;
const MAX_ROWS: u32 = 100_000;
const MAX_TEXT: usize = 16 * 1024 * 1024;
const MAX_READ_BYTES: usize = 32 * 1024;
const MAX_READ_CELLS: u32 = 4096;
const DEFAULT_READ_ROWS: u32 = 20;

pub(in crate::store::knowledge) fn valid_request(
    name: &str,
    start: u32,
    limit: Option<u32>,
) -> bool {
    !name.trim().is_empty()
        && name.len() <= 256
        && !name.chars().any(char::is_control)
        && (1..=MAX_ROWS).contains(&start)
        && limit.is_none_or(|n| (1..=100).contains(&n))
}

#[derive(Default)]
struct Workbook {
    sheets: Vec<Sheet>,
    text_bytes: usize,
    cells: usize,
}

#[derive(Default)]
pub(in crate::store::knowledge) struct Sheet {
    name: String,
    // One-based physical rows. Each row starts at A, even after leading blanks.
    rows: BTreeMap<u32, Vec<Option<String>>>,
    width: u32,
}

impl Workbook {
    fn start(&mut self, name: String) -> Result<()> {
        ensure!(
            self.sheets.len() < MAX_SHEETS
                && !name.trim().is_empty()
                && name.len() <= 256
                && !name.chars().any(char::is_control)
                && self.sheets.iter().all(|s| s.name != name),
            "invalid or duplicate worksheet"
        );
        self.sheets.push(Sheet {
            name,
            ..Sheet::default()
        });
        Ok(())
    }

    fn put(&mut self, row: u32, column: u32, value: String) -> Result<()> {
        let sheet = self.sheets.last_mut().context("cell outside worksheet")?;
        ensure!(
            (1..=MAX_ROWS).contains(&row) && (1..=MAX_COLUMNS).contains(&column),
            "cell outside supported range"
        );
        let width = sheet.width.max(column);
        let height = sheet.last_row();
        self.cells += (height.max(row) * width - height * sheet.width) as usize;
        self.text_bytes += value.len();
        ensure!(
            self.cells <= MAX_CELLS && self.text_bytes <= MAX_TEXT,
            "workbook expansion limit exceeded"
        );
        sheet.width = width;
        let cells = sheet.rows.entry(row).or_default();
        let column = column as usize;
        if cells.len() < column {
            cells.resize(column, None);
        }
        ensure!(cells[column - 1].replace(value).is_none(), "duplicate cell");
        Ok(())
    }
}

#[derive(serde::Serialize)]
pub(in crate::store::knowledge) struct SheetRows {
    pub sheet: String,
    pub row_start: u32,
    pub row_end: u32,
    pub cell_range: String,
    header_row: u32,
    headers: Vec<Option<String>>,
    rows: Vec<Vec<Option<String>>>,
    more: bool,
}

fn column_label(mut column: u32) -> String {
    let mut label = String::new();
    while column > 0 {
        column -= 1;
        label.insert(0, char::from(b'A' + (column % 26) as u8));
        column /= 26;
    }
    label
}

impl SheetRows {
    /// Label each value with its physical cell, including blank cells. Keep
    /// headers outside the cited range out of the displayed evidence.
    pub(in crate::store::knowledge) fn preview(&self) -> String {
        let mut lines = Vec::new();
        for (row, cells) in (self.row_start..=self.row_end).zip(&self.rows) {
            for (column, value) in (1..).zip(cells) {
                let address = column_label(column);
                let value = value.as_deref().unwrap_or_default();
                lines.push(format!("{address}{row}\t{value}"));
            }
        }
        lines.join("\n")
    }
}

impl Sheet {
    pub(in crate::store::knowledge) fn range(
        &self,
        name: &str,
        start: u32,
        limit: Option<u32>,
    ) -> Option<SheetRows> {
        if self.name != name {
            return None;
        }
        let (&header_row, _) = self.rows.first_key_value()?;
        let last = self.last_row();
        let available = last.checked_sub(start)? + 1;
        let max_rows = available.min(MAX_READ_CELLS / self.width);
        let count = limit.unwrap_or(DEFAULT_READ_ROWS.min(max_rows));
        if count == 0 || count > max_rows {
            return None;
        }
        // Preserve the exact positions of omitted cells and wholly blank rows.
        // Decline an oversized read instead of truncating cell values or headers.
        let end = start + count - 1;
        let mut remaining = MAX_READ_BYTES;
        let mut row = |number| {
            let cells = self.rows.get(&number);
            if let Some(cells) = cells {
                for value in cells.iter().flatten() {
                    remaining = remaining.checked_sub(value.len())?;
                }
            }
            let mut values = cells.cloned().unwrap_or_default();
            values.resize(self.width as usize, None);
            Some(values)
        };
        let label = column_label(self.width);
        let page = SheetRows {
            sheet: self.name.clone(),
            row_start: start,
            row_end: end,
            cell_range: format!("A{start}:{label}{end}"),
            header_row,
            headers: row(header_row)?,
            rows: (start..=end).map(row).collect::<Option<_>>()?,
            more: end < last,
        };
        (serde_json::to_vec(&page).ok()?.len() <= MAX_READ_BYTES).then_some(page)
    }

    fn last_row(&self) -> u32 {
        self.rows.last_key_value().map_or(0, |(&row, _)| row)
    }

    pub(in crate::store::knowledge) fn summary(&self) -> MarkdownSection {
        let first = self.rows.first_key_value().map_or(1, |(&row, _)| row);
        let last = self.last_row();
        let mut markdown = format!(
            "Sheet {} · {} rows · {} columns",
            self.name,
            last + 1 - first,
            self.width
        );
        for (&number, cells) in self.rows.iter().take(3) {
            let label = if number == first { "Headers" } else { "Sample" };
            let mut line = format!("\n\n{label} (row {number}) · ");
            for (i, cell) in cells.iter().enumerate() {
                if i > 0 {
                    line.push_str(" | ");
                }
                if let Some(value) = cell {
                    line.extend(
                        value
                            .chars()
                            .take(80)
                            .map(|c| if c.is_control() { ' ' } else { c }),
                    );
                }
                if line.len() >= 512 {
                    break;
                }
            }
            markdown.extend(line.chars().take(160));
        }
        MarkdownSection {
            markdown,
            section_path: Some(self.name.clone()),
            locator: Locator::Sheet {
                name: self.name.clone(),
                row_start: first,
                row_end: last.max(1),
            },
            extraction_method: ExtractionMethod::Parser,
            structured_evidence: StructuredEvidence::Unverifiable,
        }
    }
}

pub(in crate::store::knowledge) fn parse(
    media_type: Option<&str>,
    bytes: &[u8],
) -> Result<Vec<Sheet>> {
    ensure!(bytes.len() <= MAX_DOCUMENT_BYTES, "oversized workbook");
    let mut book = Workbook::default();
    match media_type {
        Some(XLSX) => {
            xlsx::verify(bytes)?;
            let mut reader = Xlsx::new(Cursor::new(bytes))?;
            for sheet in reader.sheets_metadata().to_vec() {
                if sheet.typ != SheetType::WorkSheet {
                    continue;
                }
                let mut cells = reader.worksheet_cells_reader(&sheet.name)?;
                book.start(sheet.name)?;
                let (row, col) = cells.dimensions().end;
                ensure!(
                    row < MAX_ROWS
                        && col < MAX_COLUMNS
                        && (row + 1) * (col + 1) <= MAX_CELLS as u32,
                    "oversized sheet dimensions"
                );
                while let Some(cell) = cells.next_cell()? {
                    let (row, col) = cell.get_position();
                    let value = Data::from(cell.get_value().clone());
                    if value != Data::Empty {
                        book.put(row + 1, col + 1, value.to_string())?;
                    }
                }
            }
        }
        Some(XLS) => {
            xls::verify(bytes)?;
            // BIFF is eager. Apply the aggregate cap before sparse-to-dense conversion.
            let mut options = XlsOptions::default();
            options.max_cells = MAX_CELLS;
            let mut reader = Xls::new_with_options(Cursor::new(bytes), options)?;
            for sheet in reader.sheets_metadata().to_vec() {
                if sheet.typ != SheetType::WorkSheet {
                    continue;
                }
                let range = reader.worksheet_range(&sheet.name)?;
                book.start(sheet.name)?;
                let (top, left) = range.start().unwrap_or_default();
                for (row, col, value) in range.used_cells() {
                    book.put(
                        top + row as u32 + 1,
                        left + col as u32 + 1,
                        value.to_string(),
                    )?;
                }
            }
        }
        Some(ODS) => ods::read(bytes, &mut book)?,
        _ => bail!("unsupported spreadsheet format"),
    }
    ensure!(!book.sheets.is_empty(), "missing worksheets");
    Ok(book.sheets)
}
