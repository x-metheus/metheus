//! Shared Office XML reader and Markdown table formatting.

use std::collections::HashSet;
use std::io::{BufReader, Cursor};

use anyhow::{Context, Result, bail, ensure};
use xml::{ParserConfig, reader::XmlEvent};
use zip::ZipArchive;

use super::super::assets::checked_archive;

/// Word starts a row on its first cell, PowerPoint on the row tag itself.
/// The readers own that delimiter and include buffered cell text in their limits.
#[derive(Default)]
pub(super) struct Table {
    pub(super) cell: String,
    pub(super) columns: usize,
    header_written: bool,
}

impl Table {
    pub(super) fn paragraph(&mut self, text: &str) {
        if !self.cell.is_empty() {
            self.cell.push_str("<br>");
        }
        self.cell.push_str(&text.replace('\n', "<br>"));
    }

    pub(super) fn finish_cell(&mut self, markdown: &mut String) {
        markdown.push(' ');
        markdown.push_str(&self.cell.replace('\\', "\\\\").replace('|', "\\|"));
        markdown.push_str(" |");
        self.cell.clear();
        self.columns += 1;
    }

    pub(super) fn finish_row(&mut self, markdown: &mut String) {
        markdown.push('\n');
        if !self.header_written {
            markdown.push('|');
            markdown.push_str(&" --- |".repeat(self.columns));
            markdown.push('\n');
            self.header_written = true;
        }
        self.columns = 0;
    }
}

pub(super) struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    visited: HashSet<usize>,
}

impl<'a> Package<'a> {
    pub(super) fn open(bytes: &'a [u8]) -> Result<Self> {
        let mut package = Self {
            archive: checked_archive(bytes)?,
            visited: HashSet::new(),
        };
        let mut root = true;
        package.read_xml("[Content_Types].xml", |event| {
            if root && let XmlEvent::StartElement { name, .. } = event {
                ensure!(name.local_name == "Types", "invalid Office content types");
                root = false;
            }
            Ok(())
        })?;
        Ok(package)
    }

    pub(super) fn spreadsheet(media_type: &str, bytes: &'a [u8]) -> Result<Self> {
        Ok(Self {
            archive: super::super::assets::checked_office_archive(media_type, bytes)?,
            visited: HashSet::new(),
        })
    }

    pub(super) fn contains(&self, part: &str) -> bool {
        self.archive.index_for_name(part).is_some()
    }

    /// Visit each part at most once so references cannot multiply the archive's
    /// verified expansion budget. The parser never resolves external entities.
    pub(super) fn read_xml(
        &mut self,
        part: &str,
        mut visit: impl FnMut(XmlEvent) -> Result<()>,
    ) -> Result<()> {
        let index = self
            .archive
            .index_for_name(part)
            .context("missing Office part")?;
        ensure!(self.visited.insert(index), "repeated Office part");
        let file = self.archive.by_index(index)?;
        let reader = ParserConfig::new()
            .allow_multiple_root_elements(false)
            .whitespace_to_characters(true)
            .cdata_to_characters(true)
            .max_entity_expansion_length(0)
            .max_entity_expansion_depth(0)
            .max_name_length(512)
            .max_attributes(256)
            .max_attribute_length(16 * 1024)
            .max_data_length(1024 * 1024)
            .create_reader(BufReader::new(file));
        let mut depth = 0;
        for event in reader {
            let event = event?;
            match &event {
                XmlEvent::Doctype { .. } => bail!("unexpected Office document type declaration"),
                XmlEvent::StartElement { namespace, .. } => {
                    depth += 1;
                    ensure!(
                        depth <= 128 && namespace.0.len() <= 256,
                        "Office XML nesting or namespace limit exceeded"
                    );
                }
                XmlEvent::EndElement { .. } => depth -= 1,
                _ => {}
            }
            visit(event)?;
        }
        Ok(())
    }
}
