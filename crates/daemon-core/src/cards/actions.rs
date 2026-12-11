use std::collections::BTreeMap;

use metheus_protocol::Problem;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::graph::{DataScope, Graph};
use super::response::ValidationError;
use super::{BotAuthored, CardLink, CardResponse, Selection};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActionSelection {
    component_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "specta", specta(type = Option<specta_typescript::Number>))]
    pub(super) item_index: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ActionSubmission {
    component_id: String,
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
    context: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) prefilled_values: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    fields: BTreeMap<String, super::forms::FieldContext>,
}

pub(crate) fn components(messages: &[Value; 3]) -> &[Value] {
    messages[1]["updateComponents"]["components"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

pub(crate) fn is_response_button(component: &Value) -> bool {
    component["component"] == "Button" && component["action"]["event"].is_object()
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
                return path
                    .as_str()
                    .and_then(|path| data.pointer(path))
                    .cloned()
                    .ok_or("Action context binding is missing from the data model.");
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
    button: &Value,
    components: &[Value],
    data: DataScope<'_>,
) -> Result<Option<ActionContext>, &'static str> {
    let label = components
        .iter()
        .find(|child| child["id"] == button["child"] && child["component"] == "Text")
        .and_then(|child| resolve_text(&child["text"], data))
        .filter(|label| !label.trim().is_empty())
        .ok_or("A Button needs a Text child with a nonblank literal or bound label.")?;
    if !is_response_button(button) {
        let url = resolve_text(&button["action"]["functionCall"]["args"]["url"], data);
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

    let event = &button["action"]["event"];
    let name = event["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or("An action event needs a nonblank name.")?;
    if event
        .get("userMessage")
        .is_some_and(|value| resolve_text(value, data).is_none())
    {
        return Err("Action userMessage must resolve to text.");
    }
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
        context,
        prefilled_values: BTreeMap::new(),
        fields: BTreeMap::new(),
    }))
}

pub(crate) fn respond(
    card: CardLink,
    submission: ActionSubmission,
    messages: &[Value; 3],
) -> Result<CardResponse, ValidationError> {
    let unavailable = || {
        ValidationError::new(
            Problem::CardActionUnavailable,
            "Select a response button offered by this Bot Card.",
        )
        .at("action.componentId")
    };
    let ActionSubmission {
        component_id,
        item_index,
        values,
    } = submission;
    let components = components(messages);
    let button = components
        .iter()
        .find(|component| component["id"] == component_id && is_response_button(component))
        .ok_or_else(unavailable)?;
    let data = &messages[2]["updateDataModel"]["value"];
    let graph = Graph::build(components, data)
        .map_err(|reason| ValidationError::new(Problem::CardDefinitionInvalid, reason))?;
    let placement = graph.placement(&component_id);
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
    let mut context = resolve(button, components, DataScope::new(data, item))
        .map_err(|reason| ValidationError::new(Problem::CardDefinitionInvalid, reason))?
        .ok_or_else(unavailable)?;
    let form = super::forms::submit(components, button, data, &graph, item_index, &values)?;
    context.prefilled_values = form.prefilled;
    context.fields = form.fields;
    Ok(CardResponse {
        card,
        selection: Selection::Action(ActionSelection {
            component_id,
            item_index,
        }),
        entered_values: form.entered,
        bot_authored: BotAuthored::Action(Box::new(context)),
    })
}
