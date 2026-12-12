//! Project the local references of each shipped schema once, for validation and lookup.

use std::collections::HashSet;

use rig_core::{
    conversation::Author,
    message::{Message, ToolResultContent, UserContent},
};
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    CARD_COMPONENTS, CATALOG, Catalog, ComponentReference, SHOW_CARD, property_reference,
    unknown_component,
};

// A name is shareable only if its entire dependency graph agrees. For example,
// the two DynamicString schemas look identical but reference different FunctionCalls.
pub(super) fn include_extension(catalog: &mut Catalog, extension: &Catalog) {
    let definitions = extension
        .definitions
        .as_object()
        .expect("extension definitions");
    let mut renamed = HashSet::new();
    for (name, schema) in definitions {
        if !matches!(name.as_str(), "anyComponent" | "anyFunction")
            && let Some(base) = catalog.definitions.get(name)
            && (base != schema
                || references(base, &catalog.definitions)
                    != references(schema, &extension.definitions))
        {
            renamed.insert(name.as_str());
        }
    }
    for (name, schema) in definitions {
        if !matches!(name.as_str(), "anyComponent" | "anyFunction") {
            let key = if renamed.contains(name.as_str()) {
                format!("Metheus.{name}")
            } else {
                name.clone()
            };
            let mut schema = schema.clone();
            qualify(&mut schema, &renamed);
            catalog.definitions[key] = schema;
        }
    }
    for (name, schema) in &extension.components {
        let mut schema = schema.clone();
        qualify(&mut schema, &renamed);
        assert!(
            catalog.components.insert(name.clone(), schema).is_none(),
            "duplicate component {name}"
        );
    }
}

fn qualify(schema: &mut Value, renamed: &HashSet<&str>) {
    match schema {
        Value::Object(fields) => {
            if let Some(Value::String(reference)) = fields.get_mut("$ref")
                && let Some(name) = reference.strip_prefix("#/$defs/")
                && renamed.contains(name)
            {
                *reference = format!("#/$defs/Metheus.{name}");
            }
            for field in fields.values_mut() {
                qualify(field, renamed);
            }
        }
        Value::Array(items) => {
            for item in items {
                qualify(item, renamed);
            }
        }
        _ => {}
    }
}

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

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(super) enum Example {
    Question,
    Chart,
    Row,
    Form,
}

impl Example {
    fn call(&self) -> Value {
        let (tool, args) = match self {
            Self::Question => (
                super::super::bot_questions::ASK_QUESTION,
                include_str!("examples/question.json"),
            ),
            Self::Chart => (super::SHOW_CARD, include_str!("examples/chart.json")),
            Self::Row => (super::SHOW_CARD, include_str!("examples/row.json")),
            Self::Form => (super::SHOW_CARD, include_str!("examples/form.json")),
        };
        let arguments: Value = serde_json::from_str(args).expect("embedded reply example");
        json!({"tool": tool, "arguments": arguments})
    }
}

impl ComponentReference {
    pub(super) fn lookup(&self) -> Result<Value, String> {
        let mut result = Map::new();
        if let Some(example) = &self.example {
            result.insert("example".into(), example.call());
        } else if self.components.is_empty() && self.functions.is_empty() {
            return Err("Request at least one component, function or example.".into());
        }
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

type NewTurnCall = (Added<Admitted>, With<TurnCall>);

// Work on the fitted outbound copy. A truncated or dropped result cannot supply
// definitions, and the next request can recover them from the original exchange.
pub(super) fn reuse_visible_definitions(
    mut calls: Query<(&CallOf, &mut ModelRequest), NewTurnCall>,
    turns: Query<&Turn>,
) {
    for (&CallOf(turn), mut request) in &mut calls {
        let (Ok(turn), Some(history)) = (turns.get(turn), &mut request.history) else {
            continue;
        };
        let start = history.start_of(turn.start);
        let mut seen = HashSet::new();
        history.edit_each(Author::plugin(CARD_COMPONENTS), |entry| {
            let Message::User { content } = entry.message else {
                return None;
            };
            if entry.index < start || !content.iter().any(is_lookup) {
                return None;
            }
            let mut content = content.clone();
            let mut changed = false;
            for part in content.iter_mut().filter(|part| is_lookup(part)) {
                let UserContent::ToolResult(result) = part else {
                    continue;
                };
                if let [ToolResultContent::Json { value }] = result.content.as_mut_slice() {
                    changed |= omit_seen(value, &mut seen);
                }
            }
            changed.then_some(Message::User { content })
        });
    }
}

fn is_lookup(part: &UserContent) -> bool {
    part.as_tool_result().is_some_and(|result| {
        matches!(
            (result.name.as_str(), result.is_error),
            (CARD_COMPONENTS, false) | (SHOW_CARD, true)
        )
    })
}

fn omit_seen(value: &mut Value, seen: &mut HashSet<(&'static str, String)>) -> bool {
    let Some(schema) = value.as_object_mut() else {
        return false;
    };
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
            json!("See earlier tool results for omitted definitions."),
        );
    }
    reused
}
