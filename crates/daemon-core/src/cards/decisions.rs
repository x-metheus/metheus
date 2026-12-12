//! The daemon binds each event button to one decision in its committed card.

use std::collections::{HashMap, HashSet};

use metheus_protocol::bot_card::BotCardMessages;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::actions::is_response_button;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum ActionLifetime {
    SingleUse,
    Repeatable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResponseRule {
    pub component_id: String,
    /// Alternatives share this decision.
    pub group_id: String,
    /// Input component IDs to submit. Omit for none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub field_ids: Vec<String>,
    /// Work needs this answer. Single use only.
    pub blocking: bool,
    pub lifetime: ActionLifetime,
}

pub(crate) struct Request<'a> {
    pub group_id: &'a str,
    pub blocking: bool,
    pub repeatable: bool,
}

/// An empty list template cannot create a request. Alternatives share one row.
pub(super) fn available<'a>(
    messages: &BotCardMessages,
    rules: &'a [ResponseRule],
) -> Vec<Request<'a>> {
    if rules.is_empty() {
        return Vec::new();
    }
    let Ok(graph) = super::graph::Graph::build(messages.components(), messages.data()) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    rules
        .iter()
        .filter(|rule| graph.renders_button(&rule.component_id) && seen.insert(&rule.group_id))
        .map(|rule| Request {
            group_id: &rule.group_id,
            blocking: rule.blocking,
            repeatable: rule.lifetime == ActionLifetime::Repeatable,
        })
        .collect()
}

pub fn validate(messages: &BotCardMessages, rules: &[ResponseRule]) -> Result<(), String> {
    let mut buttons: HashSet<_> = messages
        .components()
        .iter()
        .filter(|c| is_response_button(c))
        .map(|c| c.id.as_str())
        .collect();
    let mut groups = HashMap::new();
    for rule in rules {
        if !buttons.remove(rule.component_id.as_str()) {
            return Err(format!(
                "Declare exactly one response per event Button. '{}' is local, missing or duplicated.",
                rule.component_id
            ));
        }
        if rule.group_id.trim().is_empty() || rule.group_id.len() > super::MAX_ID {
            return Err("Provide a nonblank groupId of at most 64 bytes.".into());
        }
        if rule.blocking && rule.lifetime == ActionLifetime::Repeatable {
            return Err(format!(
                "A repeatable action cannot block work: '{}'.",
                rule.component_id
            ));
        }
        let policy = (rule.blocking, rule.lifetime);
        if groups
            .insert(&rule.group_id, policy)
            .is_some_and(|previous| previous != policy)
        {
            return Err(format!(
                "Alternatives in group '{}' must agree on blocking and lifetime.",
                rule.group_id
            ));
        }
    }
    if let Some(id) = buttons.into_iter().min() {
        return Err(format!("Missing response rule for event Button '{id}'."));
    }
    let graph = super::graph::Graph::build(messages.components(), messages.data())?;
    super::forms::validate_scopes(messages.components(), rules, &graph)
}
