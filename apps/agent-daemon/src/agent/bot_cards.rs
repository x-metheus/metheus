//! Development tools for composing display-only Bot Cards in a Conversation Turn.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, LazyLock};

use rig_core::effect::Answered;
use rig_core::message::{AssistantContent, StopReason};
use rig_core::tool::{Scope, ToolExecutionError, ToolResult, Touches, validate};
use rig_harness::prelude::*;
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use unicode_ident::{is_xid_continue, is_xid_start};
use uuid::Uuid;

use super::conversation::{BotAgent, ConversationTools};
use crate::cards::CardPart;
use crate::store::ReplyParts;

pub(super) const SHOW_CARD: &str = "show_card";
pub(super) const CARD_COMPONENTS: &str = "card_components";
const MAX_COMPONENTS: usize = 200;
const MAX_COMPONENT_DEPTH: usize = 50;
const MAX_RENDERED_COMPONENTS: usize = 2_000;
const MAX_DATA_DEPTH: usize = 8;
const MAX_CARD_BYTES: usize = 64 * 1024;
const MAX_REPLY_CARD_BYTES: usize = 256 * 1024;

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let mut catalog: Catalog = serde_json::from_str(include_str!("bot-card-v1.json"))
        .expect("embedded Bot Card catalog must be valid JSON");
    for schema in catalog
        .components
        .values_mut()
        .chain(catalog.functions.values_mut())
    {
        schema["$defs"] = catalog.definitions.clone();
    }
    catalog
});

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    catalog_id: String,
    catalog_version: u32,
    protocol_version: String,
    #[serde(rename = "$defs")]
    definitions: Value,
    components: Map<String, Value>,
    functions: Map<String, Value>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShowCard {
    components: Vec<ComponentInput>,
    data: Map<String, Value>,
    /// One sentence describing what the card shows.
    summary: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ComponentInput {
    /// Unique component ID. Use `root` for the card's entry point.
    id: String,
    #[schemars(schema_with = "component_names")]
    component: String,
    properties: Map<String, Value>,
}

fn component_names(_: &mut schemars::SchemaGenerator) -> Schema {
    json!({"type": "string", "enum": CATALOG.components.keys().collect::<Vec<_>>()})
        .try_into()
        .expect("component name schema is an object")
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ComponentReference {
    /// Component names to look up.
    components: Vec<String>,
}

pub(super) fn register(app: &mut App) {
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .root_only
        .extend([SHOW_CARD, CARD_COMPONENTS]);
    app.add_open_tool(
        SHOW_CARD,
        "Stage a display-only Bot Card for this reply. Use card_components for property schemas and examples. Every component has id, component, and properties. The root id is 'root'. A card can be the entire reply.",
        // Card staging is serialized on the Turn and needs no host write lock.
        ToolOptions { footprint: Some(Touches::Independent) },
        show_card,
    );
    app.add_open_tool(
        CARD_COMPONENTS,
        "Look up Bot Card property schemas, examples, and display functions before calling show_card.",
        ToolOptions { footprint: Some(Touches::Reads(Scope::Anything)) },
        card_components,
    );
    app.add_systems(AgentPass, accept_empty_card_reply.in_set(Stage::Review));
}

type CompletedTurnCalls = (With<TurnCall>, Added<Outcome>);

fn accept_empty_card_reply(
    mut calls: Query<(&CallOf, &mut Outcome), CompletedTurnCalls>,
    turns: Query<&ReplyParts>,
) {
    for (&CallOf(turn), mut outcome) in &mut calls {
        if let Ok(parts) = turns.get(turn)
            && !parts.cards.is_empty()
            && let Ok(Answered::Completion(response)) = &mut outcome.0
            && response.choice.is_empty()
            && response.stop() == StopReason::Stop
        {
            // Rig needs an assistant message to settle; the card supplies the visible reply.
            Arc::make_mut(response)
                .choice
                .push(AssistantContent::text(""));
        }
    }
}

fn card_components(
    called: On<ToolCalled<ComponentReference>>,
    mut decisions: Query<&mut Decision>,
) {
    let Ok(mut decision) = decisions.get_mut(called.call) else {
        return;
    };
    if decision.is_decided() {
        return;
    }
    let result = (|| {
        let mut components = HashMap::with_capacity(called.args.components.len());
        for name in &called.args.components {
            let schema = CATALOG
                .components
                .get(name)
                .ok_or_else(|| unknown_component(name))?;
            components.insert(name, property_reference(schema));
        }
        let functions: HashMap<_, _> = CATALOG
            .functions
            .iter()
            .map(|(name, schema)| (name, property_reference(schema)))
            .collect();
        Ok(ToolResult::success(
            json!({
                "components": components,
                "$defs": CATALOG.definitions,
                "functionArguments": functions,
            })
            .into(),
        ))
    })();
    decision.decide(Decider::plugin(CARD_COMPONENTS), tool_outcome(result));
}

fn property_reference(schema: &Value) -> HashMap<&str, &Value> {
    schema
        .as_object()
        .expect("catalog schema is an object")
        .iter()
        .filter(|(key, _)| key.as_str() != "$defs")
        .map(|(key, value)| (key.as_str(), value))
        .collect()
}

fn show_card(
    called: On<ToolCalled<ShowCard>>,
    calls: Query<&CallOf>,
    turns: Query<(), With<Turn>>,
    roots: Query<(), With<BotAgent>>,
    mut commands: Commands,
) {
    let call = called.call;
    let turn = calls
        .get(call)
        .ok()
        .map(|link| link.0)
        .filter(|&turn| turns.contains(turn) && roots.contains(called.agent));
    let card = turn.map(|turn| (turn, called.args.build()));
    commands.queue(move |world: &mut World| {
        if world.get::<Decision>(call).is_none_or(Decision::is_decided) {
            return;
        }
        let result = (|| {
            let (turn, card) = card.ok_or("Bot Cards need an active Conversation reply.")?;
            let (card, size) = card?;
            let mut turn = world.entity_mut(turn);
            let mut staged = turn
                .entry::<StagedCardBytes>()
                .or_insert(StagedCardBytes(2))
                .into_mut();
            let total = staged.0 + usize::from(staged.0 > 2) + size;
            if total > MAX_REPLY_CARD_BYTES {
                return Err("Bot Cards in one reply may total at most 256 KiB.".into());
            }
            staged.0 = total;
            turn.entry::<ReplyParts>()
                .or_default()
                .into_mut()
                .cards
                .push(card);
            Ok(ToolResult::success(
                "Bot Card staged. It will display when this reply finishes.".into(),
            ))
        })();
        if let Some(mut decision) = world.get_mut::<Decision>(call) {
            decision.decide(Decider::plugin(SHOW_CARD), tool_outcome(result));
        }
    });
}

#[derive(Component)]
struct StagedCardBytes(usize);

fn tool_outcome(result: Result<ToolResult, String>) -> Outcome {
    Outcome::from(result.unwrap_or_else(|message| {
        ToolResult::failed(ToolExecutionError::invalid_args(&message).with_model_feedback(message))
    }))
}
impl ShowCard {
    fn build(&self) -> Result<(CardPart, usize), String> {
        if self.components.len() > MAX_COMPONENTS {
            return Err(format!(
                "Use at most {MAX_COMPONENTS} components per Bot Card."
            ));
        }
        if self.summary.trim().is_empty() {
            return Err("Provide a one-sentence summary.".into());
        }
        for value in self.data.values() {
            check_data_depth(value, 1)?;
        }
        let mut graph = HashMap::with_capacity(self.components.len());
        let mut components = Vec::with_capacity(self.components.len());
        let mut errors = Vec::new();
        let mut references = Map::new();
        for input in &self.components {
            let Some(schema) = CATALOG.components.get(&input.component) else {
                errors.push(unknown_component(&input.component));
                continue;
            };
            let mut properties = Value::Object(input.properties.clone());
            let validate = || {
                check_schema(schema, &properties)?;
                input.check_properties()?;
                check_directives(&properties, &self.data, 0)
            };
            if let Err(error) = validate() {
                errors.push(format!("{} '{}': {error}", input.component, input.id));
                references
                    .entry(input.component.clone())
                    .or_insert_with(|| json!(property_reference(schema)));
            }
            if !valid_id(&input.id) || graph.insert(input.id.as_str(), input).is_some() {
                return Err(format!(
                    "Each component needs a unique A2UI identifier (Unicode UAX #31). Invalid ID: '{}'.",
                    input.id
                ));
            }
            properties["id"] = json!(input.id);
            properties["component"] = json!(input.component);
            components.push(properties);
        }
        if !errors.is_empty() {
            return Err(format!(
                "{}\nProperty references: {}",
                errors.join("\n"),
                json!({"components": references, "$defs": CATALOG.definitions})
            ));
        }
        if !graph.contains_key("root") {
            return Err("A Bot Card must have a component with the ID 'root'.".into());
        }
        let mut active = HashSet::new();
        let mut visited = HashMap::new();
        visit("root", 1, &graph, &mut active, &mut visited)?;
        if let Some(orphan) = self
            .components
            .iter()
            .find(|input| !visited.contains_key(input.id.as_str()))
        {
            return Err(format!(
                "Component '{}' is an orphan. Every component must be reachable from root.",
                orphan.id
            ));
        }

        let id = Uuid::new_v4();
        let version = &CATALOG.protocol_version;
        let card = CardPart::BotCard {
            id,
            summary: self.summary.trim().to_owned(),
            catalog_version: CATALOG.catalog_version,
            messages: [
                json!({"version": version, "createSurface": {"surfaceId": id, "catalogId": CATALOG.catalog_id}}),
                json!({"version": version, "updateComponents": {"surfaceId": id, "components": components}}),
                json!({"version": version, "updateDataModel": {"surfaceId": id, "path": "/", "value": self.data}}),
            ],
        };
        let size = serialized_size(&card);
        if size > MAX_CARD_BYTES {
            return Err("A Bot Card may be at most 64 KiB when serialized.".into());
        }
        Ok((card, size))
    }
}

impl ComponentInput {
    fn check_properties(&self) -> Result<(), String> {
        match self.component.as_str() {
            "Image" => {
                let url = self.properties["url"]
                    .as_str()
                    .expect("validated Image URL");
                let https = url
                    .split_once("://")
                    .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
                if !https || url::Url::parse(url).is_err() {
                    return Err("'url' must be a literal HTTPS URL.".into());
                }
            }
            "Table" => {
                let headers = self.properties["headers"]
                    .as_array()
                    .expect("validated Table headers");
                let rows = self.properties["rows"]
                    .as_array()
                    .expect("validated Table rows");
                if rows
                    .iter()
                    .any(|row| row.as_array().expect("validated Table row").len() != headers.len())
                {
                    return Err("Each Table row must have one cell per header.".into());
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn children(&self) -> impl Iterator<Item = &str> {
        self.properties
            .get("children")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .chain(self.properties.get("child"))
            .chain(
                self.properties
                    .get("tabs")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|tab| &tab["child"]),
            )
            .filter_map(Value::as_str)
    }
}

fn valid_id(id: &str) -> bool {
    let mut characters = id.chars();
    characters
        .next()
        .is_some_and(|first| first == '_' || is_xid_start(first))
        && characters.all(is_xid_continue)
}

fn unknown_component(name: &str) -> String {
    let components = CATALOG
        .components
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    format!("Unknown Bot Card component '{name}'. Supported components: {components}.")
}

fn check_schema(schema: &Value, value: &Value) -> Result<(), String> {
    // Rig's tool validator treats null in optional fields as absent; the renderer does not.
    if let Some((key, _)) = value.as_object().and_then(|fields| {
        fields.iter().find(|(key, value)| {
            value.is_null()
                && schema["properties"][key.as_str()].is_object()
                && schema["properties"][key.as_str()] != json!({})
        })
    }) {
        return Err(format!("'{key}' cannot be null."));
    }
    validate::validate(schema, value).map_err(|problems| {
        problems
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    })
}

fn check_directives(value: &Value, data: &Map<String, Value>, depth: usize) -> Result<(), String> {
    // The pinned renderer also limits the nesting of the component JSON itself.
    if depth > MAX_COMPONENT_DEPTH - 3 {
        return Err(format!(
            "Component properties exceed nesting depth {MAX_COMPONENT_DEPTH}."
        ));
    }
    match value {
        Value::Object(fields) => {
            if let Some(path) = fields.get("@path") {
                check_schema(&CATALOG.definitions["DataBinding"], value)?;
                let path = path.as_str().expect("validated data binding");
                let valid = (path.is_empty() || path.starts_with('/'))
                    && path.split('/').all(|segment| {
                        segment
                            .split('~')
                            .skip(1)
                            .all(|escape| escape.starts_with(['0', '1']))
                            && !matches!(segment, "__proto__" | "prototype" | "constructor")
                    });
                if !valid {
                    return Err(format!(
                        "Invalid JSON pointer '{path}'. Use an absolute JSON Pointer and escape '~' as '~0' and '/' as '~1'."
                    ));
                }
            } else if let Some(name) = fields.get("@call") {
                check_schema(&CATALOG.definitions["FunctionCall"], value)?;
                let name = name.as_str().expect("validated function name");
                let schema = CATALOG.functions.get(name).ok_or_else(|| format!("Unsupported function '{name}'. Use card_components for supported functions."))?;
                check_schema(schema, &value["args"])
                    .map_err(|error| format!("Invalid arguments for '{name}': {error}"))?;
                if name == "formatString" {
                    check_format_string(&value["args"]["value"], data)?;
                }
            } else if let Some(key) = fields
                .keys()
                .find(|key| key.starts_with('@') && !key.starts_with("@@"))
            {
                return Err(format!("Unsupported directive '{key}'."));
            }
            for value in fields.values() {
                check_directives(value, data, depth + 1)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                check_directives(value, data, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_format_string(template: &Value, data: &Map<String, Value>) -> Result<(), String> {
    let template = template.as_str().or_else(|| {
        let path = template.get("@path")?.as_str()?.strip_prefix('/')?;
        if path.is_empty() { return None; }
        let (first, rest) = path.split_once('/').map_or((path, None), |(first, rest)| (first, Some(rest)));
        let first = if first.contains('~') { std::borrow::Cow::Owned(first.replace("~1", "/").replace("~0", "~")) } else { first.into() };
        let value = data.get(first.as_ref())?;
        match rest {
            Some(rest) => value.pointer(&format!("/{rest}"))?.as_str(),
            None => value.as_str(),
        }
    }).ok_or("formatString requires a literal template or a binding to a string in the initial data model.")?;
    if template.encode_utf16().take(10_001).count() > 10_000 {
        return Err("formatString templates may contain at most 10000 UTF-16 code units.".into());
    }
    let mut remaining = template;
    let mut parts = 0;
    while let Some((prefix, expression)) = remaining.split_once("${") {
        parts += 1 + usize::from(!prefix.is_empty());
        if parts > 1_000 {
            return Err("formatString has too many interpolation parts.".into());
        }
        remaining = expression;
        if prefix.ends_with('\\') {
            continue;
        }
        let mut braces = 1;
        let mut quote = None;
        let mut escaped = false;
        for (index, character) in expression.char_indices() {
            if let Some(delimiter) = quote {
                if escaped {
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == delimiter {
                    quote = None;
                }
                continue;
            }
            match character {
                '\'' | '"' => quote = Some(character),
                '{' => braces += 1,
                '}' => {
                    braces -= 1;
                    if braces == 0 {
                        remaining = &expression[index + 1..];
                        break;
                    }
                }
                '(' => {
                    let head = expression[..index].trim_end();
                    let name = head
                        .rsplit(|character: char| {
                            !(is_xid_continue(character)
                                || matches!(character, '@' | '/' | '.' | '-'))
                        })
                        .next()
                        .unwrap_or_default();
                    // Use a separate structured call to format another template.
                    if name == "formatString" || !CATALOG.functions.contains_key(name) {
                        return Err(format!(
                            "Unsupported function '{name}' in formatString interpolation."
                        ));
                    }
                }
                _ => {}
            }
        }
        if braces != 0 {
            return Err("formatString interpolation is missing a closing '}'.".into());
        }
    }
    if parts == 1_000 && !remaining.is_empty() {
        return Err("formatString has too many interpolation parts.".into());
    }
    Ok(())
}

fn check_data_depth(value: &Value, depth: usize) -> Result<(), String> {
    if value.is_object() || value.is_array() {
        if depth >= MAX_DATA_DEPTH {
            return Err(format!(
                "The data model may nest at most {MAX_DATA_DEPTH} levels."
            ));
        }
        let children = value
            .as_object()
            .into_iter()
            .flat_map(Map::values)
            .chain(value.as_array().into_iter().flatten());
        for child in children {
            check_data_depth(child, depth + 1)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Topology {
    height: usize,
    instances: usize,
}

fn visit<'a>(
    id: &'a str,
    depth: usize,
    graph: &HashMap<&str, &'a ComponentInput>,
    active: &mut HashSet<&'a str>,
    visited: &mut HashMap<&'a str, Topology>,
) -> Result<Topology, String> {
    let too_deep =
        || format!("Component '{id}' exceeds the nesting limit of {MAX_COMPONENT_DEPTH}.");
    if depth > MAX_COMPONENT_DEPTH {
        return Err(too_deep());
    }
    if let Some(&subtree) = visited.get(id) {
        if depth + subtree.height - 1 > MAX_COMPONENT_DEPTH {
            return Err(too_deep());
        }
        return Ok(subtree);
    }
    if !active.insert(id) {
        return Err(format!("Component '{id}' creates a cycle."));
    }
    let component = graph
        .get(id)
        .ok_or_else(|| format!("Child reference '{id}' is missing."))?;
    let mut subtree = Topology {
        height: 1,
        instances: 1,
    };
    for child in component.children() {
        let child = visit(child, depth + 1, graph, active, visited)?;
        subtree.height = subtree.height.max(child.height + 1);
        subtree.instances += child.instances;
        if subtree.instances > MAX_RENDERED_COMPONENTS {
            return Err(format!(
                "A Bot Card may render at most {MAX_RENDERED_COMPONENTS} component instances."
            ));
        }
    }
    active.remove(id);
    visited.insert(id, subtree);
    Ok(subtree)
}

#[derive(Default)]
struct SerializedSize(usize);

impl io::Write for SerializedSize {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn serialized_size(card: &CardPart) -> usize {
    let mut bytes = SerializedSize::default();
    serde_json::to_writer(&mut bytes, card).expect("measure serialized Bot Card");
    bytes.0
}
