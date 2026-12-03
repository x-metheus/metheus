use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

const MAX_ID: usize = 64;
const MAX_PROMPT: usize = 1024;
const MAX_LABEL: usize = 256;
const MAX_OPTIONS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum CardPart {
    Question {
        id: Uuid,
        question: Question,
    },
    BotCard {
        id: Uuid,
        summary: String,
        catalog_version: u32,
        messages: [Value; 3],
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    pub(crate) id: String,
    pub(crate) prompt: String,
    pub(crate) kind: QuestionKind,
    #[serde(default = "required_by_default")]
    pub(crate) required: bool,
    pub(crate) options: Vec<QuestionOption>,
}

fn required_by_default() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum QuestionKind {
    Single,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuestionOption {
    pub(crate) id: String,
    pub(crate) label: String,
}

impl Question {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.prompt.trim().is_empty() || self.prompt.chars().count() > MAX_PROMPT {
            return Err("The question prompt must contain 1–1024 characters and cannot be blank.");
        }
        if !(1..=MAX_OPTIONS).contains(&self.options.len()) {
            return Err("A single-choice question requires 1–10 options.");
        }
        let ids = std::iter::once(&self.id).chain(self.options.iter().map(|option| &option.id));
        for (index, id) in ids.clone().enumerate() {
            if id.is_empty()
                || id.len() > MAX_ID
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                || ids.clone().take(index).any(|previous| previous == id)
            {
                return Err(
                    "Question and option IDs must be unique ASCII slugs of 1–64 characters.",
                );
            }
        }
        if self.options.iter().any(|option| {
            option.label.trim().is_empty() || option.label.chars().count() > MAX_LABEL
        }) {
            return Err("Option labels must contain 1–256 characters and cannot be blank.");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CardLink {
    pub(crate) message_id: i64,
    pub(crate) card_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Selection {
    pub(crate) question_id: String,
    pub(crate) option_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CardResponse {
    pub(crate) card: CardLink,
    pub(crate) selection: Selection,
    pub(crate) entered_values: BTreeMap<String, Value>,
    pub(crate) bot_authored: BotAuthored,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BotAuthored {
    pub(crate) prompt: String,
    pub(crate) option_label: String,
}
