use std::borrow::Cow;

use metheus_protocol::{Problem, ProblemBody};

/// A validation failure while resolving a Card Response against the stored card.
#[derive(Debug)]
pub(crate) struct ResponseError(ProblemBody);

impl ResponseError {
    pub(crate) fn new(problem: Problem, message: impl Into<Cow<'static, str>>) -> Self {
        Self(ProblemBody::new(problem, message.into()))
    }

    pub(crate) fn at(mut self, field: impl Into<String>) -> Self {
        self.0.field = Some(field.into());
        self
    }

    pub(super) fn into_message(self) -> Cow<'static, str> {
        self.0.message
    }

    pub(super) fn is_invalid_definition(&self) -> bool {
        self.0.problem == Problem::CardDefinitionInvalid
    }

    pub(super) fn within(mut self, parent: &str) -> Self {
        self.0.field = Some(match self.0.field {
            Some(field) => format!("{parent}.{field}"),
            None => parent.to_owned(),
        });
        self
    }
}

impl std::fmt::Display for ResponseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0.message)
    }
}

impl std::error::Error for ResponseError {}

impl From<ResponseError> for ProblemBody {
    fn from(error: ResponseError) -> Self {
        error.0
    }
}
