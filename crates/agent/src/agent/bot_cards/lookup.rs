//! Project the local references of each shipped schema once, for validation and lookup.

use std::{collections::HashSet, sync::Arc};

use rig_core::{
    conversation::Author,
    message::{Message, ToolResultContent, UserContent},
};
use rig_harness::prelude::*;
use serde_json::{Map, Value, json};

use super::{CARD_COMPONENTS, CATALOG, ComponentReference, property_reference, unknown_component};

pub(super) fn references(schema: &Value, definitions: &Value) -> Value {
    fn visit(schema: &Value, definitions: &Value, found: &mut Map<String, Value>) {
        match schema {
            Value::Object(fields) => {
                if let Some(reference) = fields.get("$ref").and_then(Value::as_str) {
                    let name = reference
                        .strip_prefix("#/$defs/")
                        .expect("local catalog reference");
                    if !found.contains_key(name) {
                        let definition = definitions
                            .get(name)
                            .expect("registered catalog definition");
                        found.insert(name.to_owned(), definition.clone());
                        visit(definition, definitions, found);
                    }
                }
                for field in fields.values() {
                    visit(field, definitions, found);
                }
            }
            Value::Array(items) => {
                for item in items {
                    visit(item, definitions, found);
                }
            }
            _ => {}
        }
    }
    let mut found = Map::new();
    visit(schema, definitions, &mut found);
    Value::Object(found)
}

impl ComponentReference {
    pub(super) fn lookup(&self) -> Result<Value, String> {
        if self.components.is_empty() && self.functions.is_empty() {
            return Err("Request at least one component or function name.".into());
        }
        let mut result = Map::new();
        let mut definitions = Map::new();
        for (section, names, catalog) in [
            ("components", &self.components, &CATALOG.components),
            ("functionArguments", &self.functions, &CATALOG.functions),
        ] {
            let mut selected = Map::new();
            for name in names {
                if selected.contains_key(name) {
                    continue;
                }
                let schema = catalog.get(name).ok_or_else(|| {
                    if section == "components" {
                        return unknown_component(name);
                    }
                    let functions = catalog
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("Unknown Bot Card function '{name}'. Supported functions: {functions}.")
                })?;
                selected.insert(name.clone(), json!(property_reference(schema)));
                for (key, definition) in schema["$defs"].as_object().expect("schema definitions") {
                    definitions.entry(key).or_insert_with(|| definition.clone());
                }
            }
            if !selected.is_empty() {
                result.insert(section.into(), Value::Object(selected));
            }
        }
        if !definitions.is_empty() {
            result.insert("$defs".into(), Value::Object(definitions));
        }
        Ok(Value::Object(result))
    }
}

// Work on the fitted outbound copy. A truncated or dropped result cannot supply
// definitions, and the next request can recover them from the original exchange.
pub(super) fn reuse_visible_definitions(
    mut calls: Query<(&CallOf, &mut ModelRequest), (With<TurnCall>, Added<Admitted>)>,
    turns: Query<&Turn>,
) {
    for (&CallOf(turn), mut request) in &mut calls {
        let (Ok(turn), Some(history)) = (turns.get(turn), &mut request.history) else {
            continue;
        };
        let mut seen = HashSet::new();
        for index in history.start_of(turn.start)..history.messages().len() {
            let Message::User { content } = history.messages()[index].as_ref() else {
                continue;
            };
            if !content.iter().any(|part| {
                part.as_tool_result().is_some_and(|result| {
                    result.name.as_str() == CARD_COMPONENTS && !result.is_error
                })
            }) {
                continue;
            }
            let mut entry = history.entry(index).expect("current request entry");
            let Message::User { content } = Arc::make_mut(&mut entry.message) else {
                unreachable!()
            };
            let mut changed = false;
            for part in content {
                if let UserContent::ToolResult(result) = part
                    && result.name.as_str() == CARD_COMPONENTS
                    && !result.is_error
                    && let [
                        ToolResultContent::Json {
                            value: Value::Object(schema),
                        },
                    ] = result.content.as_mut_slice()
                {
                    let mut reused = false;
                    for section in ["components", "functionArguments", "$defs"] {
                        if let Some(Value::Object(fields)) = schema.get_mut(section) {
                            let count = fields.len();
                            fields.retain(|key, _| seen.insert((section, key.clone())));
                            reused |= fields.len() < count;
                            if fields.is_empty() {
                                schema.remove(section);
                            }
                        }
                    }
                    if reused {
                        schema.insert(
                            "reuse".into(),
                            json!("See earlier card_components results for omitted definitions."),
                        );
                        changed = true;
                    }
                }
            }
            if changed {
                history.restore(index..index + 1, [entry], Author::plugin(CARD_COMPONENTS));
            }
        }
    }
}
