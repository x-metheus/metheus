//! Follow only the presentation's slide list and each slide's own notes relationship.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use xml::reader::XmlEvent;

use super::{Package, attribute, presentation};

const RELATIONSHIPS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships";

pub(super) fn slides(package: &mut Package<'_>) -> Result<Vec<String>> {
    let mut targets = relationships(package, "ppt/_rels/presentation.xml.rels", "slide")?;
    let mut slides = Vec::new();
    let mut ids = HashSet::new();
    let mut depth = 0;
    let mut in_list = false;
    package.read_xml("ppt/presentation.xml", |event| {
        match event {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                depth += 1;
                let tag = presentation(&name);
                match depth {
                    1 => ensure!(tag == "presentation", "unexpected presentation root"),
                    2 if tag == "sldIdLst" => {
                        ensure!(slides.is_empty(), "duplicate slide list");
                        in_list = true;
                    }
                    3 if in_list => {
                        ensure!(tag == "sldId", "unexpected slide list entry");
                        let id = attribute(&attributes, "id")
                            .context("missing slide id")?
                            .parse::<u32>()?;
                        ensure!(ids.insert(id), "duplicate slide id");
                        let reference = attributes
                            .iter()
                            .find(|a| {
                                a.name.local_name == "id"
                                    && matches!(a.name.namespace.as_deref(), Some(OFFICE | STRICT))
                            })
                            .context("missing slide reference")?;
                        slides.push(
                            targets
                                .remove(&reference.value)
                                .context("unknown or repeated slide reference")?,
                        );
                    }
                    _ => {}
                }
            }
            XmlEvent::EndElement { .. } => {
                if depth == 2 && in_list {
                    ensure!(!slides.is_empty(), "empty slide list");
                    in_list = false;
                }
                depth -= 1;
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(slides)
}

pub(super) fn notes(package: &mut Package<'_>, slide: &str) -> Result<Option<String>> {
    let part = format!("ppt/slides/_rels/{slide}.rels");
    if !package.contains(&part) {
        return Ok(None);
    }
    let targets = relationships(package, &part, "notesSlide")?;
    ensure!(targets.len() <= 1, "ambiguous speaker notes");
    Ok(targets.into_values().next())
}

fn relationships(
    package: &mut Package<'_>,
    part: &str,
    kind: &str,
) -> Result<HashMap<String, String>> {
    let mut targets = HashMap::new();
    let mut ids = HashSet::new();
    let mut depth = 0;
    package.read_xml(part, |event| {
        match event {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                depth += 1;
                ensure!(
                    name.namespace.as_deref() == Some(RELATIONSHIPS),
                    "unexpected relationship namespace"
                );
                if depth == 1 {
                    ensure!(
                        name.local_name == "Relationships",
                        "unexpected relationship root"
                    );
                    return Ok(());
                }
                ensure!(
                    depth == 2 && name.local_name == "Relationship",
                    "invalid relationship"
                );
                let id = attribute(&attributes, "Id").context("missing relationship id")?;
                ensure!(
                    !id.is_empty() && ids.len() < 65536 && ids.insert(id.to_owned()),
                    "invalid or duplicate relationship id"
                );
                let ty = attribute(&attributes, "Type").context("missing relationship type")?;
                let target =
                    attribute(&attributes, "Target").context("missing relationship target")?;
                if matches!(ty.rsplit_once('/'), Some((OFFICE | STRICT, name)) if name == kind) {
                    ensure!(
                        matches!(
                            attribute(&attributes, "TargetMode"),
                            None | Some("Internal")
                        ),
                        "external PowerPoint part"
                    );
                    // Only accept a single file in the expected package directory. Never
                    // resolve arbitrary URIs, percent escapes or parent path components.
                    let file = if kind == "slide" {
                        target
                            .strip_prefix("slides/")
                            .or_else(|| target.strip_prefix("/ppt/slides/"))
                    } else {
                        target
                            .strip_prefix("../notesSlides/")
                            .or_else(|| target.strip_prefix("/ppt/notesSlides/"))
                    }
                    .context("unexpected PowerPoint target")?;
                    ensure!(
                        file.ends_with(".xml") && !file.contains(['/', '\\', ':', '%', '?', '#']),
                        "unsafe PowerPoint target"
                    );
                    targets.insert(id.to_owned(), file.to_owned());
                }
            }
            XmlEvent::EndElement { .. } => depth -= 1,
            _ => {}
        }
        Ok(())
    })?;
    Ok(targets)
}
