//! Each sheet must refer to a distinct local part, so repeated references cannot
//! amplify the verified package budget or give one cell two different owners.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use xml::reader::XmlEvent;

use super::{super::office::Package, MAX_SHEETS, XLSX};

pub(super) fn verify(bytes: &[u8]) -> Result<()> {
    let mut package = Package::spreadsheet(XLSX, bytes)?;
    let mut targets = HashMap::new();
    package.read_xml("xl/_rels/workbook.xml.rels", |event| {
        if let XmlEvent::StartElement {
            name, attributes, ..
        } = event
            && name.local_name == "Relationship"
        {
            let attr = |key| {
                attributes
                    .iter()
                    .find(|a| a.name.local_name == key)
                    .map(|a| a.value.as_str())
            };
            let id = attr("Id").context("missing relationship ID")?;
            let target = attr("Target").context("missing relationship target")?;
            ensure!(
                targets.len() < 2048 && target.len() <= 1024 && !targets.contains_key(id),
                "invalid workbook relationship"
            );
            if attr("Type").is_some_and(|ty| ty.ends_with("/worksheet")) {
                ensure!(
                    matches!(attr("TargetMode"), None | Some("Internal")),
                    "external worksheet"
                );
                let part = target.strip_prefix("/xl/").unwrap_or(target);
                ensure!(
                    part.starts_with("worksheets/")
                        && part.ends_with(".xml")
                        && !part.contains(['\\', ':', '%', '?', '#'])
                        && !part.split('/').any(|s| matches!(s, "" | "." | "..")),
                    "invalid sheet path"
                );
            }
            targets.insert(
                id.to_owned(),
                target
                    .strip_prefix("/xl/")
                    .unwrap_or(target)
                    .to_ascii_lowercase(),
            );
        }
        Ok(())
    })?;
    let mut used = HashSet::new();
    package.read_xml("xl/workbook.xml", |event| {
        if let XmlEvent::StartElement {
            name, attributes, ..
        } = event
            && name.local_name == "sheet"
        {
            let id = attributes
                .iter()
                .find(|a| a.name.local_name == "id")
                .context("missing sheet reference")?;
            let path = targets
                .remove(&id.value)
                .context("unknown or repeated sheet reference")?;
            ensure!(
                used.len() < MAX_SHEETS && used.insert(path),
                "invalid or repeated sheet path"
            );
        }
        Ok(())
    })
}
