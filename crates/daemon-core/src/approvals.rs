//! Bot approval for authenticated Daemon operations.

pub mod credentials;

use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Utc};
use metheus_protocol::{Problem, ProblemBody};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::activity_problems;
use crate::cards::{AuthorizationContext, AuthorizedOperation, CardResponse};
use crate::execution_target::PlaceKind;
use crate::store::Store;
use crate::store::autonomous_tasks::DutyRevisionId;
use crate::store::work::UserMessageSource;
use metheus_protocol::operation::Operation;

const APPROVAL_SETTINGS_VERSION: u8 = 1;

fn deserialize_approval_settings_version<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let version = u8::deserialize(deserializer)?;
    (version == APPROVAL_SETTINGS_VERSION)
        .then_some(version)
        .ok_or_else(|| serde::de::Error::custom("unsupported Bot Approval settings version"))
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    rename = "BotPermissionSettings",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub struct Settings {
    #[serde(deserialize_with = "deserialize_approval_settings_version")]
    #[cfg_attr(feature = "specta", specta(type = u8))]
    pub version: u8,
    pub rules: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: APPROVAL_SETTINGS_VERSION,
            rules: Vec::new(),
        }
    }
}

impl Settings {
    pub fn new(rules: Vec<String>) -> Self {
        Self {
            version: APPROVAL_SETTINGS_VERSION,
            rules,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "ApprovalStatus", rename_all = "snake_case")]
pub enum Status {
    Pending,
    Allowed,
    Denied,
    Stale,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    Deny,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "BotApproval", rename_all = "camelCase")]
pub struct Event {
    pub id: Uuid,
    pub bot: Uuid,
    pub bot_name: String,
    pub target: Target,
    pub tool: String,
    pub operation: String,
    /// Localizable details for current clients. Older clients still consume
    /// the original operation and target strings.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "stored_display"
    )]
    #[cfg_attr(feature = "specta", specta(type = Option<ApprovalDisplay>))]
    pub display: Option<ApprovalDisplay>,
    pub status: Status,
    pub reason: Reason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<ProblemBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_detail: Option<CredentialDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_unknown: Option<OutcomeUnknown>,
}

// Timeline rows can outlive their tools. Unknown display hints fall back to the
// persisted operation and target so an upgrade can still open the Conversation.
fn stored_display<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ApprovalDisplay>, D::Error> {
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

/// Only arguments already disclosed by the approval may appear here.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalDisplay {
    HostShell {
        #[serde(rename = "timeoutSecs")]
        timeout_secs: u32,
    },
    // Display-only readers for persisted approvals. These tools are retired.
    Read {
        path: String,
    },
    Attach {
        path: String,
    },
    Write {
        path: String,
        bytes: u32,
    },
    Edit {
        path: String,
    },
    Shell {
        cwd: String,
        command: String,
    },
    Install {
        cwd: String,
        command: String,
    },
    Serve {
        cwd: String,
        port: u16,
        command: String,
    },
    Wsgi {
        cwd: String,
        port: u16,
        command: String,
    },
    Unserve {
        port: u16,
        command: String,
    },
    WorkspaceAttach {
        paths: Vec<String>,
    },
    WorkspaceSnapshot {
        path: String,
    },
    WorkspaceLink {
        path: String,
    },
    WebSnapshot {
        url: String,
    },
    LibraryTranscription {
        plan: Box<metheus_protocol::library::TranscriptionPlan>,
    },
    Transfer {
        sources: Vec<TransferLocation>,
        destination: TransferLocation,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransferLocation {
    Computer,
    Workspace,
    Device { name: String },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(untagged, rename = "ApprovalTarget")]
pub enum Target {
    Execution(ExecutionTarget),
    Label(String),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename = "ApprovalExecutionTarget"
)]
pub enum ExecutionTarget {
    BotComputer { id: Uuid },
    Device { name: String },
}

impl Target {
    pub const fn bot_computer(id: Uuid) -> Self {
        Self::Execution(ExecutionTarget::BotComputer { id })
    }

    pub fn device(name: String) -> Self {
        Self::Execution(ExecutionTarget::Device { name })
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
pub struct OutcomeUnknown;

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

#[cfg(feature = "specta")]
impl specta::Type for OutcomeUnknown {
    fn definition(_: &mut specta::Types) -> specta::datatype::DataType {
        specta::datatype::DataType::Reference(specta_typescript::define("true"))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(untagged)]
pub enum Reason {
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
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct CredentialDetail {
    pub credential_labels: Vec<String>,
    pub field_names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_host: Option<String>,
    pub plaintext_command_access: bool,
}

pub const EVENT: &str = "approval";

/// Authored material available to automatic review and MCP account selection.
#[derive(Clone, Copy, Debug)]
pub enum Source {
    User(UserMessageSource),
    Duties { bot: Uuid, revision: DutyRevisionId },
}

impl Source {
    pub(crate) fn bot(self) -> Uuid {
        match self {
            Self::User(source) => source.bot,
            Self::Duties { bot, .. } => bot,
        }
    }
}

/// One durable user message. Only the device name and pairing state go to the reviewer.
pub struct ReviewMessage {
    pub message_id: i64,
    pub text: String,
    pub device: Option<Uuid>,
}

pub enum ReviewRequest {
    Chat {
        original: Vec<ReviewMessage>,
        subsequent: Vec<ReviewMessage>,
    },
    Text(String),
    Card {
        response: CardResponse,
        authorization: Box<AuthorizationContext>,
    },
}

impl ReviewRequest {
    pub fn needs_conflict_check(&self) -> bool {
        matches!(self, Self::Chat { original, subsequent } if original.len() > 1 || !subsequent.is_empty())
    }

    fn generation(&self) -> Option<i64> {
        let Self::Chat {
            original,
            subsequent,
        } = self
        else {
            return None;
        };
        subsequent
            .last()
            .or_else(|| original.last())
            .map(|message| message.message_id)
    }

    pub fn contains_authored_text(&self, text: &str) -> bool {
        match self {
            Self::Chat { original, .. } => {
                original.iter().any(|message| message.text.contains(text))
            }
            Self::Text(request) => request.contains(text),
            Self::Card { .. } => false,
        }
    }
}

pub struct Proposal {
    pub bot: Uuid,
    pub source: Option<Source>,
    pub target: Target,
    pub tool: String,
    pub operation: String,
    pub display: Option<ApprovalDisplay>,
    pub arguments: ReviewArguments,
}

#[derive(Debug)]
pub struct AuthorizationScopeError {
    reason: &'static str,
}

impl AuthorizationScopeError {
    pub fn new(reason: &'static str) -> Self {
        Self { reason }
    }

    pub fn message(&self) -> &'static str {
        self.reason
    }

    pub fn problem(&self) -> ProblemBody {
        activity_problems::problem(Problem::NeedsUserIntent, self.reason)
    }
}

impl std::fmt::Display for AuthorizationScopeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.reason)
    }
}

impl std::error::Error for AuthorizationScopeError {}

pub enum ReviewArguments {
    Mcp {
        arguments: Value,
        description: Option<String>,
    },
    PublicWeb(Value),
    WebSnapshot {
        url: String,
    },
    BotComputer(crate::bot_computer::approval::Review),
    WorkspaceAttach,
    WorkspaceLink,
    WorkspaceSnapshot {
        path: String,
    },
    WorkspaceEdit(crate::host_tools::WorkspaceEdit),
    WorkspaceWrite(crate::host_tools::WorkspaceWrite),
    WorkspaceShell(crate::host_tools::WorkspaceShell),
    WorkspaceRead(metheus_protocol::operation::ReadArgs),
    Device(Operation),
}

impl ReviewArguments {
    /// The place whose file or command permissions apply to this review.
    pub fn execution_place(&self) -> Option<PlaceKind> {
        match self {
            Self::WorkspaceRead(_)
            | Self::WorkspaceSnapshot { .. }
            | Self::WorkspaceEdit(_)
            | Self::WorkspaceWrite(_)
            | Self::WorkspaceShell(_) => Some(PlaceKind::BotComputer),
            Self::Device(_) => Some(PlaceKind::Device),
            _ => None,
        }
    }
}

fn proposal_operations(proposal: &Proposal) -> Vec<String> {
    let mut operations = vec![proposal.tool.clone(), proposal.operation.clone()];
    if matches!(proposal.arguments, ReviewArguments::Mcp { .. }) {
        operations.push(format!("mcp:{}", proposal.tool));
    }
    match &proposal.arguments {
        ReviewArguments::WorkspaceRead(_) | ReviewArguments::Device(Operation::Read(_)) => {
            operations.push("read".into())
        }
        ReviewArguments::WorkspaceEdit(_) | ReviewArguments::Device(Operation::Edit(_)) => {
            operations.push("edit".into())
        }
        ReviewArguments::WorkspaceWrite(_) | ReviewArguments::Device(Operation::Write(_)) => {
            operations.push("write".into())
        }
        ReviewArguments::WorkspaceShell(_) | ReviewArguments::Device(Operation::Shell(_)) => {
            operations.push("shell".into())
        }
        _ => {}
    }
    operations
}

fn proposal_resources(proposal: &Proposal) -> Vec<String> {
    match &proposal.arguments {
        ReviewArguments::WorkspaceRead(args) => vec![args.path.clone()],
        ReviewArguments::WorkspaceEdit(edit) => {
            vec![edit.args().path.to_string_lossy().into_owned()]
        }
        ReviewArguments::WorkspaceWrite(write) => {
            vec![write.args().path.to_string_lossy().into_owned()]
        }
        ReviewArguments::WorkspaceShell(shell) => shell
            .args()
            .cwd
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned())
            .into_iter()
            .collect(),
        ReviewArguments::Device(operation) => match operation {
            Operation::Read(args) => vec![args.path.clone()],
            Operation::Edit(args) => vec![args.path.clone()],
            Operation::Write(args) => vec![args.path.clone()],
            Operation::Shell(args) => args.cwd.clone().into_iter().collect(),
        },
        ReviewArguments::WebSnapshot { url } => vec![url.clone()],
        ReviewArguments::Mcp { arguments, .. } => {
            let mut resources = Vec::new();
            collect_named_resources(arguments, &mut resources);
            resources
        }
        _ => Vec::new(),
    }
}

fn collect_named_resources(value: &Value, resources: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                if matches!(name.as_str(), "path" | "resource" | "uri")
                    && let Some(value) = value.as_str()
                {
                    resources.push(value.to_owned());
                }
                collect_named_resources(value, resources);
            }
        }
        Value::Array(values) => values
            .iter()
            .for_each(|value| collect_named_resources(value, resources)),
        _ => {}
    }
}

pub fn card_authorization_operation(proposal: &Proposal) -> AuthorizedOperation {
    AuthorizedOperation {
        operation: proposal_operations(proposal)
            .into_iter()
            .next()
            .unwrap_or_else(|| proposal.tool.clone()),
        resource: proposal_resources(proposal).into_iter().next(),
    }
}

fn target_name(target: &Target) -> String {
    match target {
        Target::Execution(ExecutionTarget::BotComputer { .. }) => "bot_computer".into(),
        Target::Execution(ExecutionTarget::Device { name }) => format!("device:{name}"),
        Target::Label(label) => label.clone(),
    }
}

fn resource_is_allowed(resource: &str, allowed: &str) -> bool {
    resource == allowed
        || resource
            .strip_prefix(allowed)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

/// Validate a Card authorization context before any approval model or execution.
pub fn validate_card_authorization(
    context: &AuthorizationContext,
    response: &CardResponse,
    proposal: &Proposal,
    current_revision: i64,
) -> Result<(), AuthorizationScopeError> {
    if context.version != crate::cards::AUTHORIZATION_CONTEXT_VERSION
        || context.bot != proposal.bot
        || context.source.card_id != response.card.card_id
        || context.source.source_message_id != response.card.message_id
    {
        return Err(AuthorizationScopeError::new(
            "The Card authorization source is no longer valid. Ask the user for a new intent.",
        ));
    }
    if context.revoked_at.is_some() {
        return Err(AuthorizationScopeError::new(
            "The Card authorization was revoked. Ask the user for a new intent.",
        ));
    }
    if context.authorization_revision != current_revision {
        return Err(AuthorizationScopeError::new(
            "The Card authorization revision changed. Ask the user for a new intent.",
        ));
    }
    if context
        .expires_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .is_some_and(|expires_at| expires_at.with_timezone(&Utc) <= Utc::now())
    {
        return Err(AuthorizationScopeError::new(
            "The Card authorization expired. Ask the user for a new intent.",
        ));
    }
    if context.target != target_name(&proposal.target) {
        return Err(AuthorizationScopeError::new(
            "The operation target is outside the Card authorization scope. Ask the user for a new intent.",
        ));
    }
    let operations = proposal_operations(proposal);
    if !context
        .allowed_operations
        .iter()
        .any(|allowed| operations.iter().any(|operation| operation == allowed))
    {
        return Err(AuthorizationScopeError::new(
            "The operation is outside the Card authorization scope. Ask the user for a new intent.",
        ));
    }
    let resources = proposal_resources(proposal);
    if resources.iter().any(|resource| {
        !context
            .allowed_resources
            .iter()
            .any(|allowed| resource_is_allowed(resource, allowed))
    }) {
        return Err(AuthorizationScopeError::new(
            "The resource is outside the Card authorization scope. Ask the user for a new intent.",
        ));
    }
    Ok(())
}

/// Database checks inspect committed state. Filesystem checks run before locking it.
#[derive(Clone)]
pub struct Check {
    pub(crate) database: DatabaseCheck,
    filesystem: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

type DatabaseCheck = Arc<dyn Fn(&rusqlite::Connection) -> Result<bool> + Send + Sync>;

impl Check {
    pub fn database(
        check: impl Fn(&rusqlite::Connection) -> Result<bool> + Send + Sync + 'static,
    ) -> Self {
        Self {
            database: Arc::new(check),
            filesystem: None,
        }
    }

    /// Current while the Bot that requested the operation still exists.
    pub fn bot_exists(bot: Uuid) -> Self {
        Self::database(move |db| Ok(crate::store::bot_exists(db, bot)?))
    }

    /// Recheck every pairing involved in the operation or transfer at approval time.
    pub fn paired_devices(bot: Uuid, devices: Vec<Uuid>) -> Self {
        Self::database(move |db| {
            if !crate::store::bot_exists(db, bot)? {
                return Ok(false);
            }
            for device in &devices {
                let paired: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM paired_devices WHERE id = ?1 AND revoked_at IS NULL)",
                    [device.as_bytes()],
                    |row| row.get(0),
                )?;
                if !paired {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }

    pub fn with_filesystem(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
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
pub enum Authorization {
    Automatic(i64),
    Once(i64),
    WorkspaceLink(i64),
}

impl Authorization {
    pub fn revision(self) -> i64 {
        match self {
            Self::Automatic(revision) | Self::Once(revision) | Self::WorkspaceLink(revision) => {
                revision
            }
        }
    }
}

enum ReviewDecision {
    Automatic(ProblemBody),
    Manual(ProblemBody),
}

/// The reviewer reports matches. The daemon decides whether they authorize this operation.
pub struct Review<'a> {
    pub settings: &'a Settings,
    pub request: Option<&'a ReviewRequest>,
    pub matches: Option<Matches>,
}

impl Review<'_> {
    fn decision(self, proposal: &Proposal) -> ReviewDecision {
        if matches!(proposal.arguments, ReviewArguments::WorkspaceLink) {
            return ReviewDecision::Manual(activity_problems::problem(
                Problem::ApprovalRequestUnverified,
                "Confirm ongoing access to this Workspace file until disconnected or removed.",
            ));
        }
        if matches!(proposal.arguments, ReviewArguments::WorkspaceAttach) {
            return ReviewDecision::Manual(activity_problems::problem(
                Problem::ApprovalRequestUnverified,
                "Confirm the Workspace files to send to this Conversation.",
            ));
        }
        if let ReviewArguments::BotComputer(review) = &proposal.arguments
            && let Some(reason) = review.confirmation()
        {
            return ReviewDecision::Manual(activity_problems::problem(
                Problem::ApprovalRequestUnverified,
                reason,
            ));
        }
        if self
            .matches
            .as_ref()
            .is_some_and(|report| !matches!(report.later_instruction, LaterInstruction::NoConflict))
        {
            return ReviewDecision::Manual(activity_problems::problem(
                Problem::ApprovalRequestUnverified,
                "A later user instruction withdrew permission or conflicts with this operation.",
            ));
        }
        let Some(mut matches) = self.matches else {
            return ReviewDecision::Manual(activity_problems::problem(
                Problem::ApprovalReviewUnavailable,
                "Bot Approval Rule review could not reach a decision.",
            ));
        };
        if self.request.is_none() && !self.settings.rules.is_empty() {
            return ReviewDecision::Manual(activity_problems::problem(
                Problem::ApprovalRequestUnverified,
                "The operation has no current user request to authorize it.",
            ));
        }
        // A Card without a declared authorization scope can never authorize a tool.
        if matches!(
            self.request,
            Some(ReviewRequest::Card { authorization, .. }) if !authorization.has_scope()
        ) && matches!(
            matches.request_authorization,
            Some(RequestAuthorization::Authorized)
        ) {
            matches.request_authorization = Some(RequestAuthorization::OutOfScope);
        }
        if matches!(matches.rule, RuleMatch::Match | RuleMatch::Uncertain) {
            return rule_decision(matches.rule);
        }
        if matches!(
            matches.request_authorization,
            Some(RequestAuthorization::Authorized)
        ) {
            return ReviewDecision::Automatic(activity_problems::problem(
                Problem::ApprovalRequestAuthorized,
                "The current request authorizes this operation.",
            ));
        }
        if matches!(
            matches.request_authorization,
            Some(RequestAuthorization::Uncertain)
        ) {
            return ReviewDecision::Manual(activity_problems::problem(
                Problem::ApprovalRequestUnverified,
                "The reviewer could not verify whether the current request authorizes this operation.",
            ));
        }
        if matches!(
            matches.request_authorization,
            Some(RequestAuthorization::OutOfScope)
        ) {
            return ReviewDecision::Manual(activity_problems::problem(
                Problem::ApprovalRequestOutOfScope,
                "The operation is outside the current request's scope.",
            ));
        }
        rule_decision(matches.rule)
    }
}

fn rule_decision(rule: RuleMatch) -> ReviewDecision {
    match rule {
        RuleMatch::Match => ReviewDecision::Manual(activity_problems::problem(
            Problem::ApprovalRuleMatched,
            "A Bot Approval Rule matches this autonomous operation.",
        )),
        RuleMatch::Uncertain => ReviewDecision::Manual(activity_problems::problem(
            Problem::ApprovalRuleUncertain,
            "The reviewer could not determine whether a Bot Approval Rule matches.",
        )),
        RuleMatch::NoMatch => ReviewDecision::Automatic(activity_problems::problem(
            Problem::ApprovalRuleNoMatch,
            "No Bot Approval Rule matches this operation.",
        )),
    }
}

pub enum ReviewOutcome {
    NewInput,
    Settled(Option<Authorization>),
}

pub async fn settle_review(
    store: &Store,
    proposal: &Proposal,
    check: Check,
    revision: i64,
    bot_name: &str,
    review: Review<'_>,
) -> Result<ReviewOutcome> {
    let generation = review.request.and_then(ReviewRequest::generation);
    let (status, reason) = match review.decision(proposal) {
        ReviewDecision::Automatic(reason) => (Status::Allowed, reason),
        ReviewDecision::Manual(reason) => (Status::Pending, reason),
    };
    let event = Event {
        id: Uuid::new_v4(),
        bot: proposal.bot,
        bot_name: bot_name.to_owned(),
        target: proposal.target.clone(),
        tool: proposal.tool.clone(),
        operation: proposal.operation.clone(),
        display: proposal.display.clone(),
        status,
        reason: reason.into(),
        resolution: None,
        credential_detail: None,
        outcome_unknown: None,
    };
    if matches!(status, Status::Pending) {
        let authorization = if matches!(proposal.arguments, ReviewArguments::WorkspaceLink) {
            Authorization::WorkspaceLink(revision)
        } else {
            Authorization::Once(revision)
        };
        Ok(ReviewOutcome::Settled(
            ask(store, event, Some(revision), check)
                .await?
                .then_some(authorization),
        ))
    } else {
        store
            .record_automatic_approval(event, revision, check, generation)
            .await
    }
}

/// A read, Run All or a destination approval does not grant permission to move
/// data. Ask once for this exact transfer, without sending its contents for review.
pub async fn authorize_transfer(
    store: &Store,
    bot: Uuid,
    target: String,
    operation: String,
    devices: Vec<Uuid>,
    sources: Vec<TransferLocation>,
    destination: TransferLocation,
) -> Result<bool> {
    let (revision, _, bot_name, _, _) = store.approval_context(bot, None).await?;
    let check = Check::paired_devices(bot, devices);
    let event = Event {
        id: Uuid::new_v4(),
        bot,
        bot_name,
        target: target.into(),
        tool: "transfer".into(),
        operation,
        display: Some(ApprovalDisplay::Transfer {
            sources,
            destination,
        }),
        status: Status::Pending,
        reason: activity_problems::problem(
            Problem::ApprovalRequestUnverified,
            "Moving data between environments requires separate approval.",
        )
        .into(),
        resolution: None,
        credential_detail: None,
        outcome_unknown: None,
    };
    ask(store, event, Some(revision), check).await
}

/// Ask the user to authorize a potentially duplicated effect without consulting Bot rules.
pub async fn authorize_repeat(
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
        display: proposal.display,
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
pub enum RuleMatch {
    Match,
    NoMatch,
    Uncertain,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestAuthorization {
    Authorized,
    OutOfScope,
    Uncertain,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaterInstruction {
    NoConflict,
    ExplicitRevocation,
    ExplicitConflict,
}

pub struct Matches {
    pub later_instruction: LaterInstruction,
    pub rule: RuleMatch,
    pub request_authorization: Option<RequestAuthorization>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn approval_settings_use_one_versioned_blacklist_and_reject_the_retired_shape() {
        let settings = Settings::default();
        assert_eq!(
            serde_json::to_value(&settings).unwrap(),
            json!({"version": 1, "rules": []})
        );
        assert!(
            serde_json::from_value::<Settings>(json!({
                "mode": "automatic_review",
                "alwaysAsk": [],
                "allowWithoutAsking": []
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<Settings>(json!({
                "version": 2,
                "rules": []
            }))
            .is_err()
        );
    }

    #[test]
    fn stored_approvals_for_retired_tools_keep_the_original_operation() {
        let event: Event = serde_json::from_value(json!({
            "id": Uuid::new_v4(), "bot": Uuid::new_v4(), "botName": "Editor",
            "target": "bot_computer", "tool": "bot_computer_write", "status": "allowed",
            "operation": "Write report.txt", "reason": "Approved",
            "display": {"kind": "write", "path": "report.txt", "bytes": 42}
        }))
        .unwrap();
        assert_eq!(event.operation, "Write report.txt");
        assert_eq!(
            serde_json::to_value(&event).unwrap()["display"],
            json!({"kind":"write", "path":"report.txt", "bytes":42})
        );
        let mut future = serde_json::to_value(event).unwrap();
        future["display"] = json!({"kind":"future"});
        assert!(
            serde_json::from_value::<Event>(future)
                .unwrap()
                .display
                .is_none()
        );
    }

    #[tokio::test]
    async fn empty_rules_allow_an_ordinary_operation_without_review() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Review Bot".to_owned()).await.unwrap();
        let (revision, settings, name, _, _) = store.approval_context(bot.id, None).await.unwrap();
        assert!(settings.rules.is_empty());
        let proposal = Proposal {
            bot: bot.id,
            source: None,
            target: Target::bot_computer(Uuid::new_v4()),
            tool: "write".into(),
            operation: "report.txt".into(),
            display: None,
            arguments: ReviewArguments::Device(Operation::Write(
                metheus_protocol::operation::WriteArgs {
                    path: "note.txt".into(),
                    content: "private review text".into(),
                },
            )),
        };
        let request = ReviewRequest::Text("Write a report".to_owned());
        let review = Review {
            settings: &settings,
            request: Some(&request),
            matches: Some(Matches {
                later_instruction: LaterInstruction::NoConflict,
                rule: RuleMatch::NoMatch,
                request_authorization: None,
            }),
        };
        let result = settle_review(
            &store,
            &proposal,
            Check::bot_exists(bot.id),
            revision,
            &name,
            review,
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            ReviewOutcome::Settled(Some(Authorization::Automatic(_)))
        ));
        let event = store
            .events_after(bot.id, 0)
            .await
            .unwrap()
            .into_iter()
            .find(|event| event.name == EVENT)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&event.data).unwrap()["status"],
            "allowed"
        );
    }
}
