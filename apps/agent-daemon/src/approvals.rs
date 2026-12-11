//! Bot approval for authenticated Daemon operations.

use std::sync::Arc;

use anyhow::Result;
use metheus_protocol::{Problem, ProblemBody};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::activity_problems;
use crate::cards::CardResponse;
use crate::store::Store;
use crate::store::work::UserMessageSource;
use crate::tool_names::WORKSPACE_READ;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "BotPermissionMode", rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    AutomaticReview,
    RunAll,
}

#[derive(Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(
    rename = "BotPermissionSettings",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub(crate) struct Settings {
    pub(crate) mode: Mode,
    pub(crate) always_ask: Vec<String>,
    pub(crate) allow_without_asking: Vec<String>,
}

impl Settings {
    pub(crate) fn permits_precheck_read(&self) -> bool {
        self.mode == Mode::RunAll
            || (self.always_ask.is_empty() && self.allow_without_asking.is_empty())
    }

    pub(crate) fn new(
        mode: Mode,
        always_ask: Vec<String>,
        allow_without_asking: Vec<String>,
    ) -> Self {
        Self {
            mode,
            always_ask,
            allow_without_asking,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "ApprovalStatus", rename_all = "snake_case")]
pub(crate) enum Status {
    Pending,
    Allowed,
    Denied,
    Stale,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Approve,
    Deny,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "BotApproval", rename_all = "camelCase")]
pub(crate) struct Event {
    pub(crate) id: Uuid,
    pub(crate) bot: Uuid,
    pub(crate) bot_name: String,
    pub(crate) target: Target,
    pub(crate) tool: String,
    pub(crate) operation: String,
    pub(crate) status: Status,
    pub(crate) reason: Reason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resolution: Option<ProblemBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) credential_detail: Option<CredentialDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) outcome_unknown: Option<OutcomeUnknown>,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(untagged, rename = "ApprovalTarget")]
pub(crate) enum Target {
    Host(HostTarget),
    Label(String),
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case", rename = "ApprovalHostTarget")]
pub(crate) enum HostTarget {
    DaemonHost { id: Uuid },
}

impl Target {
    pub(crate) const fn daemon_host(id: Uuid) -> Self {
        Self::Host(HostTarget::DaemonHost { id })
    }
}

impl From<String> for Target {
    fn from(label: String) -> Self {
        Self::Label(label)
    }
}

impl From<&str> for Target {
    fn from(label: &str) -> Self {
        Self::Label(label.to_owned())
    }
}

/// Presence is the warning. On the wire it has always been represented by `true`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(try_from = "bool", into = "bool")]
pub(crate) struct OutcomeUnknown;

impl TryFrom<bool> for OutcomeUnknown {
    type Error = &'static str;

    fn try_from(value: bool) -> Result<Self, Self::Error> {
        value
            .then_some(Self)
            .ok_or("an outcome warning must be true")
    }
}

impl From<OutcomeUnknown> for bool {
    fn from(_: OutcomeUnknown) -> Self {
        true
    }
}

#[cfg(test)]
impl specta::Type for OutcomeUnknown {
    fn definition(_: &mut specta::Types) -> specta::datatype::DataType {
        specta::datatype::DataType::Reference(specta_typescript::define("true"))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(untagged)]
pub(crate) enum Reason {
    Coded(ProblemBody),
    Legacy(String),
}

impl From<ProblemBody> for Reason {
    fn from(body: ProblemBody) -> Self {
        Self::Coded(body)
    }
}

/// Metadata shown before a tool can use a credential.
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub(crate) struct CredentialDetail {
    pub(crate) credential_labels: Vec<String>,
    pub(crate) field_names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) target_host: Option<String>,
    pub(crate) plaintext_command_access: bool,
}

pub(crate) const EVENT: &str = "approval";

/// Authored material available to automatic review and MCP account selection.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Source {
    User(UserMessageSource),
    Duties(UserMessageSource),
}

impl Source {
    pub(crate) fn message(self) -> UserMessageSource {
        match self {
            Self::User(source) | Self::Duties(source) => source,
        }
    }
}

pub(crate) enum ReviewRequest {
    Text(String),
    Card(CardResponse),
}

pub(crate) struct Proposal {
    pub(crate) bot: Uuid,
    pub(crate) source: Option<Source>,
    pub(crate) target: Target,
    pub(crate) tool: String,
    pub(crate) operation: String,
    pub(crate) arguments: ReviewArguments,
}

pub(crate) enum ReviewArguments {
    Mcp {
        arguments: Value,
        description: Option<String>,
    },
    PublicWeb(Value),
    DaemonHost(Value),
}

/// Database checks inspect committed state. Filesystem checks run before locking it.
#[derive(Clone)]
pub(crate) struct Check {
    pub(crate) database: DatabaseCheck,
    filesystem: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

type DatabaseCheck = Arc<dyn Fn(&rusqlite::Connection) -> Result<bool> + Send + Sync>;

impl Check {
    pub(crate) fn database(
        check: impl Fn(&rusqlite::Connection) -> Result<bool> + Send + Sync + 'static,
    ) -> Self {
        Self {
            database: Arc::new(check),
            filesystem: None,
        }
    }

    /// Current while the Bot that requested the operation still exists.
    pub(crate) fn bot_exists(bot: Uuid) -> Self {
        Self::database(move |db| Ok(crate::store::bot_exists(db, bot)?))
    }

    pub(crate) fn with_filesystem(
        mut self,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.filesystem = Some(Arc::new(check));
        self
    }

    pub(crate) async fn filesystem_is_current(&self) -> Result<bool> {
        match &self.filesystem {
            Some(check) => {
                let check = check.clone();
                Ok(tokio::task::spawn_blocking(move || check()).await?)
            }
            None => Ok(true),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Authorization {
    Automatic(i64),
    Once(i64),
}

impl Authorization {
    pub(crate) fn revision(self) -> i64 {
        match self {
            Self::Automatic(revision) | Self::Once(revision) => revision,
        }
    }
}

pub(crate) enum ReviewDecision {
    Automatic(ProblemBody),
    Manual(ProblemBody),
}

pub(crate) fn run_all_decision(settings: &Settings, proposal: &Proposal) -> Option<ReviewDecision> {
    (settings.mode == Mode::RunAll && matches!(&proposal.arguments, ReviewArguments::DaemonHost(_)))
        .then(|| {
            ReviewDecision::Automatic(activity_problems::problem(
                Problem::ApprovalRunAll,
                "Bot permissions are set to Run all.",
            ))
        })
}

pub(crate) fn rule_decision(proposal: &Proposal, matches: Matches) -> ReviewDecision {
    let verified_read = matches!(&proposal.arguments, ReviewArguments::PublicWeb(_))
        || (matches!(&proposal.arguments, ReviewArguments::DaemonHost(_))
            && proposal.tool == WORKSPACE_READ);
    match matches {
        Matches {
            always_ask: RuleMatch::Match,
            allow_without_asking: RuleMatch::Match,
            ..
        } => ReviewDecision::Manual(activity_problems::problem(
            Problem::ApprovalRulesConflict,
            "Both kinds of Bot Approval Rule match.",
        )),
        Matches {
            always_ask: RuleMatch::Uncertain,
            ..
        }
        | Matches {
            allow_without_asking: RuleMatch::Uncertain,
            ..
        } => ReviewDecision::Manual(activity_problems::problem(
            Problem::ApprovalRulesUncertain,
            "The reviewer was uncertain which rules apply.",
        )),
        Matches {
            always_ask: RuleMatch::Match,
            ..
        } => ReviewDecision::Manual(activity_problems::problem(
            Problem::ApprovalAlwaysAsk,
            "An Always ask rule matches.",
        )),
        Matches {
            allow_without_asking: RuleMatch::Match,
            ..
        } => ReviewDecision::Automatic(activity_problems::problem(
            Problem::ApprovalAllowWithoutAsking,
            "An Allow without asking rule matches.",
        )),
        Matches {
            request_authorization: Some(RequestAuthorization::Authorized),
            ..
        } => ReviewDecision::Automatic(activity_problems::problem(
            Problem::ApprovalRequestAuthorized,
            "The current request authorizes this operation.",
        )),
        Matches {
            request_authorization: Some(RequestAuthorization::OutOfScope),
            ..
        } => ReviewDecision::Manual(activity_problems::problem(
            Problem::ApprovalRequestOutOfScope,
            "This operation goes beyond the current request.",
        )),
        Matches {
            request_authorization: Some(RequestAuthorization::Uncertain),
            ..
        } => ReviewDecision::Manual(activity_problems::problem(
            Problem::ApprovalRequestUnverified,
            "The reviewer could not verify that the current request authorizes this operation.",
        )),
        _ if verified_read => ReviewDecision::Automatic(activity_problems::problem(
            Problem::ApprovalReadWithoutMatchingRule,
            "The reviewer found no matching rule for this read.",
        )),
        _ => ReviewDecision::Manual(activity_problems::problem(
            Problem::ApprovalOperationWithoutMatchingRule,
            "The reviewer found no matching rule for this operation.",
        )),
    }
}

pub(crate) async fn settle_review(
    store: &Store,
    proposal: Proposal,
    check: Check,
    revision: i64,
    bot_name: String,
    decision: ReviewDecision,
) -> Result<Option<Authorization>> {
    let (status, reason) = match decision {
        ReviewDecision::Automatic(reason) => (Status::Allowed, reason),
        ReviewDecision::Manual(reason) => (Status::Pending, reason),
    };
    let event = Event {
        id: Uuid::new_v4(),
        bot: proposal.bot,
        bot_name,
        target: proposal.target,
        tool: proposal.tool,
        operation: proposal.operation,
        status,
        reason: reason.into(),
        resolution: None,
        credential_detail: None,
        outcome_unknown: None,
    };
    if matches!(status, Status::Pending) {
        Ok(ask(store, event, Some(revision), check)
            .await?
            .then_some(Authorization::Once(revision)))
    } else {
        Ok(store
            .record_automatic_approval(event, revision, check)
            .await?
            .then_some(Authorization::Automatic(revision)))
    }
}

/// Ask the user to authorize a potentially duplicated effect without consulting Bot rules.
pub(crate) async fn authorize_repeat(
    store: &Store,
    proposal: Proposal,
    check: Check,
) -> Result<Option<Authorization>> {
    let (revision, _, bot_name, _, _) = store.approval_context(proposal.bot, None).await?;
    let event = Event {
        id: Uuid::new_v4(),
        bot: proposal.bot,
        bot_name,
        target: proposal.target,
        tool: proposal.tool,
        operation: proposal.operation,
        status: Status::Pending,
        reason: activity_problems::problem(
            Problem::ApprovalOutcomeUnknown,
            "Fresh approval is required to repeat this operation.",
        )
        .into(),
        resolution: None,
        credential_detail: None,
        outcome_unknown: Some(OutcomeUnknown),
    };
    Ok(ask(store, event, Some(revision), check)
        .await?
        .then_some(Authorization::Once(revision)))
}

pub(crate) async fn ask(
    store: &Store,
    event: Event,
    revision: Option<i64>,
    check: Check,
) -> Result<bool> {
    let (send, receive) = oneshot::channel();
    let mut pending = Pending {
        id: Some(event.id),
        receive,
        store,
        runtime: Handle::current(),
    };
    if !store
        .record_pending_approval(event, revision, check.clone(), send)
        .await?
    {
        pending.id = None;
        return Ok(false);
    }
    let approved = matches!((&mut pending.receive).await, Ok(Decision::Approve));
    pending.id = None;
    Ok(approved && store.approval_is_current(revision, check).await?)
}

struct Pending<'a> {
    id: Option<Uuid>,
    receive: oneshot::Receiver<Decision>,
    store: &'a Store,
    runtime: Handle,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.receive.close();
        let Some(id) = self.id else { return };
        let store = self.store.clone();
        self.runtime.spawn(async move {
            if let Err(error) = store.cancel_approval(id).await {
                tracing::warn!(%error, "Could not record stale Bot approval");
            }
        });
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleMatch {
    Match,
    NoMatch,
    Uncertain,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RequestAuthorization {
    Authorized,
    OutOfScope,
    Uncertain,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Matches {
    pub(crate) always_ask: RuleMatch,
    pub(crate) allow_without_asking: RuleMatch,
    pub(crate) request_authorization: Option<RequestAuthorization>,
}
