//! PresentationML slide and speaker-note text in presentation order.

use anyhow::{Result, ensure};
use xml::{attribute::OwnedAttribute, name::OwnedName, reader::XmlEvent};

use super::{ExtractionMethod, Locator, MarkdownSection, office::Package};

mod relationships;

const MAX_MARKDOWN_BYTES: usize = 16 * 1024 * 1024;

pub(in crate::store::knowledge) fn parse_pptx(bytes: &[u8]) -> Result<Vec<MarkdownSection>> {
    let mut package = Package::open(bytes)?;
    let mut sections = Vec::new();
    let mut remaining = MAX_MARKDOWN_BYTES;
    for (index, slide) in relationships::slides(&mut package)?.into_iter().enumerate() {
        let mut markdown = read_text(
            &mut package,
            &format!("ppt/slides/{slide}"),
            "sld",
            remaining,
        )?;
        if let Some(notes) = relationships::notes(&mut package, &slide)? {
            let notes = read_text(
                &mut package,
                &format!("ppt/notesSlides/{notes}"),
                "notes",
                remaining - markdown.len(),
            )?;
            if !notes.is_empty() {
                markdown.push_str("**Speaker notes**\n\n");
                markdown.push_str(&notes);
            }
        }
        ensure!(
            markdown.len() <= remaining,
            "PowerPoint text limit exceeded"
        );
        remaining -= markdown.len();
        if !markdown.is_empty() {
            let number = u32::try_from(index + 1)?;
            sections.push(MarkdownSection {
                markdown,
                section_path: Some(format!("Slide {number}")),
                locator: Locator::Slide(number),
                extraction_method: ExtractionMethod::Parser,
            });
        }
    }
    ensure!(!sections.is_empty(), "missing presentation text");
    Ok(sections)
}

fn presentation(name: &OwnedName) -> &str {
    match name.namespace.as_deref() {
        Some(
            "http://schemas.openxmlformats.org/presentationml/2006/main"
            | "http://purl.oclc.org/ooxml/presentationml/main",
        ) => &name.local_name,
        _ => "",
    }
}

fn drawing(name: &OwnedName) -> &str {
    match name.namespace.as_deref() {
        Some(
            "http://schemas.openxmlformats.org/drawingml/2006/main"
            | "http://purl.oclc.org/ooxml/drawingml/main",
        ) => &name.local_name,
        _ => "",
    }
}

fn attribute<'a>(attrs: &'a [OwnedAttribute], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| a.name.namespace.is_none() && a.name.local_name == key)
        .map(|a| a.value.as_str())
}

#[derive(Default)]
struct Text {
    markdown: String,
    title: bool,
    skip: bool,
    paragraph: Paragraph,
    numbers: [u32; 9],
    table: Option<Table>,
}

#[derive(Default)]
struct Paragraph {
    text: String,
    level: usize,
    marker: Option<String>,
}

#[derive(Default)]
struct Table {
    cell: String,
    columns: usize,
    header_written: bool,
}

fn read_text(package: &mut Package<'_>, part: &str, root: &str, limit: usize) -> Result<String> {
    let mut text = Text::default();
    let mut depth = 0;
    let mut in_body = false;
    let mut found_tree = false;
    let mut in_tree = false;
    let mut in_paragraph = false;
    let mut in_run = false;
    package.read_xml(part, |event| {
        match event {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                depth += 1;
                match (depth, presentation(&name)) {
                    (1, tag) => ensure!(tag == root, "unexpected PowerPoint part root"),
                    (2, "cSld") => in_body = true,
                    (3, "spTree") if in_body => {
                        ensure!(!found_tree, "duplicate PowerPoint shape tree");
                        found_tree = true;
                        in_tree = true;
                    }
                    (_, "ph") if in_tree => {
                        let kind = attribute(&attributes, "type");
                        text.title = matches!(kind, Some("title" | "ctrTitle"));
                        text.skip =
                            matches!(kind, Some("dt" | "ftr" | "hdr" | "sldNum" | "sldImg"));
                    }
                    _ => {}
                }
                if in_tree && !text.skip {
                    let tag = drawing(&name);
                    match tag {
                        "p" => {
                            ensure!(!in_paragraph, "nested PowerPoint paragraph");
                            in_paragraph = true;
                        }
                        "t" if in_paragraph => in_run = true,
                        _ => {}
                    }
                    // List defaults in a:lstStyle are not paragraph markers.
                    if in_paragraph || matches!(tag, "tbl" | "tr") {
                        text.start(tag, &attributes)?;
                    }
                }
            }
            XmlEvent::Characters(data) if in_run => text.paragraph.text.push_str(&data),
            XmlEvent::EndElement { name } => {
                match (depth, presentation(&name)) {
                    (2, "cSld") => in_body = false,
                    (3, "spTree") => in_tree = false,
                    (_, "sp") if in_tree => {
                        text.separate();
                        text.title = false;
                        text.skip = false;
                        text.numbers.fill(0);
                    }
                    _ => {}
                }
                depth -= 1;
                if in_tree && !text.skip {
                    let tag = drawing(&name);
                    match tag {
                        "p" => in_paragraph = false,
                        "t" => in_run = false,
                        _ => {}
                    }
                    text.end(tag);
                }
            }
            _ => {}
        }
        ensure!(
            text.markdown.len()
                + text.paragraph.text.len()
                + text.table.as_ref().map_or(0, |t| t.cell.len())
                <= limit,
            "PowerPoint text limit exceeded"
        );
        Ok(())
    })?;
    ensure!(found_tree, "missing PowerPoint shape tree");
    Ok(text.markdown)
}

impl Text {
    fn start(&mut self, tag: &str, attrs: &[OwnedAttribute]) -> Result<()> {
        let p = &mut self.paragraph;
        match tag {
            "br" => p.text.push('\n'),
            "pPr" if let Some(level) = attribute(attrs, "lvl") => {
                p.level = level.parse()?;
                ensure!(p.level < self.numbers.len(), "invalid slide list level");
                p.marker = Some("- ".into());
            }
            "buNone" => p.marker = None,
            "buChar" | "buBlip" => p.marker = Some("- ".into()),
            "buAutoNum" => {
                let next = &mut self.numbers[p.level];
                *next = attribute(attrs, "startAt")
                    .map(str::parse::<u16>)
                    .transpose()?
                    .map_or(*next + 1, u32::from);
                p.marker = Some(format!("{next}. "));
            }
            "tbl" => {
                ensure!(self.table.is_none(), "nested PowerPoint table");
                self.table = Some(Table::default());
                self.separate();
            }
            "tr" if self.table.is_some() => self.markdown.push('|'),
            _ => {}
        }
        Ok(())
    }

    fn end(&mut self, tag: &str) {
        if tag == "p" {
            self.finish_paragraph();
        } else if let Some(table) = &mut self.table {
            match tag {
                "tc" => {
                    table.columns += 1;
                    self.markdown.push(' ');
                    self.markdown
                        .push_str(&table.cell.replace('\\', "\\\\").replace('|', "\\|"));
                    self.markdown.push_str(" |");
                    table.cell.clear();
                }
                "tr" => {
                    self.markdown.push('\n');
                    if !table.header_written {
                        self.markdown.push('|');
                        self.markdown.push_str(&" --- |".repeat(table.columns));
                        self.markdown.push('\n');
                        table.header_written = true;
                    }
                    table.columns = 0;
                }
                "tbl" => {
                    self.markdown.push('\n');
                    self.table = None;
                }
                _ => {}
            }
        }
    }

    fn separate(&mut self) {
        if self.markdown.ends_with('\n') && !self.markdown.ends_with("\n\n") {
            self.markdown.push('\n');
        }
    }

    fn finish_paragraph(&mut self) {
        let p = std::mem::take(&mut self.paragraph);
        let text = p.text.trim();
        if text.is_empty() {
            return;
        }
        if let Some(table) = &mut self.table {
            if !table.cell.is_empty() {
                table.cell.push_str("<br>");
            }
            table.cell.push_str(&text.replace('\n', "<br>"));
            return;
        }
        self.numbers[p.level + 1..].fill(0);
        if let Some(marker) = &p.marker {
            self.markdown.push_str(&"    ".repeat(p.level));
            self.markdown.push_str(marker);
        } else {
            self.separate();
            self.numbers.fill(0);
        }
        // A Markdown heading would append the title to the physical slide path.
        if self.title {
            self.markdown.push_str("**");
        }
        for (index, line) in text.lines().enumerate() {
            if index > 0 {
                self.markdown.push_str("  \n");
            }
            let line = line.trim();
            if line.starts_with(['#', '=', '-', '`', '~']) {
                self.markdown.push('\\');
            }
            self.markdown.push_str(line);
        }
        if self.title {
            self.markdown.push_str("**");
        }
        self.markdown.push('\n');
        if p.marker.is_none() {
            self.markdown.push('\n');
        }
    }
}
