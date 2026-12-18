//! Resolve Word style and numbering IDs before reading the document body.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, ensure};

use super::{Event, Package, attribute, read_word};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum List {
    Bullet,
    Number,
    Definition(u32),
}

#[derive(Default)]
pub(super) struct Properties {
    headings: HashMap<String, usize>,
    numbers: HashMap<u32, u32>,
    ordered: HashSet<(u32, u8)>,
    counters: HashMap<(List, u8), usize>,
}

impl Properties {
    pub(super) fn load(package: &mut Package<'_>) -> Result<Self> {
        let mut props = Self::default();
        if package.contains("word/styles.xml") {
            props.styles(package)?;
        }
        if package.contains("word/numbering.xml") {
            props.numbering(package)?;
        }
        Ok(props)
    }

    fn styles(&mut self, package: &mut Package<'_>) -> Result<()> {
        let mut style = None;
        let mut heading = None;
        read_word(package, "word/styles.xml", "styles", |event| {
            match event {
                Event::Start("style", attrs) => {
                    style = attribute(attrs, "styleId").map(str::to_owned);
                    heading = None;
                }
                Event::Start("name", attrs) => heading = named_heading(attribute(attrs, "val")),
                Event::Start("outlineLvl", attrs) => heading = outline(attribute(attrs, "val")),
                Event::End("style") => {
                    if let (Some(id), Some(level)) = (style.take(), heading) {
                        ensure!(self.headings.len() < 8192, "too many Word heading styles");
                        self.headings.insert(id, level);
                    }
                }
                _ => {}
            }
            Ok(())
        })
    }

    fn numbering(&mut self, package: &mut Package<'_>) -> Result<()> {
        let mut definition = None;
        let mut level = None;
        let mut number = None;
        read_word(package, "word/numbering.xml", "numbering", |event| {
            match event {
                Event::Start("abstractNum", attrs) => {
                    definition = attribute(attrs, "abstractNumId").and_then(|v| v.parse().ok())
                }
                Event::Start("lvl", attrs) => {
                    level = attribute(attrs, "ilvl").and_then(|v| v.parse().ok())
                }
                Event::Start("numFmt", attrs) => {
                    if let (Some(id), Some(indent), Some(fmt)) =
                        (definition, level, attribute(attrs, "val"))
                        && !matches!(fmt, "bullet" | "none")
                    {
                        self.ordered.insert((id, indent));
                    }
                }
                Event::End("abstractNum") => definition = None,
                Event::End("lvl") => level = None,
                Event::Start("num", attrs) => {
                    number = attribute(attrs, "numId").and_then(|v| v.parse().ok())
                }
                Event::Start("abstractNumId", attrs) => {
                    if let (Some(id), Some(value)) = (number, attribute(attrs, "val")) {
                        self.numbers.insert(id, value.parse()?);
                    }
                }
                Event::End("num") => number = None,
                _ => {}
            }
            ensure!(
                self.numbers.len() + self.ordered.len() <= 65536,
                "too many Word numbering definitions"
            );
            Ok(())
        })
    }

    pub(super) fn heading(&self, style: &str) -> Option<usize> {
        self.headings
            .get(style)
            .copied()
            .or_else(|| named_heading(Some(style)))
    }

    pub(super) fn marker(&mut self, list: List, level: u8) -> String {
        let ordered = match list {
            List::Bullet => false,
            List::Number => true,
            List::Definition(id) => self
                .numbers
                .get(&id)
                .is_some_and(|definition| self.ordered.contains(&(*definition, level))),
        };
        if ordered {
            let n = self.counters.entry((list, level)).or_default();
            *n += 1;
            format!("{n}. ")
        } else {
            "- ".into()
        }
    }
}

fn named_heading(name: Option<&str>) -> Option<usize> {
    let name = name?.to_ascii_lowercase();
    name.strip_prefix("heading")
        .or_else(|| name.strip_prefix("标题"))?
        .trim()
        .parse()
        .ok()
        .filter(|n| (1..=9).contains(n))
}

pub(super) fn outline(value: Option<&str>) -> Option<usize> {
    value?
        .parse::<usize>()
        .ok()
        .filter(|level| *level < 9)
        .map(|level| level + 1)
}
