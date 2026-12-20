//! Development tools for composing Bot Cards in a Conversation Turn.

mod content;
mod functions;
mod lookup;
mod measurements;
mod refresh;
mod repair;
mod withdrawal;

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

use super::conversation::{BotAgent, TurnDelivery};
use super::recall::RecallResource;
use super::staged_reply::{ReplyAccess, StagedReply};
use super::tool_discovery::{Loading, Native};
use metheus_daemon_core::cards::{
    AuthorizationScope, CATALOG_JSON, CardPart, METHEUS_CATALOG_JSON, actions, catalog_version,
    decisions, forms,
    graph::{DataScope, Graph, MAX_COMPONENT_DEPTH, valid_pointer, valid_record_keys},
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
    lookup::include_extension(&mut catalog, &METHEUS);
    let defs = catalog
        .definitions
        .as_object_mut()
        .expect("catalog definitions");
    defs.remove("anyComponent");
    defs.remove("anyFunction");
    // Project the A2UI envelope onto show_card input without changing either
    // shipped catalog. The model can describe a component but cannot route it.
    defs.insert(
        "AccessibilityAttributes".into(),
        json!({
            "type": "object", "additionalProperties": false,
            "properties": {
                "label": {"$ref": "#/$defs/DynamicString"},
                "description": {"$ref": "#/$defs/DynamicString"},
                "live": {"enum": ["off", "polite", "assertive"]},
                "hidden": {"$ref": "#/$defs/DynamicBoolean"}
            }
        }),
    );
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
        fields["properties"]["@accessibility"] = json!({"$ref": "#/$defs/AccessibilityAttributes"});
        fields["additionalProperties"] = json!(false);
        schema["$defs"] = lookup::references(schema, &catalog.definitions);
    }
    catalog.components["Button"]["description"] = json!(
        "For each event Button, list input component IDs in its show_card responses entry's fieldIds (omit for none). Each field belongs to one decision and must be in the same record as its Button. Keep bindings and checks within that scope."
    );
    // Only the trusted Button gesture path can invoke openUrl.
    let open_url = catalog
        .functions
        .remove("openUrl")
        .expect("registered openUrl");
    assert_eq!(open_url["returnType"], "void");
    assert_eq!(open_url["requiresUserActivation"], true);
    assert!(matches!(
        open_url["allowedCallers"].as_str(),
        None | Some("rendererOnly")
    ));
    catalog.functions.retain(|_, function| {
        function["requiresUserActivation"] != true
            && matches!(
                function["allowedCallers"].as_str(),
                None | Some("rendererOnly" | "rendererOrAgent")
            )
    });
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

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ShowCard {
    #[schemars(with = "Option<String>")]
    card_id: Option<Uuid>,
    base_revision: Option<u32>,
    withdraw_reason: Option<String>,
    // Only creation needs an initial surface. Distinguish omitted fields from
    // an explicitly empty batch or object when validating that operation.
    components: Option<Vec<ComponentInput>>,
    #[serde(default)]
    #[schemars(schema_with = "open_object")]
    data: Option<Map<String, Value>>,
    // Avoid repeating the component schema and enum in every model request.
    // Serde still checks each update against SurfaceUpdate before staging.
    /// Ordered {components} or {path,value}.
    #[serde(default)]
    #[schemars(with = "Vec<Value>")]
    updates: Vec<SurfaceUpdate>,
    /// Event Button {componentId,groupId,blocking,lifetime:single_use|single_use_per_item|repeatable,fieldIds?:string[]}.
    #[serde(default)]
    #[schemars(with = "Vec<Value>")]
    responses: Option<Vec<decisions::ResponseRule>>,
    #[serde(default)]
    summary: String,
    #[serde(default, rename = "authorizationScope", alias = "authorization_scope")]
    authorization_scope: Option<AuthorizationScope>,
}

#[derive(Clone, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SurfaceUpdate {
    Components { components: Vec<ComponentInput> },
    Data { path: String, value: Value },
}

#[derive(Clone, Deserialize, JsonSchema)]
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

#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ComponentReference {
    #[serde(default)]
    components: Vec<String>,
    #[serde(default)]
    functions: Vec<String>,
    example: Option<lookup::Example>,
}

pub(super) fn register(app: &mut App) {
    repair::register(app);
    Native::shared(Loading::Deferred, SHOW_CARD, "Show a Bot Card")
        .aliases(&[
            "display a card",
            "interactive card",
            "a2ui",
            "展示卡片",
            "交互卡片",
            "a2ui卡片",
        ])
        .register(app);
    Native::shared(
        Loading::Deferred,
        CARD_COMPONENTS,
        "List Bot Card components",
    )
    .aliases(&["card reference", "卡片组件"])
    .register(app);
    app.add_open_tool(
        SHOW_CARD,
        "Visualize trends, compare records/images or coordinate inputs. Prefer ask_question for simple choices. \
         Card alone or with complementary text. Use summary, components (unique IDs from root), data. Pair Icons with Text. \
         With card_id + base_revision send updates + summary or withdraw_reason.",
        // Card staging is serialized on the Turn and needs no host write lock.
        ToolOptions {
            footprint: Some(Touches::Independent),
        },
        show_card,
    ).add_observer(refresh::stage_refresh);
    app.add_open_tool(
        CARD_COMPONENTS,
        "Fetch only missing show_card schemas or a reply example.",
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
    (bots, deliveries): (Query<&BotAgent>, Query<&TurnDelivery>),
    (recall, runtime, wake): (Option<Res<RecallResource>>, Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    let call = called.call;
    let agent = called.agent;
    if called.args.card_id.is_some()
        || called.args.base_revision.is_some()
        || called.args.withdraw_reason.is_some()
    {
        let scope = calls.get(call).ok().and_then(|&CallOf(entity)| {
            let (owner, _) = turns.get(entity).ok()?;
            let &BotAgent(bot_id) = bots.get(agent).ok()?;
            let from = deliveries
                .get(entity)
                .ok()
                .and_then(TurnDelivery::first_user);
            (owner.0 == agent).then_some(metheus_daemon_core::recall::RecallScope {
                bot_id,
                through: from.map_or(i64::MAX, |user| user.message_id - 1),
            })
        });
        let (Some(scope), Some(recall)) = (scope, recall) else {
            commands.entity(call).insert(tool_outcome(Err(
                "Change a card in this Conversation only.".into(),
            )));
            return;
        };
        let task = runtime
            .0
            .spawn(called.args.clone().change(recall.recall.clone(), scope));
        commands.entity(call).insert(Running::spawn(
            bevy_tasks::AsyncComputeTaskPool::get(),
            &wake,
            async move {
                task.await.unwrap_or(Err(refresh::ChangeError::Read(
                    "Could not read this Bot Card.",
                )))
            },
        ));
        return;
    }
    let mut references = ComponentReference::default();
    let card = calls.get(call).ok().and_then(|&CallOf(entity)| {
        let (owner, turn) = turns.get(entity).ok()?;
        (owner.0 == agent && access.allows(agent)).then(|| {
            (
                entity,
                turn.index,
                called.args.build(Uuid::new_v4(), 1, &mut references),
            )
        })
    });
    commands.queue(move |world: &mut World| {
        if world.get::<Decision>(call).is_none_or(Decision::is_decided) {
            return;
        }
        let result = (|| {
            let (turn, index, card) = card.ok_or("Bot Cards need an active Conversation reply.")?;
            stage(world, turn, agent, index, card?)
        })();
        if let Some(mut decision) = world.get_mut::<Decision>(call) {
            decision.decide(Decider::plugin(SHOW_CARD), references.outcome(result));
        }
    });
}

fn stage(
    world: &mut World,
    turn: Entity,
    agent: Entity,
    index: u64,
    (card, size): (CardPart, usize),
) -> Result<ToolResult, String> {
    let previous = world.get::<StagedCardBytes>(turn).map_or(2, |size| size.0);
    let replaced = card
        .update_id()
        .and_then(|id| StagedReply::update(world, agent, index, id))
        .map(serialized_size);
    let total = match replaced {
        Some(old) => previous - old + size,
        None => previous + usize::from(previous > 2) + size,
    };
    if total > MAX_REPLY_CARD_BYTES {
        return Err("Bot Cards in one reply may total at most 256 KiB.".into());
    }
    StagedReply::stage_card(world, agent, index, card)?;
    world.entity_mut(turn).insert(StagedCardBytes(total));
    Ok(ToolResult::success("Bot Card staged.".into()))
}

#[derive(Component)]
struct StagedCardBytes(usize);

fn tool_outcome(result: Result<ToolResult, String>) -> Outcome {
    Outcome::from(result.unwrap_or_else(|message| {
        ToolResult::failed(ToolExecutionError::invalid_args(&message).with_model_feedback(message))
    }))
}
impl ShowCard {
    fn has_initial_surface(&self) -> bool {
        self.components
            .as_ref()
            .is_some_and(|items| !items.is_empty())
            || self.data.as_ref().is_some_and(|data| !data.is_empty())
    }

    fn build(
        &self,
        id: Uuid,
        revision: u32,
        references: &mut ComponentReference,
    ) -> Result<(CardPart, usize), String> {
        if let Some(scope) = &self.authorization_scope {
            scope.validate()?;
        }
        let components = self
            .components
            .as_deref()
            .ok_or("Provide components for the Bot Card.")?;
        let data = self
            .data
            .as_ref()
            .ok_or("Provide data for the Bot Card, using {} for none.")?;
        if components.len() > MAX_COMPONENTS {
            return Err(format!(
                "Use at most {MAX_COMPONENTS} components per Bot Card."
            ));
        }
        if self.summary.trim().is_empty() {
            return Err("Provide a one-sentence summary.".into());
        }
        for value in data.values() {
            check_data_depth(value, 1)?;
        }
        let mut inputs = HashMap::new();
        let components = Self::batch(components, &mut inputs, references)?;
        let mut messages = BotCardMessages::new(
            id,
            &CATALOG.protocol_version,
            &CATALOG.catalog_id,
            components,
            Value::Object(data.clone()),
        );
        for update in &self.updates {
            if revision > 1 {
                update.check_keys(&messages)?;
            }
            match update {
                SurfaceUpdate::Components { components } => {
                    messages.update_components(Self::batch(
                        components,
                        &mut inputs,
                        references,
                    )?)?;
                }
                SurfaceUpdate::Data { path, value } => {
                    messages.update_data(path.clone(), value.clone())?;
                    check_data_depth(messages.data(), 0)?;
                }
            }
        }
        Self::validate(&messages, &inputs, references)?;
        let responses = self.responses.as_deref().unwrap_or_default();
        decisions::validate(&messages, responses)?;
        if revision > 1 {
            // Each revision replays independently. Do not charge old patches against
            // every subsequent revision's size limit.
            messages = BotCardMessages::new(
                id,
                &CATALOG.protocol_version,
                &CATALOG.catalog_id,
                messages.components().to_vec(),
                messages.data().clone(),
            );
        }
        let card = CardPart::BotCard {
            id,
            summary: self.summary.trim().to_owned(),
            catalog_version: catalog_version(),
            revision,
            authorization_scope: self.authorization_scope.clone(),
            responses: responses.to_vec(),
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
        references: &mut ComponentReference,
    ) -> Result<Vec<BotCardComponent>, String> {
        let mut ids = HashSet::with_capacity(batch.len());
        let mut components = Vec::with_capacity(batch.len());
        let mut errors = Vec::new();
        for input in batch {
            let Some(schema) = CATALOG.components.get(&input.component) else {
                errors.push(unknown_component(&input.component));
                continue;
            };
            let properties = Value::Object(input.properties.clone());
            if let Err(error) = check_schema(schema, &properties)
                .and_then(|()| input.check_properties())
                .and_then(|()| input.check_directives(true, None, references))
            {
                errors.push(format!("{} '{}': {error}", input.component, input.id));
                references.components.push(input.component.clone());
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
            return Err(errors.join("\n"));
        }
        Ok(components)
    }

    fn validate(
        messages: &BotCardMessages,
        inputs: &HashMap<&str, &ComponentInput>,
        references: &mut ComponentReference,
    ) -> Result<(), String> {
        let components = messages.components();
        let data = messages.data();
        let graph = Graph::for_rendering(components, data)
            .map_err(|error| references.render_error(error))?;
        let mut errors = Vec::new();
        for component in components {
            let input = inputs[component.id.as_str()];
            let placement = graph.placement(&input.id);
            let result = (|| {
                let relative = !placement.outside;
                let mut scopes = placement.scopes(data).peekable();
                if scopes.peek().is_none() {
                    input.check_directives(relative, None, references)?;
                }
                for scope in scopes {
                    input.check_directives(relative, Some(scope), references)?;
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
                references.components.push(input.component.clone());
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }
        forms::validate_for_rendering(components, data, &graph)
            .map_err(|error| references.render_error(error))
    }
}

impl ComponentReference {
    fn outcome(self, result: Result<ToolResult, String>) -> Outcome {
        if self.components.is_empty() && self.functions.is_empty() {
            return tool_outcome(result);
        }
        Outcome::from(result.unwrap_or_else(|message| {
            let mut feedback = self
                .lookup()
                .expect("only registered schemas are collected");
            feedback["error"] = json!(message);
            ToolResult::failed(
                ToolExecutionError::invalid_args(message).with_model_output(feedback.into()),
            )
        }))
    }

    fn render_error(&mut self, error: metheus_daemon_core::cards::RenderError) -> String {
        self.components.extend(error.component);
        error.message
    }
}

fn assign_function_catalog(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            if fields
                .get("@call")
                .and_then(Value::as_str)
                .is_some_and(|name| !name.starts_with('@'))
            {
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
                    .ok_or("'url' must be a literal HTTPS URL.")?;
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
        if let Some(key) = self.properties.get("rowKey").and_then(Value::as_str)
            && !valid_record_keys(rows, key)
        {
            return Err("Table row keys must be unique nonempty strings.".into());
        }
        for row in rows {
            let row = row
                .as_object()
                .ok_or("Bind Table rows to an array of records.")?;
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

    fn check_directives(
        &self,
        relative: bool,
        data: Option<DataScope<'_>>,
        references: &mut ComponentReference,
    ) -> Result<(), String> {
        content::validate(self, data)?;
        let mut validation = DirectiveValidation {
            relative,
            data,
            references,
        };
        for (name, value) in &self.properties {
            if self.component == "Button"
                && name == "action"
                && let Some(call) = value.get("functionCall")
            {
                validation.check(&call["args"], 3)?;
            } else {
                validation.check(value, 1)?;
                if name == "@accessibility" {
                    check_accessibility(value)?;
                } else if name != "@checks" {
                    check_display_function(value)?;
                }
            }
        }
        measurements::validate(&self.component, &self.properties, data)
    }
}

fn check_accessibility(attributes: &Value) -> Result<(), String> {
    // Rig treats optional nulls as absent. The A2UI message schema rejects them.
    if attributes
        .as_object()
        .is_some_and(|fields| fields.values().any(Value::is_null))
    {
        return Err("@accessibility attributes cannot be null.".into());
    }
    if let Some(name) = attributes["hidden"]["@call"].as_str()
        && !matches!(
            CATALOG.functions[name]["returnType"].as_str(),
            Some("boolean" | "validationResult")
        )
    {
        return Err("@accessibility.hidden requires a boolean or validation result.".into());
    }
    check_display_function(&attributes["label"])?;
    check_display_function(&attributes["description"])
}

// The current catalogs accept calls in display text, check expressions and
// gesture actions. Numeric and writable inputs only accept literals or paths.
fn check_display_function(value: &Value) -> Result<(), String> {
    match value {
        Value::Object(fields) => {
            if let Some(name) = fields.get("@call").and_then(Value::as_str) {
                if name == "@index" || CATALOG.functions[name]["returnType"] != "string" {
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

struct DirectiveValidation<'data, 'refs> {
    relative: bool,
    data: Option<DataScope<'data>>,
    references: &'refs mut ComponentReference,
}

impl DirectiveValidation<'_, '_> {
    fn check(&mut self, value: &Value, depth: usize) -> Result<(), String> {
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
                    if !valid_pointer(path, self.relative) {
                        return Err(format!(
                            "Invalid JSON pointer '{path}'. Use an absolute JSON Pointer or an item-relative path inside a List template. Escape '~' as '~0' and '/' as '~1'."
                        ));
                    }
                } else if fields.contains_key("@call") {
                    functions::validate(value, self, depth).inspect_err(|_| {
                        if let Some(name) = value["@call"].as_str()
                            && CATALOG.functions.contains_key(name)
                        {
                            self.references.functions.push(name.to_owned());
                        }
                    })?;
                } else if let Some(key) = fields
                    .keys()
                    .find(|key| key.starts_with('@') && !key.starts_with("@@"))
                {
                    return Err(format!("Unsupported directive '{key}'."));
                }
                for value in fields.values() {
                    self.check(value, depth + 1)?;
                }
            }
            Value::Array(values) => {
                for value in values {
                    self.check(value, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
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
