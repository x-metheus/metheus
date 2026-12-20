//! Manual approval policy and client metadata for credential use.

use anyhow::Result;
use metheus_protocol::{Problem, ProblemBody};
use reqwest::Method;
use url::{Position, Url};
use uuid::Uuid;

use super::{ApprovalDisplay, Check, CredentialDetail, Event, OutcomeUnknown, Status, Target, ask};
use crate::activity_problems::problem;
use crate::host_tools::SHELL;
use crate::store::Store;

pub const HTTP_REQUEST: &str = "http_request";

#[tokio::test]
async fn shell_and_http_credentials_block_only_the_direct_caller() {
    use super::Decision;
    use crate::store::events::{RootBlockerKind, RootWaitOwner};
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let bot = store.create_bot("Release Bot".into()).await.unwrap().id;
    let owner = RootWaitOwner {
        bot_id: bot,
        turn_id: Uuid::new_v4(),
        call_id: Uuid::new_v4(),
    };
    let mut changes = store.watch_root_waits(bot).unwrap();
    let shell = || {
        CredentialApproval::shell(
            Uuid::new_v4(),
            (
                "read releases".into(),
                ApprovalDisplay::HostShell { timeout_secs: 600 },
            ),
            false,
        )
    };
    let http = HttpUse {
        card_response: false,
        unattended: false,
        credential_requires_approval: true,
        outcome_unknown: false,
    }
    .approval(&Method::GET, &Url::parse("https://example.com").unwrap())
    .unwrap()
    .unwrap();
    let ask = |approval: CredentialApproval| {
        approval.ask(
            &store,
            bot,
            vec!["Release API".into()],
            vec!["token".into()],
            Check::bot_exists(bot),
        )
    };
    let mut events = store.watch_events();
    let background = ask(shell());
    tokio::pin!(background);
    tokio::select! {
        _ = &mut background => panic!("approval ended before a decision"),
        result = events.changed() => result.unwrap(),
    }
    assert!(!changes.has_changed().unwrap());
    for approval in [shell(), http] {
        let call = store.root_tool_call(RootWaitOwner {
            call_id: Uuid::new_v4(),
            ..owner
        });
        let wait = call.scope(ask(approval));
        tokio::pin!(wait);
        tokio::select! {
            _ = &mut wait => panic!("approval ended before a decision"),
            result = changes.changed() => result.unwrap(),
        }
        let waits = store.root_waits(bot);
        assert_eq!(waits.len(), 1);
        let request = waits.values().next().unwrap();
        assert_eq!(request.kind, RootBlockerKind::Approval);
        assert!(
            store
                .resolve_approval(bot, request.request_id, Decision::Deny, None)
                .await
                .unwrap()
        );
        assert!(!wait.await.unwrap());
        assert!(changes.has_changed().unwrap());
        changes.borrow_and_update();
        assert!(store.root_waits(bot).is_empty());
    }
}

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
        display: ApprovalDisplay,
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
    pub fn shell(
        host: Uuid,
        (description, display): (String, ApprovalDisplay),
        outcome_unknown: bool,
    ) -> Self {
        Self {
            operation: Operation::Shell {
                host,
                description,
                display,
            },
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
        let (tool, target, operation, display, detail) = match self.operation {
            Operation::Http {
                origin,
                host,
                method,
            } => (
                HTTP_REQUEST,
                Target::Label(origin),
                method.clone(),
                None,
                CredentialDetail {
                    credential_labels,
                    field_names,
                    method: Some(method),
                    target_host: Some(host),
                    plaintext_command_access: false,
                },
            ),
            Operation::Shell {
                host,
                description,
                display,
            } => (
                SHELL,
                Target::bot_computer(host),
                description,
                Some(display),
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
            display,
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
