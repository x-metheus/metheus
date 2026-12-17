//! Serialize the same visible DOM as browsing, before excerpt truncation.

use std::fmt::Write;

use ego_tree::iter::Edge;
use metheus_protocol::library::MAX_DOCUMENT_BYTES;
use scraper::{Html, Node, node::Element};
use url::Url;

use super::{Failure, network};

pub(super) fn render(document: &Html, base: &Url) -> Result<String, Failure> {
    // Walk iteratively, including for deeply nested untrusted markup. Relative
    // links and indentation can expand well beyond the HTTP input bound.
    let mut md = Markdown::default();
    for edge in document.root_element().traverse() {
        let (node, open) = match edge {
            Edge::Open(node) => (node, true),
            Edge::Close(node) => (node, false),
        };
        match node.value() {
            Node::Text(text) if open => md.text(text),
            Node::Element(element) => md.element(element, open, base),
            _ => continue,
        }
        if md.output.len() > MAX_DOCUMENT_BYTES {
            return Err(Failure::TooLarge);
        }
    }
    if !md.readable {
        return Err(Failure::EmptyPage);
    }
    md.output.truncate(md.output.trim_end().len());
    Ok(md.output)
}

#[derive(Default)]
struct Markdown {
    output: String,
    readable: bool,
    space: bool,
    lists: Vec<Option<u32>>,
    tables: Vec<Table>,
    literal: Option<(&'static str, usize)>,
    link: Option<String>,
}

#[derive(Default)]
struct Table {
    columns: usize,
    header_written: bool,
}

fn destination(base: &Url, href: &str) -> Option<String> {
    let url = base.join(href).ok()?;
    let public = network::public_url(url.clone()).ok()?;
    // A fragment or empty href must not expand to the private source URI.
    let target = if public == *base {
        format!("#{}", url.fragment()?)
    } else {
        url.into()
    };
    Some(target.replace('(', "%28").replace(')', "%29"))
}

impl Markdown {
    fn newline(&mut self, paragraph: bool) {
        self.space = false;
        if !self.output.is_empty() {
            if !self.output.ends_with('\n') {
                self.output.push('\n');
            }
            if paragraph && !self.output.ends_with("\n\n") {
                self.output.push('\n');
            }
        }
    }

    fn space(&mut self) {
        if self.space && !self.output.is_empty() && !self.output.ends_with(char::is_whitespace) {
            self.output.push(' ');
        }
        self.space = false;
    }

    fn text(&mut self, text: &str) {
        self.readable |= !text.trim().is_empty();
        if self.literal.is_some() {
            self.output.push_str(text);
            return;
        }
        for ch in text.chars() {
            if ch.is_whitespace() {
                self.space = true;
                continue;
            }
            self.space();
            if matches!(
                ch,
                '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' | '#'
            ) {
                self.output.push('\\');
            }
            self.output.push(ch);
        }
    }

    fn element(&mut self, element: &Element, open: bool, base: &Url) {
        let name = element.name();
        if let Some((tag, start)) = self.literal {
            if !open && name == tag {
                self.literal = None;
                let text = self.output.split_off(start);
                let block = tag == "pre";
                let longest = text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
                let fence = "`".repeat((longest + 1).max(if block { 3 } else { 1 }));
                self.output.push_str(&fence);
                if block {
                    self.output.push('\n');
                }
                self.output.push_str(&text);
                if block {
                    self.newline(false);
                }
                self.output.push_str(&fence);
                if block {
                    self.newline(true);
                }
            }
            return;
        }
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.newline(true);
                if open {
                    self.output
                        .push_str(&"#".repeat((name.as_bytes()[1] - b'0') as usize));
                    self.output.push(' ');
                }
            }
            "p" | "div" | "section" | "article" | "blockquote" | "main" | "header" | "footer"
            | "hr" => {
                if self.lists.is_empty() && self.tables.is_empty() {
                    self.newline(true);
                } else {
                    self.space = true;
                }
            }
            "br" if open && self.tables.is_empty() => self.newline(false),
            "br" => self.space = true,
            "pre" | "code" if open => {
                if name == "pre" {
                    self.newline(true);
                    self.literal = Some(("pre", self.output.len()));
                } else {
                    self.space();
                    self.literal = Some(("code", self.output.len()));
                }
            }
            "ul" | "ol" => {
                if open {
                    self.newline(self.lists.is_empty());
                    self.lists.push((name == "ol").then(|| {
                        element
                            .attr("start")
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(1)
                    }));
                } else {
                    self.lists.pop();
                    self.newline(self.lists.is_empty());
                }
            }
            "li" if open => {
                self.newline(false);
                self.output
                    .push_str(&"   ".repeat(self.lists.len().saturating_sub(1)));
                if let Some(Some(number)) = self.lists.last_mut() {
                    let _ = write!(self.output, "{number}. ");
                    *number = number.saturating_add(1);
                } else {
                    self.output.push_str("- ");
                }
            }
            "a" if open => {
                self.link = element
                    .attr("href")
                    .and_then(|href| destination(base, href));
                if self.link.is_some() {
                    self.space();
                    self.output.push('[');
                }
            }
            "a" => {
                if let Some(href) = self.link.take() {
                    let _ = write!(self.output, "]({href})");
                }
            }
            "table" => {
                self.newline(true);
                if open {
                    self.tables.push(Table::default());
                } else {
                    self.tables.pop();
                }
            }
            "tr" if !self.tables.is_empty() => {
                self.newline(false);
                let table = self.tables.last_mut().expect("table row");
                if open {
                    table.columns = 0;
                    self.output.push('|');
                } else if !table.header_written && table.columns > 0 {
                    self.output.push('|');
                    self.output.push_str(&" --- |".repeat(table.columns));
                    table.header_written = true;
                    self.newline(false);
                }
            }
            "td" | "th" if !self.tables.is_empty() => {
                self.space = false;
                if open {
                    self.tables.last_mut().expect("table cell").columns += 1;
                    self.output.push(' ');
                } else {
                    self.output.push_str(" |");
                }
            }
            _ => {}
        }
    }
}
