use std::{borrow::Cow, fmt};

use metheus_credential_redaction::Scrubber;
use metheus_protocol::{ProblemBody, ShellProblem};
use serde::Serialize;
use specta::Type;

/// The stable code for the frozen protocol-mismatch response.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub(super) enum ProtocolMismatchCode {
    ProtocolVersionMismatch,
}

/// A command failure or the frozen protocol-mismatch response.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(untagged)]
pub(super) enum ShellError {
    Problem(ProblemBody),
    #[serde(rename_all = "camelCase")]
    ProtocolMismatch {
        code: ProtocolMismatchCode,
        protocol_version: u32,
        base_url: String,
    },
}

impl ShellError {
    pub(super) fn protocol_mismatch(protocol_version: u32, base_url: String) -> Self {
        Self::ProtocolMismatch {
            code: ProtocolMismatchCode::ProtocolVersionMismatch,
            protocol_version,
            base_url,
        }
    }

    pub(super) fn new(code: ShellProblem, message: &'static str) -> Self {
        Self::Problem(ProblemBody::shell(code, Cow::Borrowed(message)))
    }

    pub(super) fn field(mut self, field: &str) -> Self {
        if let Self::Problem(body) = &mut self {
            body.field = Some(field.to_owned());
        }
        self
    }

    pub(super) fn detail(self, detail: impl fmt::Display) -> Self {
        self.redacted_detail(detail, &Scrubber::default())
    }

    pub(super) fn redacted_detail(
        mut self,
        detail: impl fmt::Display,
        scrubber: &Scrubber,
    ) -> Self {
        const MAX_OUTPUT_CHARS: usize = 2048;
        if let Self::Problem(body) = &mut self {
            let detail = scrubber.redact(&detail.to_string());
            let output: String = detail.chars().take(MAX_OUTPUT_CHARS).collect();
            body.output = (!output.is_empty()).then_some(output);
        }
        self
    }

    pub(super) fn pairing_save(self) -> Self {
        let mut body = ProblemBody::shell(
            ShellProblem::ShellPairingSaveFailed,
            Cow::Borrowed("The pairing code was used but the connection could not be saved"),
        );
        if let Self::Problem(cause) = self {
            body.output = cause.output;
        }
        Self::Problem(body)
    }
}

impl fmt::Display for ShellError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Problem(body) => formatter.write_str(&body.message),
            Self::ProtocolMismatch { .. } => {
                formatter.write_str("Metheus and the Agent Daemon use different protocol versions")
            }
        }
    }
}
