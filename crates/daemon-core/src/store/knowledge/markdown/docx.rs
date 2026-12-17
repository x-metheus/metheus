//! Convert WordprocessingML to the same Markdown blocks as text uploads.

use std::collections::HashMap;

use anyhow::{Result, ensure};
use xml::{attribute::OwnedAttribute, reader::XmlEvent};

use super::{ChunkBudget, ExtractionMethod, Locator, MarkdownSection, office::Package};
use properties::{List, Properties};

mod properties;

const MAX_MARKDOWN_BYTES: usize = 16 * 1024 * 1024;

pub(in crate::store::knowledge) fn parse_docx(bytes: &[u8]) -> Result<Vec<MarkdownSection>> {
    let mut package = Package::open(bytes)?;
    let mut document = Document {
        properties: Properties::load(&mut package)?,
        ..Document::default()
    };
    if package.contains("word/footnotes.xml") {
        document.footnotes = footnotes(&mut package)?;
    }
    read_word(&mut package, "word/document.xml", "document", |event| {
        document.consume(event)
    })?;
    document.flush_section()?;
    ensure!(!document.sections.is_empty(), "missing Word body text");
    Ok(document.sections)
}

enum Event<'a> {
    Start(&'a str, &'a [OwnedAttribute]),
    End(&'a str),
    Text(&'a str),
}

fn word(namespace: Option<&str>) -> bool {
    matches!(
        namespace,
        Some(
            "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                | "http://purl.oclc.org/ooxml/wordprocessingml/main"
        )
    )
}

fn attribute<'a>(attrs: &'a [OwnedAttribute], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| a.name.local_name == key && word(a.name.namespace.as_deref()))
        .map(|a| a.value.as_str())
}

fn read_word(
    package: &mut Package<'_>,
    part: &str,
    root: &str,
    mut visit: impl FnMut(Event<'_>) -> Result<()>,
) -> Result<()> {
    let mut first = true;
    let mut in_text = false;
    package.read_xml(part, |event| {
        match event {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                let is_word = word(name.namespace.as_deref());
                if first {
                    ensure!(
                        is_word && name.local_name == root,
                        "unexpected Word part root"
                    );
                    first = false;
                }
                if is_word {
                    let tag = name.local_name.as_str();
                    match tag {
                        "t" => in_text = true,
                        "br" | "cr" => visit(Event::Text("\n"))?,
                        "tab" => visit(Event::Text("\t"))?,
                        _ => visit(Event::Start(tag, &attributes))?,
                    }
                }
            }
            XmlEvent::Characters(text) if in_text => visit(Event::Text(&text))?,
            XmlEvent::EndElement { name } if word(name.namespace.as_deref()) => {
                if name.local_name == "t" {
                    in_text = false;
                } else {
                    visit(Event::End(&name.local_name))?;
                }
            }
            _ => {}
        }
        Ok(())
    })
}

fn footnotes(package: &mut Package<'_>) -> Result<HashMap<u32, String>> {
    let mut notes = HashMap::new();
    let mut current = None;
    let mut note = String::new();
    read_word(package, "word/footnotes.xml", "footnotes", |event| {
        match event {
            Event::Start("footnote", attrs) => {
                current = match attribute(attrs, "type") {
                    None | Some("normal") => attribute(attrs, "id").and_then(|id| id.parse().ok()),
                    _ => None,
                };
                note.clear();
            }
            Event::Text(text) => note.push_str(text),
            Event::End("p") => note.push(' '),
            Event::End("footnote") => {
                if let Some(id) = current.take() {
                    ensure!(notes.len() < 65536, "too many Word footnotes");
                    notes.insert(id, std::mem::take(&mut note));
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(notes)
}

#[derive(Default)]
struct Document {
    markdown: String,
    in_body: bool,
    sections: Vec<MarkdownSection>,
    headings: Vec<(usize, String)>,
    published_bytes: usize,
    paragraph: Paragraph,
    table: Option<Table>,
    properties: Properties,
    footnotes: HashMap<u32, String>,
    definitions: String,
}

#[derive(Default)]
struct Paragraph {
    text: String,
    heading: Option<usize>,
    list: Option<List>,
    indent: u8,
}

#[derive(Default)]
struct Table {
    cell: String,
    columns: usize,
    header_written: bool,
}

impl Document {
    fn consume(&mut self, event: Event<'_>) -> Result<()> {
        let p = &mut self.paragraph;
        match event {
            Event::Start("body", _) => self.in_body = true,
            Event::End("body") => self.in_body = false,
            _ if !self.in_body => return Ok(()),
            Event::Start("pStyle", attrs) => {
                if let Some(style) = attribute(attrs, "val") {
                    p.heading = self.properties.heading(style);
                    if style.starts_with("ListBullet") {
                        p.list = Some(List::Bullet);
                    } else if style.starts_with("ListNumber") {
                        p.list = Some(List::Number);
                    }
                }
            }
            Event::Start("outlineLvl", attrs) => {
                p.heading = properties::outline(attribute(attrs, "val"))
            }
            Event::Start("numId", attrs) => {
                p.list = attribute(attrs, "val")
                    .and_then(|v| v.parse().ok())
                    .filter(|n| *n != 0)
                    .map(List::Definition)
            }
            Event::Start("ilvl", attrs) => {
                p.indent = attribute(attrs, "val")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0)
                    .min(8)
            }
            Event::Text(text) => p.text.push_str(text),
            Event::Start("footnoteReference", attrs) => {
                if let Some(id) = attribute(attrs, "id").and_then(|v| v.parse::<u32>().ok()) {
                    p.text.push_str(&format!("[^{id}]"));
                    // Emit a definition only once, next to its first reference. A
                    // repeated reference must not multiply a large note's text.
                    if let Some(note) = self.footnotes.remove(&id) {
                        self.definitions
                            .push_str(&format!("[^{id}]: {}\n\n", note.trim()));
                    }
                }
            }
            Event::End("p") => self.finish_paragraph()?,
            Event::Start("tbl", _) => {
                ensure!(self.table.is_none(), "nested Word table");
                self.table = Some(Table::default());
            }
            Event::End("tc") => {
                if let Some(table) = &mut self.table {
                    if table.columns == 0 {
                        self.markdown.push('|');
                    }
                    self.markdown.push(' ');
                    self.markdown
                        .push_str(&table.cell.replace('\\', "\\\\").replace('|', "\\|"));
                    self.markdown.push_str(" |");
                    table.columns += 1;
                    table.cell.clear();
                }
            }
            Event::End("tr") => {
                if let Some(table) = &mut self.table {
                    self.markdown.push('\n');
                    if !table.header_written {
                        self.markdown.push('|');
                        self.markdown.push_str(&" --- |".repeat(table.columns));
                        self.markdown.push('\n');
                        table.header_written = true;
                    }
                    table.columns = 0;
                }
            }
            Event::End("tbl") => {
                self.table = None;
                self.markdown.push('\n');
                self.flush_notes();
            }
            _ => {}
        }
        ensure!(
            self.published_bytes
                + self.markdown.len()
                + self.paragraph.text.len()
                + self.definitions.len()
                + self.table.as_ref().map_or(0, |table| table.cell.len())
                <= MAX_MARKDOWN_BYTES,
            "Word text limit exceeded"
        );
        Ok(())
    }

    fn finish_paragraph(&mut self) -> Result<()> {
        let p = std::mem::take(&mut self.paragraph);
        let text = p.text.trim();
        if text.is_empty() {
            return Ok(());
        }
        if let Some(table) = &mut self.table {
            if !table.cell.is_empty() {
                table.cell.push_str("<br>");
            }
            table.cell.push_str(&text.replace('\n', "<br>"));
            return Ok(());
        }
        if let Some(level) = p.heading {
            self.flush_section()?;
            let title = text.replace('\n', " ");
            self.headings.retain(|(ancestor, _)| *ancestor < level);
            self.headings.push((
                level,
                title
                    .chars()
                    .take(ChunkBudget::default().max_tokens)
                    .collect(),
            ));
            self.markdown.push_str(&"#".repeat(level.min(6)));
            self.markdown.push(' ');
            for ch in title.chars() {
                if "\\`*_[]<>#&".contains(ch) {
                    self.markdown.push('\\');
                }
                self.markdown.push(ch);
            }
            self.markdown.push_str("\n\n");
        } else {
            if let Some(id) = p.list {
                self.markdown
                    .push_str(&"    ".repeat(usize::from(p.indent)));
                self.markdown
                    .push_str(&self.properties.marker(id, p.indent));
            } else if self.markdown.ends_with('\n') && !self.markdown.ends_with("\n\n") {
                self.markdown.push('\n');
            }
            // A literal Word paragraph must not introduce a Markdown heading.
            for line in text.lines() {
                if line.starts_with(['#', '=', '-', '`', '~']) {
                    self.markdown.push('\\');
                }
                self.markdown.push_str(line);
                self.markdown.push('\n');
            }
            if p.list.is_none() {
                self.markdown.push('\n');
            }
        }
        self.flush_notes();
        Ok(())
    }

    fn flush_section(&mut self) -> Result<()> {
        if self.markdown.trim().is_empty() {
            return Ok(());
        }
        // Word has nine outline levels, Markdown six. Supply the actual
        // ancestors as the base and let the chunker append this heading.
        let section_path = self.headings.split_last().and_then(|(_, parents)| {
            (!parents.is_empty()).then(|| {
                parents
                    .iter()
                    .map(|(_, title)| title.as_str())
                    .collect::<Vec<_>>()
                    .join(" > ")
            })
        });
        self.published_bytes += self.markdown.len() + section_path.as_ref().map_or(0, String::len);
        ensure!(
            self.sections.len() < 16384 && self.published_bytes <= MAX_MARKDOWN_BYTES,
            "Word section limit exceeded"
        );
        self.sections.push(MarkdownSection {
            markdown: std::mem::take(&mut self.markdown),
            section_path,
            locator: Locator::Document,
            extraction_method: ExtractionMethod::Parser,
        });
        Ok(())
    }

    fn flush_notes(&mut self) {
        self.markdown.push_str(&self.definitions);
        self.definitions.clear();
    }
}
