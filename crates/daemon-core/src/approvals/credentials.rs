//! Manual approval policy and client metadata for credential use.

use anyhow::Result;
use metheus_protocol::{Problem, ProblemBody};
use reqwest::Method;
use url::{Position, Url};
use uuid::Uuid;

use super::{Check, CredentialDetail, Event, OutcomeUnknown, Status, Target, ask};
use crate::activity_problems::problem;
use crate::host_tools::SHELL;
use crate::store::Store;

pub const HTTP_REQUEST: &str = "http_request";

/// Facts about the operation before any credential substitution.
pub struct HttpUse {
    pub card_response: bool,
    pub unattended: bool,
    pub credential_requires_approval: bool,
    pub outcome_unknown: bool,
}

#[derive(Debug)]
pub struct Unattended;

/// Only display metadata survives the decision to ask. No headers, query, body or handles.
pub struct CredentialApproval {
    operation: Operation,
    reason: ProblemBody,
    outcome_unknown: bool,
}

enum Operation {
    Http {
        origin: String,
        host: String,
        method: String,
    },
    Shell {
        host: Uuid,
        description: String,
    },
}

impl HttpUse {
    /// An unattended Run cannot ask for credential consent. A repeat alone retains
    /// its separate recovery confirmation requirement.
    pub fn approval(
        self,
        method: &Method,
        destination: &Url,
    ) -> Result<Option<CredentialApproval>, Unattended> {
        if self.unattended && (self.card_response || self.credential_requires_approval) {
            return Err(Unattended);
        }
        let reason = if self.card_response {
            problem(
                Problem::ApprovalCardCredentialRequired,
                "Credential use requested from a Card Response requires separate approval.",
            )
        } else if self.credential_requires_approval {
            problem(
                Problem::ApprovalCredentialRequired,
                "A Vault Credential requires approval for this request.",
            )
        } else if self.outcome_unknown {
            problem(
                Problem::ApprovalOutcomeUnknown,
                "Fresh approval is required to repeat this operation.",
            )
        } else {
            return Ok(None);
        };
        Ok(Some(CredentialApproval {
            operation: Operation::Http {
                origin: destination.origin().ascii_serialization(),
                host: destination[Position::BeforeHost..Position::AfterPort].to_owned(),
                method: method.to_string(),
            },
            reason,
            outcome_unknown: self.outcome_unknown,
        }))
    }
}

impl CredentialApproval {
    pub fn shell(host: Uuid, description: String, outcome_unknown: bool) -> Self {
        Self {
            operation: Operation::Shell { host, description },
            reason: problem(
                Problem::ApprovalPlaintextCredentialAccess,
                "This command can read the attached plaintext. It can copy the secret or return it to the Bot beyond the file's lifetime.",
            ),
            outcome_unknown,
        }
    }

    pub async fn ask(
        self,
        store: &Store,
        bot: Uuid,
        credential_labels: Vec<String>,
        field_names: Vec<String>,
        check: Check,
    ) -> Result<bool> {
        let (tool, target, operation, detail) = match self.operation {
            Operation::Http {
                origin,
                host,
                method,
            } => (
                HTTP_REQUEST,
                Target::Label(origin),
                method.clone(),
                CredentialDetail {
                    credential_labels,
                    field_names,
                    method: Some(method),
                    target_host: Some(host),
                    plaintext_command_access: false,
                },
            ),
            Operation::Shell { host, description } => (
                SHELL,
                Target::daemon_host(host),
                description,
                CredentialDetail {
                    credential_labels,
                    field_names,
                    method: None,
                    target_host: None,
                    plaintext_command_access: true,
                },
            ),
        };
        let event = Event {
            display: None,
            id: Uuid::new_v4(),
            bot,
            bot_name: store.approval_bot_name(bot).await?,
            target,
            tool: tool.into(),
            credential_detail: Some(detail),
            operation,
            status: Status::Pending,
            reason: self.reason.into(),
            resolution: None,
            outcome_unknown: self.outcome_unknown.then_some(OutcomeUnknown),
        };
        ask(store, event, None, check).await
    }
}
