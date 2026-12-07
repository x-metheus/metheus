use std::borrow::Cow;

use metheus_protocol::{Problem, ProblemBody, ProblemKind};

/// A validation failure while resolving a Card Response against the stored card.
#[derive(Debug)]
#[must_use]
pub(crate) struct ValidationError(ProblemBody);

impl ValidationError {
    pub(crate) fn new(problem: Problem, message: impl Into<Cow<'static, str>>) -> Self {
        Self(ProblemBody::new(problem, message.into()))
    }

    pub(super) fn at(mut self, field: impl Into<String>) -> Self {
        self.0.field = Some(field.into());
        self
    }

    pub(super) fn into_message(self) -> Cow<'static, str> {
        self.0.message
    }

    pub(crate) fn is_invalid_definition(&self) -> bool {
        matches!(
            self.0.problem,
            ProblemKind::Daemon(Problem::CardDefinitionInvalid)
        )
    }

    pub(super) fn within(mut self, parent: &str) -> Self {
        self.0.field = Some(match self.0.field {
            Some(field) => format!("{parent}.{field}"),
            None => parent.to_owned(),
        });
        self
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0.message)
    }
}

impl std::error::Error for ValidationError {}

impl From<ValidationError> for ProblemBody {
    fn from(error: ValidationError) -> Self {
        error.0
    }
}
