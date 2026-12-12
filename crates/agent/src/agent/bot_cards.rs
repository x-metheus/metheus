//! Development tools for composing Bot Cards in a Conversation Turn.

use metheus_protocol::bot_card::{BotCardComponent, BotCardMessages, ComponentId};
use rig_core::tool::{Scope, ToolExecutionError, ToolResult, Touches, validate};
use rig_harness::prelude::*;
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::LazyLock;
use unicode_ident::{is_xid_continue, is_xid_start};
use uuid::Uuid;

mod lookup;
mod measurements;

use super::conversation::ConversationTools;
use super::staged_reply::{ReplyAccess, StagedReply};
use metheus_daemon_core::cards::{
    CATALOG_JSON, CardPart, METHEUS_CATALOG_JSON, actions, catalog_version, decisions, forms,
    graph::{DataScope, Graph, MAX_COMPONENT_DEPTH, valid_pointer},
};

pub(super) const SHOW_CARD: &str = "show_card";
pub(super) const CARD_COMPONENTS: &str = "card_components";
const MAX_COMPONENTS: usize = 200;
const MAX_DATA_DEPTH: usize = 8;
const MAX_CARD_BYTES: usize = 64 * 1024;
const MAX_REPLY_CARD_BYTES: usize = 256 * 1024;

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let mut catalog: Catalog =
        serde_json::from_str(CATALOG_JSON).expect("embedded Bot Card catalog must be valid JSON");
    assert_eq!(catalog.protocol_version, "1.0");
    assert_eq!(METHEUS.protocol_version, catalog.protocol_version);
    // Project the registered schemas onto the model's properties-only input.
    // Discriminators, catalog routing and the A2UI envelopes belong to the daemon.
    for (name, schema) in &METHEUS.components {
        assert!(
            catalog
                .components
                .insert(name.clone(), schema.clone())
                .is_none()
        );
    }
    let defs = catalog
        .definitions
        .as_object_mut()
        .expect("catalog definitions");
    defs.remove("anyComponent");
    defs.remove("anyFunction");
    // Local references can share the projected namespace only when they agree.
    for (name, definition) in METHEUS
        .definitions
        .as_object()
        .expect("extension definitions")
    {
        if !matches!(name.as_str(), "anyComponent" | "anyFunction") {
            let shared = defs.entry(name).or_insert_with(|| definition.clone());
            assert_eq!(shared, definition, "conflicting catalog definition {name}");
        }
    }
    for (name, schema) in &mut catalog.components {
        let fields = if schema.get("allOf").is_some() {
            &mut schema["allOf"][0]
        } else {
            &mut *schema
        };
        let discriminator = fields["properties"]
            .as_object_mut()
            .unwrap()
            .remove("component")
            .unwrap();
        assert_eq!(discriminator["const"], name.as_str());
        fields["required"]
            .as_array_mut()
            .unwrap()
            .retain(|field| field != "component");
        fields["additionalProperties"] = json!(false);
        schema["$defs"] = lookup::references(schema, &catalog.definitions);
    }
    // openUrl is handled only by the trusted Button gesture path.
    catalog.functions.remove("openUrl");
    for schema in catalog.functions.values_mut() {
        let mut args = schema["properties"]["args"].take();
        args["description"] = schema["description"].take();
        args["returnType"] = schema["returnType"].take();
        args["$defs"] = lookup::references(&args, &catalog.definitions);
        *schema = args;
    }
    catalog
});

static METHEUS: LazyLock<Catalog> = LazyLock::new(|| {
    serde_json::from_str(METHEUS_CATALOG_JSON).expect("embedded Metheus catalog must be valid JSON")
});

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    catalog_id: String,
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
    #[schemars(schema_with = "open_object")]
    data: Map<String, Value>,
    // Avoid repeating the component schema and enum in every model request.
    // Serde still checks each update against SurfaceUpdate before staging.
    /// Ordered {components} or {path, value} changes.
    #[serde(default)]
    #[schemars(with = "Vec<Value>")]
    updates: Vec<SurfaceUpdate>,
    /// Per event Button: {componentId, groupId, blocking, lifetime: single_use|repeatable}.
    #[serde(default)]
    #[schemars(with = "Vec<Value>")]
    responses: Vec<decisions::ResponseRule>,
    summary: String,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SurfaceUpdate {
    Components { components: Vec<ComponentInput> },
    Data { path: String, value: Value },
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ComponentInput {
    id: String,
    #[schemars(schema_with = "component_names")]
    component: String,
    #[schemars(schema_with = "open_object")]
    properties: Map<String, Value>,
}

// JSON Schema permits additional properties by default. Avoid paying to repeat
// that default on the two free-form objects in every initial tool list.
fn open_object(_: &mut schemars::SchemaGenerator) -> Schema {
    json!({"type": "object"}).try_into().expect("object schema")
}

fn component_names(_: &mut schemars::SchemaGenerator) -> Schema {
    json!({"type": "string", "enum": CATALOG.components.keys().collect::<Vec<_>>()})
        .try_into()
        .expect("component name schema is an object")
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ComponentReference {
    #[serde(default)]
    components: Vec<String>,
    #[serde(default)]
    functions: Vec<String>,
}

pub(super) fn register(app: &mut App) {
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .shared
        .extend([SHOW_CARD, CARD_COMPONENTS]);
    app.add_open_tool(
        SHOW_CARD,
        "Compose UI with unique IDs, starting at root. Pair Icons with Text.",
        // Card staging is serialized on the Turn and needs no host write lock.
        ToolOptions {
            footprint: Some(Touches::Independent),
        },
        show_card,
    );
    app.add_open_tool(
        CARD_COMPONENTS,
        "Look up missing show_card schemas only.",
        ToolOptions {
            footprint: Some(Touches::Reads(Scope::Anything)),
        },
        card_components,
    )
    .add_systems(
        AgentPass,
        lookup::reuse_visible_definitions
            .in_set(Stage::Prepare)
            .after(PrepareSystems::Fit),
    );
}

fn card_components(
    called: On<ToolCalled<ComponentReference>>,
    calls: Query<&CallOf>,
    turns: Query<&TurnOf, Without<TurnOutcome>>,
    access: ReplyAccess,
    mut decisions: Query<&mut Decision>,
) {
    let Ok(mut decision) = decisions.get_mut(called.call) else {
        return;
    };
    if decision.is_decided() {
        return;
    }
    let result = (|| {
        let owner = calls
            .get(called.call)
            .ok()
            .and_then(|call| turns.get(call.0).ok());
        if !access.allows(called.agent) || owner.is_none_or(|owner| owner.0 != called.agent) {
            return Err("Bot Cards need an active Conversation reply.".into());
        }
        Ok(ToolResult::success(called.args.lookup()?.into()))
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
    turns: Query<(&TurnOf, &Turn), Without<TurnOutcome>>,
    access: ReplyAccess,
    mut commands: Commands,
) {
    let call = called.call;
    let agent = called.agent;
    let card = calls.get(call).ok().and_then(|&CallOf(entity)| {
        let (owner, turn) = turns.get(entity).ok()?;
        (owner.0 == agent && access.allows(agent))
            .then(|| (entity, turn.index, called.args.build()))
    });
    commands.queue(move |world: &mut World| {
        if world.get::<Decision>(call).is_none_or(Decision::is_decided) {
            return;
        }
        let result = (|| {
            let (turn, index, card) = card.ok_or("Bot Cards need an active Conversation reply.")?;
            let (card, size) = card?;
            let previous = world.get::<StagedCardBytes>(turn).map_or(2, |size| size.0);
            let total = previous + usize::from(previous > 2) + size;
            if total > MAX_REPLY_CARD_BYTES {
                return Err("Bot Cards in one reply may total at most 256 KiB.".into());
            }
            StagedReply::stage_card(world, agent, index, card)?;
            world.entity_mut(turn).insert(StagedCardBytes(total));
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
        let id = Uuid::new_v4();
        let mut inputs = HashMap::new();
        let components = Self::batch(&self.components, &mut inputs)?;
        let mut messages = BotCardMessages::new(
            id,
            &CATALOG.protocol_version,
            &CATALOG.catalog_id,
            components,
            Value::Object(self.data.clone()),
        );
        for update in &self.updates {
            match update {
                SurfaceUpdate::Components { components } => {
                    messages.update_components(Self::batch(components, &mut inputs)?)?;
                }
                SurfaceUpdate::Data { path, value } => {
                    messages.update_data(path.clone(), value.clone())?;
                    check_data_depth(messages.data(), 0)?;
                }
            }
        }
        Self::validate(&messages, &inputs)?;
        decisions::validate(&messages, &self.responses)?;
        let card = CardPart::BotCard {
            id,
            summary: self.summary.trim().to_owned(),
            catalog_version: catalog_version(),
            revision: 1,
            responses: self.responses.clone(),
            messages: Box::new(messages),
        };
        let size = serialized_size(&card);
        if size > MAX_CARD_BYTES {
            return Err("A Bot Card may be at most 64 KiB when serialized.".into());
        }
        Ok((card, size))
    }

    fn batch<'a>(
        batch: &'a [ComponentInput],
        inputs: &mut HashMap<&'a str, &'a ComponentInput>,
    ) -> Result<Vec<BotCardComponent>, String> {
        let mut ids = HashSet::with_capacity(batch.len());
        let mut components = Vec::with_capacity(batch.len());
        let mut errors = Vec::new();
        let mut references = Map::new();
        for input in batch {
            let Some(schema) = CATALOG.components.get(&input.component) else {
                errors.push(unknown_component(&input.component));
                continue;
            };
            let properties = Value::Object(input.properties.clone());
            if let Err(error) = check_schema(schema, &properties)
                .and_then(|()| input.check_properties())
                .and_then(|()| input.check_directives(true, None))
            {
                errors.push(format!("{} '{}': {error}", input.component, input.id));
                references
                    .entry(input.component.clone())
                    .or_insert_with(|| json!(property_reference(schema)));
            }
            if !valid_id(&input.id) || !ids.insert(input.id.as_str()) {
                return Err(format!(
                    "Each component needs a unique A2UI identifier (Unicode UAX #31). Invalid ID: '{}'.",
                    input.id
                ));
            }
            inputs.insert(&input.id, input);
            if inputs.len() > MAX_COMPONENTS {
                return Err(format!(
                    "Use at most {MAX_COMPONENTS} components per Bot Card."
                ));
            }
            let mut properties = input.properties.clone();
            properties.values_mut().for_each(assign_function_catalog);
            if METHEUS.components.contains_key(&input.component) {
                properties.insert("@catalogId".into(), json!(METHEUS.catalog_id));
            }
            components.push(BotCardComponent {
                id: ComponentId(input.id.clone()),
                component: input.component.clone(),
                properties,
            });
        }
        if !errors.is_empty() {
            return Err(with_property_references(&errors, &references));
        }
        Ok(components)
    }

    fn validate(
        messages: &BotCardMessages,
        inputs: &HashMap<&str, &ComponentInput>,
    ) -> Result<(), String> {
        let components = messages.components();
        let data = messages.data();
        let graph = Graph::build(components, data)?;
        let mut errors = Vec::new();
        let mut references = Map::new();
        for component in components {
            let input = inputs[component.id.as_str()];
            let placement = graph.placement(&input.id);
            let result = (|| {
                let relative = !placement.outside;
                let mut scopes = placement.scopes(data).peekable();
                if scopes.peek().is_none() {
                    input.check_directives(relative, None)?;
                }
                for scope in scopes {
                    input.check_directives(relative, Some(scope))?;
                    if input.component == "Button" {
                        actions::resolve(component, components, scope)?;
                    } else if input.component == "Table" {
                        input.check_table(scope)?;
                    }
                }
                Ok::<(), String>(())
            })();
            if let Err(error) = result {
                errors.push(format!("{} '{}': {error}", input.component, input.id));
                references
                    .entry(input.component.clone())
                    .or_insert_with(|| {
                        json!(property_reference(&CATALOG.components[&input.component]))
                    });
            }
        }
        if !errors.is_empty() {
            return Err(with_property_references(&errors, &references));
        }
        forms::validate_card(components, data, &graph)
            .map_err(|error| format!("{error} Use card_components for form property references."))
    }
}

fn assign_function_catalog(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            if fields.contains_key("@call") {
                fields.insert("catalogId".into(), json!(CATALOG.catalog_id));
            }
            fields.values_mut().for_each(assign_function_catalog);
        }
        Value::Array(items) => items.iter_mut().for_each(assign_function_catalog),
        _ => {}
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
                for column in self.table_columns() {
                    if ["field", "label"].iter().any(|key| {
                        column[*key]
                            .as_str()
                            .is_none_or(|text| text.trim().is_empty())
                    }) {
                        return Err("Table columns need a nonblank field and label.".into());
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn table_columns(&self) -> &[Value] {
        self.properties["columns"]
            .as_array()
            .expect("validated Table columns")
    }

    fn check_table(&self, scope: DataScope<'_>) -> Result<(), String> {
        let path = self.properties["rows"]["@path"]
            .as_str()
            .expect("validated Table binding");
        let rows = scope
            .pointer(path)
            .and_then(Value::as_array)
            .ok_or("Bind Table rows to an array of records.")?;
        let columns = self.table_columns();
        let key = self.properties.get("rowKey").and_then(Value::as_str);
        let mut keys = HashSet::new();
        for row in rows {
            let row = row
                .as_object()
                .ok_or("Bind Table rows to an array of records.")?;
            if let Some(key) = key
                && !row
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|id| !id.trim().is_empty() && keys.insert(id))
            {
                return Err("Table row keys must be unique nonempty strings.".into());
            }
            for column in columns {
                let field = column["field"].as_str().expect("validated Table field");
                let Some(value) = row.get(field).filter(|value| !value.is_null()) else {
                    continue;
                };
                let valid = match column["format"].as_str() {
                    Some("number" | "percent") => value.is_number(),
                    Some("date") => value.as_str().is_some_and(|text| {
                        text.len() == 10
                            && text
                                .parse::<chrono::NaiveDate>()
                                .is_ok_and(|date| date.to_string() == text)
                    }),
                    _ => value.is_string(),
                };
                if !valid {
                    return Err(format!(
                        "Invalid Table cell for field '{field}'. Check its column format."
                    ));
                }
            }
        }
        Ok(())
    }

    fn check_directives(&self, relative: bool, data: Option<DataScope<'_>>) -> Result<(), String> {
        for (name, value) in &self.properties {
            if self.component == "Button"
                && name == "action"
                && let Some(call) = value.get("functionCall")
            {
                check_directives(&call["args"], relative, data, 3)?;
            } else {
                check_directives(value, relative, data, 1)?;
                if name != "@checks" {
                    check_display_function(value)?;
                }
            }
        }
        measurements::validate(&self.component, &self.properties, data)
    }
}

// The current catalogs accept calls in display text, check expressions and
// gesture actions. Numeric and writable inputs only accept literals or paths.
fn check_display_function(value: &Value) -> Result<(), String> {
    match value {
        Value::Object(fields) => {
            if let Some(name) = fields.get("@call").and_then(Value::as_str) {
                if CATALOG.functions[name]["returnType"] != "string" {
                    return Err(format!("Display function '{name}' must return a string."));
                }
                return Ok(());
            }
            fields.values().try_for_each(check_display_function)
        }
        Value::Array(items) => items.iter().try_for_each(check_display_function),
        _ => Ok(()),
    }
}

fn with_property_references(errors: &[String], references: &Map<String, Value>) -> String {
    format!(
        "{}\nProperty references: {}",
        errors.join("\n"),
        json!({"components": references, "$defs": CATALOG.definitions})
    )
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
    let properties = schema
        .get("properties")
        .unwrap_or(&schema["allOf"][0]["properties"]);
    if let Some((key, _)) = value.as_object().and_then(|fields| {
        fields.iter().find(|(key, value)| {
            value.is_null()
                && properties[key.as_str()].is_object()
                && properties[key.as_str()] != json!({})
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

fn check_directives(
    value: &Value,
    relative: bool,
    data: Option<DataScope<'_>>,
    depth: usize,
) -> Result<(), String> {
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
                if !valid_pointer(path, relative) {
                    return Err(format!(
                        "Invalid JSON pointer '{path}'. Use an absolute JSON Pointer or an item-relative path inside a List template. Escape '~' as '~0' and '/' as '~1'."
                    ));
                }
            } else if let Some(name) = fields.get("@call") {
                if fields
                    .get("catalogId")
                    .is_some_and(|id| id != &CATALOG.catalog_id)
                {
                    return Err("Function catalogId does not declare this function.".into());
                }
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
                check_directives(value, relative, data, depth + 1)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                check_directives(value, relative, data, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_format_string(template: &Value, data: Option<DataScope<'_>>) -> Result<(), String> {
    if data.is_none() && template.get("@path").is_some() {
        return Ok(());
    }
    let template = template.as_str().or_else(|| data?.pointer(template.get("@path")?.as_str()?)?.as_str())
        .ok_or("formatString requires a literal template or a binding to a string in the initial data model.")?;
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
