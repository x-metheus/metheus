//! The daemon binds each event button to one decision in its committed card.

use std::collections::{HashMap, HashSet};

use metheus_protocol::bot_card::{BotCardMessages, ComponentId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::actions::is_response_button;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ActionLifetime {
    SingleUse,
    SingleUsePerItem,
    Repeatable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResponseRule {
    #[schemars(with = "String")]
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub component_id: ComponentId,
    /// Alternatives share this decision.
    pub group_id: String,
    /// Input component IDs to submit. Omit for none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    #[cfg_attr(feature = "specta", specta(type = Vec<String>))]
    pub field_ids: Vec<ComponentId>,
    /// Work needs this answer. Single use only.
    pub blocking: bool,
    pub lifetime: ActionLifetime,
}

pub(crate) struct Request<'a> {
    pub group_id: Option<&'a str>,
    pub item_key: Option<&'a str>,
    pub blocking: bool,
    pub repeatable: bool,
}

/// An empty list template cannot create a request. Alternatives share one row.
pub(super) fn available<'a>(
    messages: &'a BotCardMessages,
    rules: &'a [ResponseRule],
) -> Vec<Request<'a>> {
    if rules.is_empty() {
        return Vec::new();
    }
    let Ok(graph) = super::graph::Graph::build(messages.components(), messages.data()) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut requests = Vec::new();
    for rule in rules {
        if !graph.renders_button(rule.component_id.as_str()) || !seen.insert(&rule.group_id) {
            continue;
        }
        let placement = graph.placement(rule.component_id.as_str());
        let request = |item_key| Request {
            group_id: Some(&rule.group_id),
            item_key,
            blocking: rule.blocking,
            repeatable: rule.lifetime == ActionLifetime::Repeatable,
        };
        if rule.lifetime == ActionLifetime::SingleUse || placement.outside {
            requests.push(request(None));
        } else {
            requests.extend(placement.keyed_items().map(|(key, _)| request(Some(key))));
        }
    }
    requests
}

pub fn validate(messages: &BotCardMessages, rules: &[ResponseRule]) -> Result<(), String> {
    let mut buttons: HashSet<_> = messages
        .components()
        .iter()
        .filter(|c| is_response_button(c))
        .map(|c| c.id.as_str())
        .collect();
    let graph = super::graph::Graph::build(messages.components(), messages.data())?;
    let mut groups = HashMap::new();
    for rule in rules {
        if !buttons.remove(rule.component_id.as_str()) {
            return Err(format!(
                "Declare exactly one response per event Button. '{}' is local, missing or duplicated.",
                rule.component_id.as_str()
            ));
        }
        if rule.group_id.trim().is_empty() || rule.group_id.len() > super::MAX_ID {
            return Err("Provide a nonblank groupId of at most 64 bytes.".into());
        }
        if rule.blocking && rule.lifetime == ActionLifetime::Repeatable {
            return Err(format!(
                "A repeatable action cannot block work: '{}'.",
                rule.component_id.as_str()
            ));
        }
        let template = graph.placement(rule.component_id.as_str()).list();
        if rule.lifetime == ActionLifetime::SingleUsePerItem && template.is_none() {
            return Err("single_use_per_item requires a repeated Button with rowKey.".into());
        }
        let scope = if rule.lifetime == ActionLifetime::SingleUse {
            None
        } else {
            template
        };
        let policy = (rule.blocking, rule.lifetime, scope);
        if groups
            .insert(&rule.group_id, policy)
            .is_some_and(|previous| previous != policy)
        {
            return Err(format!(
                "Alternatives in group '{}' must agree on blocking and lifetime and target the same records.",
                rule.group_id
            ));
        }
    }
    if let Some(id) = buttons.into_iter().min() {
        return Err(format!("Missing response rule for event Button '{id}'."));
    }
    super::forms::validate_scopes(messages.components(), rules, &graph, messages.data())
}
