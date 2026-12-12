//! Each writable input belongs to one decision. A Button selects the fields it submits.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use metheus_protocol::bot_card::BotCardComponent;

use super::{binding, checks, field_id};
use crate::cards::{
    decisions::ResponseRule,
    graph::{Graph, overlaps},
};

pub(in crate::cards) fn validate_scopes(
    components: &[BotCardComponent],
    rules: &[ResponseRule],
    graph: &Graph<'_>,
    data: &serde_json::Value,
) -> Result<(), String> {
    let mut owners = HashMap::new();
    for rule in rules {
        for id in fields(components, rule, graph, data)?.keys() {
            if owners
                .insert(*id, &rule.group_id)
                .is_some_and(|group| group != &rule.group_id)
            {
                return Err(format!("Only one decision may include '{id}' in fieldIds."));
            }
        }
    }
    for id in components.iter().filter_map(field_id) {
        if !owners.contains_key(id) {
            return Err(format!(
                "Include input '{id}' in a response Button's fieldIds."
            ));
        }
    }
    Ok(())
}

pub(super) fn fields<'a>(
    components: &'a [BotCardComponent],
    rule: &ResponseRule,
    graph: &Graph<'_>,
    data: &serde_json::Value,
) -> Result<BTreeMap<&'a str, &'a BotCardComponent>, String> {
    let button = components
        .iter()
        .find(|component| component.id.as_str() == rule.component_id)
        .ok_or("Missing response Button.")?;
    let placement = graph.placement(&rule.component_id);
    let mut selected = BTreeMap::new();
    let mut excluded = Vec::new();
    for component in components {
        let Some(id) = field_id(component) else {
            continue;
        };
        if rule.field_ids.iter().any(|field| field == id) {
            let field = graph.placement(id);
            if field.list() != placement.list() || field.outside != placement.outside {
                return Err(format!(
                    "Input '{id}' in fieldIds must be in the same record as Button '{}'.",
                    rule.component_id
                ));
            }
            selected.insert(id, component);
        } else if let Some(path) = binding(component) {
            excluded.push(path);
        }
    }
    if selected.len() != rule.field_ids.len() {
        return Err(format!(
            "Use distinct input component IDs in fieldIds for Button '{}'.",
            rule.component_id
        ));
    }
    if excluded.is_empty() {
        return Ok(selected);
    }
    let label = components
        .iter()
        .find(|component| button.property("child") == component.id.as_str());
    // Inspect nested checks and Bot-authored context, including reads of an ancestor
    // object. A relative path in a template reads only the frozen item.
    let mut paths = BTreeSet::new();
    for component in [button]
        .into_iter()
        .chain(label)
        .chain(selected.values().copied())
    {
        for value in component.properties.values() {
            for scope in placement.scopes(data) {
                checks::collect_bindings(value, scope, &mut paths)?;
            }
        }
    }
    if paths.into_iter().any(|path| {
        (placement.outside || path.starts_with('/'))
            && excluded.iter().any(|other| overlaps(&path, other))
    }) {
        return Err(format!(
            "Button '{}' references an input outside its fieldIds.",
            rule.component_id
        ));
    }
    Ok(selected)
}
