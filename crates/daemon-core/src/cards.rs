pub mod actions;
pub mod decisions;
pub mod forms;
pub mod graph;
pub mod interpolation;
pub(crate) mod response;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use chrono::DateTime;
use metheus_protocol::{
    Problem,
    bot_card::{BotCardMessages, DeleteSurfaceMessage},
};
use response::ValidationError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[cfg(test)]
mod tests;

const MAX_ID: usize = 64;
const MAX_PROMPT: usize = 1024;
const MAX_LABEL: usize = 256;
const MAX_OPTIONS: usize = 10;
const MAX_QUESTIONS: usize = 10;
const MAX_ANSWER: u32 = 1024;

pub const CATALOG_JSON: &str = include_str!("cards/bot-card-v1.json");
pub const METHEUS_CATALOG_JSON: &str = include_str!("cards/metheus-v1.json");

pub const AUTHORIZATION_SCOPE_VERSION: u8 = 1;
pub const AUTHORIZATION_CONTEXT_VERSION: u8 = 1;

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorizationScope {
    pub version: u8,
    pub target: String,
    pub operations: Vec<String>,
    pub resources: Vec<String>,
    pub credential_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl AuthorizationScope {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != AUTHORIZATION_SCOPE_VERSION {
            return Err(format!(
                "Unsupported Card authorization scope version {}.",
                self.version
            ));
        }
        if self.target.trim().is_empty() {
            return Err("Card authorization scope needs a target.".into());
        }
        if self.operations.is_empty()
            || self
                .operations
                .iter()
                .any(|operation| operation.trim().is_empty() || operation == "*")
        {
            return Err(
                "Card authorization scope needs one or more explicit operations without wildcards."
                    .into(),
            );
        }
        if self.operations.iter().any(|operation| {
            let operation = operation.to_ascii_lowercase();
            [
                "delete",
                "publish",
                "send",
                "purchase",
                "pay",
                "subscribe",
                "production",
                "credential",
            ]
            .iter()
            .any(|blocked| operation.contains(blocked))
        }) {
            return Err(
                "Card authorization scopes cannot confirm high-impact operations. Ask the user for a new intent."
                    .into(),
            );
        }
        if self
            .resources
            .iter()
            .chain(self.credential_scope.iter())
            .any(|value| value.trim().is_empty() || value == "*")
        {
            return Err("Card authorization scope entries must be explicit.".into());
        }
        if let Some(expires_at) = &self.expires_at {
            DateTime::parse_from_rfc3339(expires_at)
                .map_err(|_| "Card authorization scope expiry must be RFC 3339.")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum AuthorizationRun {
    Conversation { message_id: i64 },
    ScheduledTask { run_id: Uuid },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CardAuthorizationSource {
    pub card_id: Uuid,
    pub card_revision: u32,
    pub response_id: Uuid,
    pub source_message_id: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorizationConfirmation {
    pub kind: String,
    pub response_id: Uuid,
    pub source_message_id: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorizedOperation {
    pub operation: String,
    pub resource: Option<String>,
}

/// Durable authorization facts created when a Card Response is admitted.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorizationContext {
    pub version: u8,
    pub run: AuthorizationRun,
    pub bot: Uuid,
    pub source: CardAuthorizationSource,
    pub target: String,
    pub allowed_operations: Vec<String>,
    pub allowed_resources: Vec<String>,
    pub credential_scope: Vec<String>,
    pub authorization_revision: i64,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    pub confirmation: AuthorizationConfirmation,
    pub executed_operations: Vec<AuthorizedOperation>,
    pub pending_operations: Vec<AuthorizedOperation>,
}

impl AuthorizationContext {
    pub fn from_scope(
        scope: Option<&AuthorizationScope>,
        bot: Uuid,
        conversation_message_id: i64,
        source: CardAuthorizationSource,
        authorization_revision: i64,
    ) -> Self {
        let (target, allowed_operations, allowed_resources, credential_scope, expires_at) = scope
            .map(|scope| {
                (
                    scope.target.clone(),
                    scope.operations.clone(),
                    scope.resources.clone(),
                    scope.credential_scope.clone(),
                    scope.expires_at.clone(),
                )
            })
            .unwrap_or_else(|| (String::new(), Vec::new(), Vec::new(), Vec::new(), None));
        let confirmation = AuthorizationConfirmation {
            kind: "card_response".into(),
            response_id: source.response_id,
            source_message_id: source.source_message_id,
        };
        Self {
            version: AUTHORIZATION_CONTEXT_VERSION,
            run: AuthorizationRun::Conversation {
                message_id: conversation_message_id,
            },
            bot,
            source,
            target,
            allowed_operations,
            allowed_resources,
            credential_scope,
            authorization_revision,
            expires_at,
            revoked_at: None,
            confirmation,
            executed_operations: Vec::new(),
            pending_operations: Vec::new(),
        }
    }

    pub fn has_scope(&self) -> bool {
        !self.allowed_operations.is_empty()
    }
}

/// Pre-publication failure and the specific catalog entry that can help repair it.
/// Whole-card limits and topology errors need no component definition.
#[derive(Debug)]
pub struct RenderError {
    pub component: Option<String>,
    pub message: String,
}

impl RenderError {
    fn for_component(component: &str, message: impl Into<String>) -> Self {
        Self {
            component: Some(component.to_owned()),
            message: message.into(),
        }
    }
}

impl From<String> for RenderError {
    fn from(message: String) -> Self {
        Self {
            component: None,
            message,
        }
    }
}

/// Reads the current catalog version in both debug and release builds.
pub fn catalog_version() -> u32 {
    static VERSION: LazyLock<u32> = LazyLock::new(|| {
        let version = |source| {
            let catalog: Value = serde_json::from_str(source).expect("embedded Bot Card catalog");
            let version = catalog["metadata"]["extensions"]["metheus"]["catalogVersion"]
                .as_u64()
                .expect("embedded Bot Card catalog version");
            u32::try_from(version).expect("valid catalog version")
        };
        let version_number = version(CATALOG_JSON);
        assert_eq!(version_number, version(METHEUS_CATALOG_JSON));
        version_number
    });
    *VERSION
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum CardPart {
    Question {
        id: Uuid,
        blocking: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authorization_scope: Option<AuthorizationScope>,
        #[serde(flatten)]
        form: QuestionForm,
    },
    BotCard {
        id: Uuid,
        summary: String,
        catalog_version: u32,
        revision: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authorization_scope: Option<AuthorizationScope>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        responses: Vec<decisions::ResponseRule>,
        messages: Box<BotCardMessages>,
    },
    Withdrawn {
        id: Uuid,
        revision: u32,
        reason: String,
        messages: [DeleteSurfaceMessage; 1],
    },
}

impl CardPart {
    pub(crate) fn id(&self) -> Uuid {
        match self {
            Self::Question { id, .. } | Self::BotCard { id, .. } | Self::Withdrawn { id, .. } => {
                *id
            }
        }
    }

    pub(crate) fn authorization_scope(&self) -> Option<&AuthorizationScope> {
        match self {
            Self::Question {
                authorization_scope,
                ..
            }
            | Self::BotCard {
                authorization_scope,
                ..
            } => authorization_scope.as_ref(),
            Self::Withdrawn { .. } => None,
        }
    }

    pub(crate) fn authorization_revision(&self) -> u32 {
        match self {
            Self::BotCard { revision, .. } | Self::Withdrawn { revision, .. } => *revision,
            Self::Question { .. } => 1,
        }
    }

    /// A replacement is staged against an existing card, never appended to a new reply.
    pub fn update_id(&self) -> Option<Uuid> {
        match self {
            Self::BotCard {
                id, revision: 2.., ..
            }
            | Self::Withdrawn { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// Returns the Bot Card summary or all Bot Question prompts in order.
    pub(crate) fn description_lines(&self) -> impl Iterator<Item = &str> {
        let (summary, questions) = match self {
            Self::BotCard { summary, .. } => (Some(summary.as_str()), &[][..]),
            Self::Withdrawn { reason, .. } => (Some(reason.as_str()), &[][..]),
            Self::Question {
                form: QuestionForm::Single { question },
                ..
            } => (None, std::slice::from_ref(question)),
            Self::Question {
                form: QuestionForm::Form { questions },
                ..
            } => (None, questions.as_slice()),
        };
        summary
            .into_iter()
            .chain(questions.iter().map(|question| question.prompt.as_str()))
    }

    /// Preserve the original order for ordinal references. Large cards can be read by ID.
    pub(crate) fn model_context(&self) -> Value {
        let Self::BotCard {
            id,
            revision,
            summary,
            messages,
            ..
        } = self
        else {
            return json!(self);
        };
        let mut context = json!({
            "kind": "bot_card", "id": id, "revision": revision,
            "summary": summary.chars().take(512).collect::<String>(),
        });
        match graph::Graph::ordered_choices(messages.components(), messages.data()) {
            Some(choices) if choices.is_empty() => {}
            Some(choices) => context["choices"] = Value::Array(choices),
            None => context["choices_omitted"] = json!(true),
        }
        context
    }

    pub(crate) fn is_blocking(&self) -> bool {
        self.requests().iter().any(|request| request.blocking)
    }

    pub fn is_interactive(&self) -> bool {
        !self.requests().is_empty()
    }

    pub(crate) fn requests(&self) -> Vec<decisions::Request<'_>> {
        match self {
            Self::Withdrawn { .. } => Vec::new(),
            Self::Question { blocking, .. } => vec![decisions::Request {
                group_id: None,
                item_key: None,
                blocking: *blocking,
                repeatable: false,
            }],
            Self::BotCard {
                messages,
                responses,
                ..
            } => decisions::available(messages, responses),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(untagged)]
pub enum QuestionForm {
    // Keep the singular shape readable in stored replies and on the single-click path.
    Single { question: Question },
    Form { questions: Vec<Question> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub(crate) id: String,
    pub(crate) prompt: String,
    pub(crate) kind: QuestionKind,
    #[serde(default = "required_by_default")]
    pub(crate) required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) options: Vec<QuestionOption>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "specta", specta(type = crate::store::JsonTrue))]
    pub(crate) other: bool,
}

fn required_by_default() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub(crate) enum QuestionKind {
    Single,
    Multiple,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(deny_unknown_fields)]
pub(crate) struct QuestionOption {
    pub(crate) id: String,
    pub(crate) label: String,
}

impl QuestionForm {
    pub fn build(questions: &[Question]) -> Result<Self, String> {
        if !(1..=MAX_QUESTIONS).contains(&questions.len()) {
            return Err("A Bot Question requires 1–10 questions.".into());
        }
        let mut ids = HashSet::new();
        for (index, question) in questions.iter().enumerate() {
            question
                .validate(&mut ids)
                .map_err(|reason| format!("Question {}: {reason}", index + 1))?;
        }
        Ok(match questions {
            [question] if question.kind == QuestionKind::Single && !question.other => {
                Self::Single {
                    question: question.clone(),
                }
            }
            _ => Self::Form {
                questions: questions.to_vec(),
            },
        })
    }

    pub(crate) fn respond_to_single(
        self,
        card: CardLink,
        selection: SingleSelection,
    ) -> Result<CardResponse, ValidationError> {
        let Self::Single { question } = self else {
            return Err(ValidationError::new(
                Problem::QuestionResponseMismatch,
                "Submit answers for the Bot Question form.",
            )
            .at("selection"));
        };
        if question.id != selection.question_id {
            return Err(ValidationError::new(
                Problem::QuestionResponseMismatch,
                "The response contains an unknown question ID.",
            )
            .at("selection.questionId"));
        }
        let option = question
            .options
            .into_iter()
            .find(|option| option.id == selection.option_id)
            .ok_or_else(|| {
                ValidationError::new(
                    Problem::QuestionOptionUnavailable,
                    "Select an offered option for this question.",
                )
                .at("selection.optionId")
            })?;
        Ok(CardResponse {
            card,
            selection: Selection::Single(selection),
            entered_values: BTreeMap::new(),
            bot_authored: BotAuthored::Single {
                prompt: question.prompt,
                option_label: option.label,
            },
        })
    }

    pub(crate) fn respond(
        self,
        card: CardLink,
        answers: Vec<QuestionAnswer>,
    ) -> Result<CardResponse, ValidationError> {
        let questions = match self {
            Self::Single { question } => vec![question],
            Self::Form { questions } => questions,
        };
        let mut by_question = HashMap::new();
        for (index, answer) in answers.into_iter().enumerate() {
            if !questions
                .iter()
                .any(|question| question.id == answer.question_id)
            {
                return Err(ValidationError::new(
                    Problem::QuestionResponseMismatch,
                    "The response contains an unknown question ID.",
                )
                .at(format!("answers.{index}.questionId")));
            }
            if by_question
                .insert(answer.question_id.clone(), (index, answer))
                .is_some()
            {
                return Err(ValidationError::new(
                    Problem::QuestionAnswerDuplicate,
                    "A question ID cannot be submitted more than once.",
                )
                .at(format!("answers.{index}.questionId")));
            }
        }

        let mut selection = Vec::new();
        let mut entered_values = BTreeMap::new();
        let mut bot_authored = Vec::new();
        for question in questions {
            let submitted = by_question.remove(&question.id);
            let (index, answer) = submitted.map_or_else(
                || (None, QuestionAnswer::default()),
                |(index, answer)| (Some(index), answer),
            );
            let (option_labels, entered) =
                question
                    .resolve_answer(&answer)
                    .map_err(|error| match index {
                        Some(index) => error.within(&format!("answers.{index}")),
                        None => error.at("answers"),
                    })?;
            if !answer.option_ids.is_empty() || entered.is_some() {
                selection.push(QuestionSelection {
                    question_id: question.id.clone(),
                    option_ids: answer.option_ids,
                });
            }
            if let Some(entered) = entered {
                entered_values.insert(question.id.clone(), entered);
            }
            bot_authored.push(QuestionContext {
                question_id: question.id,
                prompt: question.prompt,
                option_labels,
            });
        }
        Ok(CardResponse {
            card,
            selection: Selection::Form(selection),
            entered_values,
            bot_authored: BotAuthored::Form(bot_authored),
        })
    }
}

impl Question {
    fn validate<'a>(&'a self, ids: &mut HashSet<&'a str>) -> Result<(), &'static str> {
        if self.prompt.trim().is_empty() || self.prompt.chars().count() > MAX_PROMPT {
            return Err("The question prompt must contain 1–1024 characters and cannot be blank.");
        }
        match self.kind {
            QuestionKind::Text if !self.options.is_empty() || self.other => {
                return Err("Text questions cannot offer options or Other.");
            }
            QuestionKind::Single | QuestionKind::Multiple
                if !(1..=MAX_OPTIONS).contains(&self.options.len()) =>
            {
                return Err("Choice questions require 1–10 options.");
            }
            _ => {}
        }
        for id in std::iter::once(&self.id).chain(self.options.iter().map(|option| &option.id)) {
            if id.is_empty()
                || id.len() > MAX_ID
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                || !ids.insert(id)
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

    fn resolve_answer(
        &self,
        answer: &QuestionAnswer,
    ) -> Result<(Vec<String>, Option<Value>), ValidationError> {
        let too_long = |message, field| {
            ValidationError::new(Problem::CardTextTooLong { limit: MAX_ANSWER }, message).at(field)
        };
        let entered = match self.kind {
            QuestionKind::Text => {
                if !answer.option_ids.is_empty() || answer.other.is_some() {
                    let field = if answer.option_ids.is_empty() {
                        "other"
                    } else {
                        "optionIds"
                    };
                    return Err(ValidationError::new(
                        Problem::QuestionTextRequired,
                        "A text question accepts text only.",
                    )
                    .at(field));
                }
                trimmed_answer(answer.text.as_deref())
                    .map_err(|message| too_long(message, "text"))?
                    .map(|text| json!({ "text": text }))
            }
            QuestionKind::Single | QuestionKind::Multiple => {
                if answer.text.is_some() {
                    return Err(ValidationError::new(
                        Problem::QuestionChoiceRequired,
                        "A choice question accepts options or an offered Other value.",
                    )
                    .at("text"));
                }
                if answer.other.is_some() && !self.other {
                    return Err(ValidationError::new(
                        Problem::QuestionOtherUnavailable,
                        "This question does not offer Other.",
                    )
                    .at("other"));
                }
                let other = trimmed_answer(answer.other.as_deref())
                    .map_err(|message| too_long(message, "other"))?;
                if answer.other.is_some() && other.is_none() {
                    return Err(ValidationError::new(
                        Problem::QuestionOtherBlank,
                        "An Other value cannot be blank.",
                    )
                    .at("other"));
                }
                if self.kind == QuestionKind::Single
                    && answer.option_ids.len() + usize::from(other.is_some()) > 1
                {
                    return Err(ValidationError::new(
                        Problem::QuestionSingleAnswerRequired,
                        "A single-choice question accepts at most one answer.",
                    ));
                }
                other.map(|other| json!({ "other": other }))
            }
        };
        if self.required && answer.option_ids.is_empty() && entered.is_none() {
            return Err(ValidationError::new(
                Problem::QuestionAnswerRequired {
                    prompt: self.prompt.clone(),
                },
                "The response is missing a required answer.",
            ));
        }
        let mut seen = HashSet::new();
        let labels = answer
            .option_ids
            .iter()
            .map(|id| {
                if !seen.insert(id) {
                    return Err(ValidationError::new(
                        Problem::QuestionOptionDuplicate,
                        "An option ID cannot be selected more than once.",
                    )
                    .at("optionIds"));
                }
                self.options
                    .iter()
                    .find(|option| option.id == *id)
                    .map(|option| option.label.clone())
                    .ok_or_else(|| {
                        ValidationError::new(
                            Problem::QuestionOptionUnavailable,
                            "Select an offered option for this question.",
                        )
                        .at("optionIds")
                    })
            })
            .collect::<Result<_, _>>()?;
        Ok((labels, entered))
    }
}

fn trimmed_answer(value: Option<&str>) -> Result<Option<&str>, &'static str> {
    if value.is_some_and(|value| value.chars().count() > MAX_ANSWER as usize) {
        return Err("Text and Other answers can contain at most 1024 characters.");
    }
    Ok(value.map(str::trim).filter(|value| !value.is_empty()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CardLink {
    #[cfg_attr(feature = "specta", specta(type = specta_typescript::Number))]
    pub(crate) message_id: i64,
    pub(crate) card_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SingleSelection {
    question_id: String,
    option_id: String,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct QuestionAnswer {
    question_id: String,
    #[serde(default)]
    option_ids: Vec<String>,
    text: Option<String>,
    other: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(untagged)]
pub enum Selection {
    Single(SingleSelection),
    Form(Vec<QuestionSelection>),
    Action(actions::ActionSelection),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct QuestionSelection {
    question_id: String,
    option_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct CardResponse {
    pub(crate) card: CardLink,
    pub selection: Selection,
    pub entered_values: BTreeMap<String, Value>,
    pub bot_authored: BotAuthored,
}

impl CardResponse {
    pub(crate) fn group_id(&self) -> Option<&str> {
        match &self.selection {
            Selection::Action(action) => Some(&action.group_id),
            Selection::Single(_) | Selection::Form(_) => None,
        }
    }

    pub(crate) fn item_key(&self) -> Option<&str> {
        match &self.selection {
            Selection::Action(action) => action.item_key.as_deref(),
            Selection::Single(_) | Selection::Form(_) => None,
        }
    }

    pub fn is_text_only(&self) -> bool {
        !self.entered_values.is_empty()
            && match &self.selection {
                Selection::Single(_) => false,
                Selection::Action(selection) => {
                    selection.item_key.is_none()
                        && matches!(&self.bot_authored, BotAuthored::Action(context) if context.prefilled_values.is_empty())
                        && self
                            .entered_values
                            .values()
                            .all(|value| value["text"].as_str().is_some())
                        && self.entered_values.values().any(|value| {
                            value["text"]
                                .as_str()
                                .is_some_and(|text| !text.trim().is_empty())
                        })
                }
                Selection::Form(answers) => {
                    answers.iter().all(|answer| answer.option_ids.is_empty())
                }
            }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum BotAuthored {
    Single {
        prompt: String,
        option_label: String,
    },
    Form(Vec<QuestionContext>),
    Action(Box<actions::ActionContext>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct QuestionContext {
    question_id: String,
    prompt: String,
    option_labels: Vec<String>,
}
