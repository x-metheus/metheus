use std::collections::BTreeMap;

use metheus_protocol::{
    Problem,
    bot_card::{BotCardComponent, BotCardMessages, ComponentId},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::graph::{DataScope, Graph};
use super::response::ValidationError;
use super::{BotAuthored, CardLink, CardResponse, Selection};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActionSelection {
    component_id: ComponentId,
    pub(crate) group_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "specta", specta(type = Option<specta_typescript::Number>))]
    pub(super) item_index: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ActionSubmission {
    version: String,
    action: Action,
}

impl ActionSubmission {
    pub(crate) fn component_id(&self) -> &str {
        self.action.source_component_id.as_str()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Action {
    surface_id: uuid::Uuid,
    source_component_id: ComponentId,
    name: String,
    user_message: Option<String>,
    context: serde_json::Map<String, Value>,
    #[serde(rename = "timestamp")]
    _timestamp: chrono::DateTime<chrono::FixedOffset>,
    metadata: ActionMetadata,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionMetadata {
    extensions: ActionExtensions,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionExtensions {
    metheus: MetheusAction,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MetheusAction {
    revision: u32,
    item_index: Option<usize>,
    #[serde(default)]
    values: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ActionContext {
    action_name: String,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    user_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) prefilled_values: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    fields: BTreeMap<String, super::forms::FieldContext>,
}

pub(crate) fn is_response_button(component: &BotCardComponent) -> bool {
    component.component == "Button" && component.property("action")["event"].is_object()
}

pub(super) fn resolve_text<'a>(value: &'a Value, data: DataScope<'a>) -> Option<&'a str> {
    match value.get("@path") {
        Some(path) => data.pointer(path.as_str()?)?.as_str(),
        None => value.as_str(),
    }
}

fn resolve_context(value: &Value, data: DataScope<'_>) -> Result<Value, &'static str> {
    Ok(match value {
        Value::Object(fields) => {
            if let Some(path) = fields.get("@path") {
                let value = path
                    .as_str()
                    .and_then(|path| data.pointer(path))
                    .ok_or("Action context binding is missing from the data model.")?;
                // Compare identity so a template's current record remains valid.
                if std::ptr::eq(value, data.root) {
                    return Err("Action context cannot include the entire data model.");
                }
                return Ok(value.clone());
            }
            if fields.contains_key("@call") {
                return Err("Action context accepts literals and data bindings.");
            }
            Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| {
                        resolve_context(value, data).map(|resolved| (key.clone(), resolved))
                    })
                    .collect::<Result<_, _>>()?,
            )
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| resolve_context(item, data))
                .collect::<Result<_, _>>()?,
        ),
        _ => value.clone(),
    })
}

// Both creation and response admission resolve against the immutable initial data.
pub fn resolve(
    button: &BotCardComponent,
    components: &[BotCardComponent],
    data: DataScope<'_>,
) -> Result<Option<ActionContext>, &'static str> {
    let label = components
        .iter()
        .find(|child| button.property("child") == child.id.as_str() && child.component == "Text")
        .and_then(|child| resolve_text(child.property("text"), data))
        .filter(|label| !label.trim().is_empty())
        .ok_or("A Button needs a Text child with a nonblank literal or bound label.")?;
    let action = button.property("action");
    if !is_response_button(button) {
        let url = resolve_text(&action["functionCall"]["args"]["url"], data);
        let valid = url.is_some_and(|url| {
            url.split_once("://").is_some_and(|(scheme, _)| {
                scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
            }) && url::Url::parse(url).is_ok()
        });
        return if valid {
            Ok(None)
        } else {
            Err("openUrl requires an absolute HTTP or HTTPS URL.")
        };
    }

    let event = &action["event"];
    let name = event["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or("An action event needs a nonblank name.")?;
    let user_message = event
        .get("userMessage")
        .map(|value| {
            resolve_text(value, data)
                .map(str::to_owned)
                .ok_or("Action userMessage must resolve to text.")
        })
        .transpose()?;
    let context = event
        .get("context")
        .map(|value| {
            if !value.is_object() {
                return Err("Action context must be an object.");
            }
            resolve_context(value, data)
        })
        .transpose()?;
    Ok(Some(ActionContext {
        action_name: name.to_owned(),
        label: label.to_owned(),
        user_message,
        context,
        prefilled_values: BTreeMap::new(),
        fields: BTreeMap::new(),
    }))
}

pub(crate) fn respond(
    card: CardLink,
    submission: ActionSubmission,
    rule: &super::decisions::ResponseRule,
    revision: u32,
    messages: &BotCardMessages,
) -> Result<CardResponse, ValidationError> {
    let unavailable = || {
        ValidationError::new(
            Problem::CardActionUnavailable,
            "Select a response button offered by this Bot Card.",
        )
        .at("action.componentId")
    };
    let action = submission.action;
    let component_id = action.source_component_id;
    let metadata = action.metadata.extensions.metheus;
    if submission.version != "1.0"
        || action.surface_id != card.card_id
        || action.surface_id != messages.surface_id()
        || revision != metadata.revision
    {
        return Err(unavailable());
    }
    let item_index = metadata.item_index;
    let values = metadata.values;
    let components = messages.components();
    let button = components
        .iter()
        .find(|component| component.id == component_id && is_response_button(component))
        .ok_or_else(unavailable)?;
    let data = messages.data();
    let graph = Graph::build(components, data)
        .map_err(|reason| ValidationError::new(Problem::CardDefinitionInvalid, reason))?;
    let placement = graph.placement(component_id.as_str());
    let item = match item_index {
        Some(index) => Some(
            placement
                .items()
                .and_then(|items| items.get(index))
                .ok_or_else(|| {
                    ValidationError::new(
                        Problem::CardItemUnavailable,
                        "Select a valid Bot Card item index for this response button.",
                    )
                    .at("action.itemIndex")
                })?,
        ),
        None if placement.outside => None,
        None => {
            return Err(ValidationError::new(
                Problem::CardItemUnavailable,
                "This response button requires a Bot Card item index.",
            )
            .at("action.itemIndex"));
        }
    };
    let scope = DataScope::new(data, item);
    let mut context = resolve(button, components, scope)
        .map_err(|reason| ValidationError::new(Problem::CardDefinitionInvalid, reason))?
        .ok_or_else(unavailable)?;
    // Compare all Bot-authored content against the displayed revision. Only
    // the reconstructed values may enter the Conversation or approval review.
    if action.name != context.action_name
        || action.user_message != context.user_message
        || context
            .context
            .as_ref()
            .and_then(Value::as_object)
            .map_or(!action.context.is_empty(), |expected| {
                expected != &action.context
            })
    {
        return Err(unavailable());
    }
    let form = super::forms::submit(components, button, rule, scope, &graph, &values)?;
    context.prefilled_values = form.prefilled;
    context.fields = form.fields;
    Ok(CardResponse {
        card,
        selection: Selection::Action(ActionSelection {
            component_id,
            group_id: rule.group_id.clone(),
            item_index,
        }),
        entered_values: form.entered,
        bot_authored: BotAuthored::Action(Box::new(context)),
    })
}
