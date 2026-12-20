//! MCP tools exposed to Bot Conversations, including approval and dispatch.

use std::collections::BTreeMap;

use anyhow::Result;
use metheus_protocol::{Problem, ProblemBody};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::activity_problems::{self, Diagnostic};
use crate::approvals::{self, Authorization, Check, Event, Proposal, ReviewArguments, Source};
use crate::ephemeral_credentials::SecretValue;
use crate::execution_scope::{PermissionMode, READ_ONLY_REFUSAL};
use crate::logging::{Activity, ActivityKind, DestinationKind, TerminalStatus};
use crate::read_retry::ReadRetry;
use crate::store::Store;
use crate::store::mcp::{Dispatch, current_scope};
use crate::store::recovery::dispatch::{DispatchError, EffectPermit, Settlement};
use crate::store::recovery::{EffectScope, ReceiptOwner};

use super::client::Error as HttpError;
use super::registry::{SelectionError, redact_text};
use super::{
    Authentication, Configuration, ConnectionMetadata, Definition, Entry, Permission, Registry,
    Status,
};

pub const CALL: &str = "mcp_call";
pub const LIST: &str = "mcp_list";

impl Registry {
    pub async fn catalog(&self, args: ListArgs, source: Option<Source>) -> Result<Value, Failure> {
        if let Some(app) = args.app {
            let app = app_id(&app)?;
            let entry = self
                .resolve(
                    app,
                    args.account.as_deref(),
                    args.connection.as_deref(),
                    source,
                )
                .await?;
            let (entry, _, _) = self.discover(&entry).await?.ok_or(CHANGED)?;
            if entry.official_app().is_some() && entry.metadata.status != Status::Connected {
                return Err(RECONNECT);
            }
            let mut detail = self.chat_connection(
                entry.binding.connection,
                &entry.configuration,
                &ConnectionMetadata::from(&entry.metadata),
            );
            detail["id"] = json!(app);
            detail["name"] = json!(entry.configuration.name);
            detail["tools"] = json!(entry.metadata.tools);
            return Ok(json!([detail]));
        }
        let mut apps = Vec::new();
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for entry in self.store().mcp_summaries().await? {
            if let Some(app) = entry.official_app() {
                if entry.belongs_to(app) {
                    groups.entry(app).or_default().push(self.chat_connection(
                        entry.binding.connection,
                        &entry.configuration,
                        &entry.metadata,
                    ));
                }
            } else if entry.configuration.authentication != Authentication::OAuth {
                let mut connection = self.chat_connection(
                    entry.binding.connection,
                    &entry.configuration,
                    &entry.metadata,
                );
                connection["id"] = json!(entry.binding.connection);
                connection["name"] = json!(entry.configuration.name);
                apps.push(connection);
            }
        }
        for (id, connections) in groups {
            if let Some(app) = self.official_app(id) {
                apps.push(json!({"id":id,"name":app.name(),"connections":connections}));
            }
        }
        Ok(Value::Array(apps))
    }

    fn chat_connection(
        &self,
        id: Uuid,
        config: &Configuration,
        metadata: &ConnectionMetadata,
    ) -> Value {
        let mut result = json!({"account":config.account, "identity":config.identity,
            "status": metadata.status});
        if let Some(app) = config.official_app {
            result["connection"] = json!(id);
            if self
                .official_app(app)
                .is_none_or(|catalog| !self.official_authorized(catalog, config, metadata))
            {
                result["status"] = json!(Status::AuthorizationRequired);
            }
        }
        result
    }

    pub async fn execute(
        &self,
        call: Call,
        authorize_attempt: impl AsyncFnOnce(&Store, Proposal, Check) -> Result<Option<Authorization>>,
    ) -> Result<Value, Failure> {
        match self.authorize(&call, authorize_attempt).await {
            Ok(authorized) => self.dispatch(call, authorized).await,
            Err(failure) => {
                log_refusal(call.bot, &failure);
                Err(failure)
            }
        }
    }

    async fn authorize(
        &self,
        call: &Call,
        authorize_attempt: impl AsyncFnOnce(&Store, Proposal, Check) -> Result<Option<Authorization>>,
    ) -> Result<Authorized, Failure> {
        let app = app_id(&call.args.app)?;
        let entry = self
            .resolve(
                app,
                call.args.account.as_deref(),
                call.args.connection.as_deref(),
                call.source,
            )
            .await?;
        let connection = entry.binding.connection;
        if entry.configuration.permission == Permission::Blocked {
            return Err(Failure::new(
                "This app is Blocked in Connect Apps.",
                Problem::ToolMcpBlocked,
            ));
        }
        let effect = self
            .store()
            .prepare_effect(
                call.bot,
                call.owner,
                EffectScope::Mcp {
                    connection,
                    account_revision: entry.retry_scope_start(),
                },
                call.args.tool.clone(),
                Value::Object(call.args.arguments.clone()),
            )
            .await
            .map_err(Failure::effect)?;
        let (entry, _, credential) = self.discover(&entry).await?.ok_or(CHANGED)?;
        let tool = select_tool(&entry, &call.args.tool)?;
        let is_read = self.check_execution(call.mode, &entry, tool)?;
        let permission = entry.configuration.permission;
        if permission == Permission::Blocked {
            return Err(Failure::new(
                "This app is Blocked in Connect Apps.",
                Problem::ToolMcpBlocked,
            ));
        }
        let outcome_unknown = effect.requires_confirmation();
        let effect = (!is_read || outcome_unknown).then_some(effect);
        let tool = tool.clone();
        let check: Check = {
            let tool = tool.clone();
            let revision = entry.revision;
            Check::database(move |db| current_scope(db, connection, revision, &tool))
        };
        if permission == Permission::AlwaysAllow && !outcome_unknown {
            return Ok(Authorized {
                entry,
                tool,
                is_read,
                consent: Consent::AlwaysAllow,
                check,
                effect,
                credential,
            });
        }
        let mut arguments = Value::Object(call.args.arguments.clone());
        let mut target = match &entry.configuration.account {
            Some(account) => format!("{} · {account}", entry.configuration.name),
            None => entry.configuration.name.clone(),
        };
        if let Some(key) = credential.as_ref().map(SecretValue::expose) {
            redact(&mut arguments, key);
            target = redact_text(&target, key);
        }
        let summary = arguments.to_string();
        let mut operation = summary.chars().take(500).collect::<String>();
        if operation.len() < summary.len() {
            operation.push('…');
        }
        let consent = match permission {
            Permission::Blocked => unreachable!(),
            Permission::AlwaysAllow | Permission::AutomaticReview => {
                let description = tool.description.as_deref().map(|description| {
                    let description = match credential.as_ref() {
                        Some(key) => redact_text(description, key.expose()),
                        None => description.to_owned(),
                    };
                    description.chars().take(2_000).collect()
                });
                let proposal = Proposal {
                    display: None,
                    bot: call.bot,
                    source: call.source,
                    target: target.into(),
                    tool: tool.name.clone(),
                    operation,
                    arguments: ReviewArguments::Mcp {
                        arguments,
                        description,
                    },
                };
                let approved = if outcome_unknown {
                    approvals::authorize_repeat(self.store(), proposal, check.clone()).await?
                } else {
                    authorize_attempt(self.store(), proposal, check.clone()).await?
                };
                Consent::Reviewed(approved.ok_or(DENIED)?)
            }
            Permission::RequiresApproval => {
                let bot_name = self.store().approval_bot_name(call.bot).await?;
                let reason = activity_problems::problem(
                    Problem::ApprovalMcpPermissionRequired {
                        connection: target.clone(),
                    },
                    "Connect Apps requires approval for this operation.",
                );
                let event = Event {
                    id: Uuid::new_v4(),
                    bot: call.bot,
                    bot_name,
                    target: target.into(),
                    tool: tool.name.clone(),
                    operation,
                    status: approvals::Status::Pending,
                    reason: reason.into(),
                    resolution: None,
                    display: None,
                    credential_detail: None,
                    outcome_unknown: outcome_unknown.then_some(approvals::OutcomeUnknown),
                };
                if !approvals::ask(self.store(), event, None, check.clone()).await? {
                    return Err(DENIED);
                }
                Consent::Once
            }
        };
        Ok(Authorized {
            entry,
            tool,
            is_read,
            consent,
            check,
            effect,
            credential,
        })
    }

    fn check_execution(
        &self,
        mode: PermissionMode,
        entry: &Entry,
        tool: &Definition,
    ) -> Result<bool, Failure> {
        let is_read = self.is_read(&entry.configuration.endpoint, tool);
        if !is_read && mode == PermissionMode::ReadOnly {
            return Err(Failure::new(READ_ONLY_REFUSAL, Problem::ToolReadOnly));
        }
        Ok(is_read)
    }

    async fn dispatch(&self, call: Call, approved: Authorized) -> Result<Value, Failure> {
        let Authorized {
            entry,
            tool,
            is_read,
            consent,
            check,
            effect,
            credential: approved_credential,
        } = approved;
        let binding = entry.binding;
        let revision = consent.revision();
        let repeatable = is_read && effect.is_none() && consent.repeatable();
        let guarded = effect.is_some();
        let id = Uuid::new_v4();
        let prepared = async {
            if !self
                .store()
                .approval_is_current(revision, check.clone())
                .await?
            {
                return Err(CHANGED);
            }
            let (current, session, credential) = self.discover(&entry).await?.ok_or(CHANGED)?;
            if current.revision != entry.revision
                || select_tool(&current, &tool.name)? != &tool
                || (guarded && approved_credential != credential)
            {
                return Err(CHANGED);
            }
            self.check_execution(call.mode, &current, &tool)?;
            let session = session.ok_or(UNAVAILABLE)?;
            match self
                .store()
                .start_mcp_call(call.bot, id, effect, revision, check.clone())
                .await?
            {
                Dispatch::Started(executing, reservation) => {
                    Ok((session, credential, executing, reservation))
                }
                Dispatch::Refused(error) => Err(Failure::effect(error)),
            }
        }
        .await;
        let (mut session, credential, _executing, reservation) = match prepared {
            Ok(prepared) => prepared,
            Err(failure) => {
                log_refusal(call.bot, &failure);
                return Err(failure);
            }
        };
        // Admission binds this request even if its connection is replaced in flight.
        let activity =
            Activity::start(call.bot, id, ActivityKind::Tool, CALL, DestinationKind::Mcp);
        // Each additional attempt stays inside this one journaled read. A different
        // connection, tool definition, permission, or credential needs a new call.
        let mut retries = ReadRetry::default();
        let attempts = loop {
            let result = session.call(&tool.name, call.args.arguments.clone()).await;
            if !repeatable
                || !result.as_ref().is_err_and(|error| error.transient())
                || !retries.wait().await
            {
                break Ok(result);
            }
            let next = async {
                if !self
                    .store()
                    .approval_is_current(revision, check.clone())
                    .await?
                {
                    return Err(CHANGED);
                }
                let (current, next, next_credential) =
                    self.discover(&entry).await?.ok_or(CHANGED)?;
                if current.binding != binding
                    || current.revision != entry.revision
                    || current.configuration.permission != entry.configuration.permission
                    || credential != next_credential
                    || select_tool(&current, &tool.name)? != &tool
                    || !self.check_execution(call.mode, &current, &tool)?
                    || !self
                        .store()
                        .approval_is_current(revision, check.clone())
                        .await?
                {
                    return Err(CHANGED);
                }
                next.ok_or(UNAVAILABLE)
            }
            .await;
            match next {
                Ok(next) => session = next,
                Err(failure) => break Err(failure),
            }
        };
        let mut result = match attempts {
            Ok(result) => result,
            Err(failure) => {
                let problem = failure.problem();
                activity.finish(TerminalStatus::Failed, Some(&problem.problem));
                return Err(failure);
            }
        };
        if let Some(reservation) = reservation {
            let settlement = match &result {
                Ok(_) => Settlement::Completed,
                Err(error) if error.outcome_unknown() => Settlement::Unknown,
                Err(_) => Settlement::Rejected,
            };
            if let Err(error) = reservation.settle(settlement).await {
                let failure = Failure::effect(error);
                activity.finish(
                    TerminalStatus::Interrupted,
                    Some(&failure.problem().problem),
                );
                return Err(failure);
            }
        }
        if let Err(error) = result.as_ref()
            && *error != HttpError::RemoteCallFailed
        {
            self.mark_transport_failed(
                binding,
                &session,
                *error,
                entry.configuration.authentication,
            )
            .await;
        }
        if let Ok(value) = &mut result
            && let Some(key) = credential.as_ref().map(SecretValue::expose)
        {
            redact(value, key);
        }
        match result {
            Ok(value) => {
                if let Some(crate::approvals::Source::User(source)) = call.source {
                    self.store()
                        .record_card_operation(
                            source.message_id,
                            crate::cards::AuthorizedOperation {
                                operation: tool.name.clone(),
                                resource: None,
                            },
                            true,
                        )
                        .await?;
                }
                activity.finish(TerminalStatus::Completed, None);
                if let Some(app) = entry.official_app() {
                    let mut result = self.chat_connection(
                        entry.binding.connection,
                        &entry.configuration,
                        &ConnectionMetadata::from(&entry.metadata),
                    );
                    result["app"] = json!(app);
                    result["result"] = value;
                    Ok(result)
                } else {
                    Ok(value)
                }
            }
            Err(error) => {
                let uncertain = error.outcome_unknown() && guarded;
                let failure = if uncertain {
                    Failure::effect(DispatchError::OutcomeUnknown)
                } else if entry.official_app().is_some()
                    && matches!(
                        error,
                        HttpError::Authorization
                            | HttpError::Unavailable
                            | HttpError::TransientUnavailable
                    )
                {
                    RECONNECT
                } else {
                    http_failure(error)
                };
                let status = if uncertain {
                    TerminalStatus::Interrupted
                } else {
                    TerminalStatus::Failed
                };
                activity.finish(status, Some(&failure.problem().problem));
                Err(failure)
            }
        }
    }
}

fn log_refusal(bot: Uuid, failure: &Failure) {
    Activity::start(
        bot,
        Uuid::new_v4(),
        ActivityKind::Tool,
        CALL,
        DestinationKind::Mcp,
    )
    .finish(TerminalStatus::Failed, Some(&failure.problem().problem));
}

fn http_failure(error: HttpError) -> Failure {
    match error {
        HttpError::Authorization => AUTHORIZATION,
        HttpError::TokenRejected => Failure::new(
            "The MCP server rejected the access token. Check the connection before trying again.",
            Problem::ToolMcpConnectionUnavailable,
        ),
        HttpError::ScopeDenied => Failure::new(
            "The MCP grant lacks permission for this operation.",
            Problem::ToolPermissionDenied,
        ),
        HttpError::RemoteCallFailed => Failure::new(
            "The MCP server reported that the tool call failed.",
            Problem::ToolMcpFailed,
        ),
        HttpError::Unavailable
        | HttpError::ResponseLost
        | HttpError::TransientUnavailable
        | HttpError::TransientResponseLost => UNAVAILABLE,
    }
}

fn select_tool<'a>(entry: &'a Entry, name: &str) -> Result<&'a Definition, Failure> {
    match entry.metadata.status {
        Status::Connected => entry.metadata.tools.iter().find(|tool| tool.name == name)
            .ok_or(Failure::new("The tool is unavailable on the selected MCP app. Discover its current tools first.", Problem::ToolNotFound)),
        _ if entry.official_app().is_some() => Err(RECONNECT),
        Status::AuthorizationRequired => Err(AUTHORIZATION),
        _ => Err(UNAVAILABLE),
    }
}

fn redact(value: &mut Value, key: &str) {
    match value {
        Value::String(text) if text.contains(key) => *text = redact_text(text, key),
        Value::Array(values) => values.iter_mut().for_each(|value| redact(value, key)),
        Value::Object(values) => values.retain(|name, value| {
            redact(value, key);
            !name.contains(key)
        }),
        _ => {}
    }
}

#[derive(Debug)]
pub struct Failure {
    pub diagnostic: Diagnostic,
    pub guard: Option<DispatchError>,
}

impl Failure {
    pub fn approval_denied(&self) -> bool {
        self.diagnostic.code == Problem::ToolApprovalDenied
    }

    pub(super) const fn new(message: &'static str, code: Problem) -> Self {
        Self {
            diagnostic: Diagnostic::new(code, message),
            guard: None,
        }
    }

    fn effect(error: DispatchError) -> Self {
        let mut failure = match error {
            DispatchError::AlreadyRunning => Self::new(
                "An identical MCP operation is already running.",
                Problem::ToolMcpRetryRequired,
            ),
            DispatchError::OutcomeUnknown => Self::new(
                "The MCP operation may already have taken effect.",
                Problem::ToolMcpOutcomeUnknown,
            ),
            DispatchError::CardTargetUnavailable => Self::new(
                "The selected Bot Card target or operation changed. Review the current record before proceeding.",
                Problem::CardActionUnavailable,
            ),
            DispatchError::Stale => CHANGED,
            DispatchError::InvalidArguments | DispatchError::Storage(_) => INTERNAL,
        };
        failure.guard = Some(error);
        failure
    }

    fn problem(&self) -> ProblemBody {
        self.diagnostic.clone().into()
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.diagnostic.message)
    }
}

impl std::error::Error for Failure {}

const AUTHORIZATION: Failure = Failure::new(
    "The selected MCP app requires authorization in Connect Apps.",
    Problem::ToolMcpConnectionUnavailable,
);
const CHANGED: Failure = Failure::new(
    "The MCP connection or permissions changed. Select its current configuration before starting new work.",
    Problem::ToolMcpConnectionChanged,
);
const DENIED: Failure = Failure::new(
    "The MCP operation was denied or its approval expired.",
    Problem::ToolApprovalDenied,
);
pub const INTERNAL: Failure = Failure::new(
    "The Daemon could not complete the MCP operation.",
    Problem::ToolFailed,
);
const MISSING: Failure = Failure::new(
    "The selected MCP app is unavailable. Choose an entry from Connect Apps.",
    Problem::ToolMcpSelectionRequired,
);
const AMBIGUOUS: Failure = Failure::new(
    "More than one MCP connection matches. Ask the user which account or workspace to use in this Conversation before calling a tool.",
    Problem::ToolMcpSelectionRequired,
);
const NO_ACCOUNT: Failure = Failure::new(
    "No MCP connection matches the named account or workspace. Ask the user to clarify or reconnect it in Connect Apps before proceeding.",
    Problem::ToolMcpSelectionRequired,
);
const RECONNECT: Failure = Failure::new(
    "The selected MCP connection is unavailable. Ask the user to reconnect the intended account or workspace in Connect Apps.",
    Problem::ToolMcpConnectionUnavailable,
);
const UNAVAILABLE: Failure = Failure::new(
    "The MCP server could not complete the request.",
    Problem::ToolMcpFailed,
);
impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        if let Some(scope) = error.downcast_ref::<crate::approvals::AuthorizationScopeError>() {
            return Self::new(scope.message(), Problem::NeedsUserIntent);
        }
        INTERNAL
    }
}

impl From<SelectionError> for Failure {
    fn from(error: SelectionError) -> Self {
        match error {
            SelectionError::Ambiguous => AMBIGUOUS,
            SelectionError::Missing => MISSING,
            SelectionError::NoAccount => NO_ACCOUNT,
            SelectionError::Reconnect => RECONNECT,
            SelectionError::Storage => INTERNAL,
        }
    }
}

fn app_id(id: &str) -> Result<Uuid, Failure> {
    Uuid::parse_str(id).map_err(|_| {
        Failure::new(
            "Choose an MCP app by ID from mcp_list.",
            Problem::ToolMcpSelectionRequired,
        )
    })
}

struct Authorized {
    entry: Entry,
    tool: Definition,
    is_read: bool,
    consent: Consent,
    check: Check,
    effect: Option<EffectPermit>,
    credential: Option<SecretValue>,
}

enum Consent {
    AlwaysAllow,
    Reviewed(approvals::Authorization),
    Once,
}

impl Consent {
    fn revision(&self) -> Option<i64> {
        match self {
            Self::Reviewed(authorization) => Some(authorization.revision()),
            _ => None,
        }
    }

    fn repeatable(&self) -> bool {
        matches!(
            self,
            Self::AlwaysAllow | Self::Reviewed(approvals::Authorization::Automatic(_))
        )
    }
}

pub struct Call {
    pub bot: Uuid,
    pub source: Option<Source>,
    pub owner: Option<ReceiptOwner>,
    pub args: CallArgs,
    pub mode: PermissionMode,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallArgs {
    /// App ID from tool_search or mcp_list.
    app: String,
    /// Exact name of the tool on the selected app.
    tool: String,
    arguments: Map<String, Value>,
    /// The account the user explicitly requested, if any.
    account: Option<String>,
    /// Connection ID from tool_search or mcp_list. Must match the resolved account.
    connection: Option<String>,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {
    /// Omit for local accounts. Set for the full catalog. Use tool_search for one schema.
    app: Option<String>,
    /// The account or workspace explicitly named by the user.
    account: Option<String>,
    /// Optional connection ID from mcp_list. It must agree with the resolved account.
    connection: Option<String>,
}

#[cfg(test)]
mod retry_tests;

#[cfg(test)]
mod tests {
    use crate::config::McpReadTool;

    use super::*;
    use crate::mcp::{Binding, Configuration, Metadata};
    use crate::store::Store;

    #[test]
    fn read_only_mcp_calls_require_the_exact_current_verified_definition() {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let endpoint = "https://example.org/mcp";
        let verified = Definition {
            name: "read_record".to_owned(),
            description: None,
            input_schema: json!({"type":"object"}),
        };
        let registry = Registry::new(
            store,
            vec![McpReadTool {
                endpoint: endpoint.to_owned(),
                name: verified.name.clone(),
                input_schema: verified.input_schema.to_string(),
            }],
            Default::default(),
            12345,
        )
        .unwrap();
        let mut entry = Entry {
            binding: Binding {
                connection: Uuid::new_v4(),
                connection_revision: 1,
            },
            revision: 1,
            configuration: Configuration {
                name: "Test service".to_owned(),
                description: String::new(),
                endpoint: endpoint.to_owned(),
                account: None,
                identity: None,
                official_app: None,
                authentication: Authentication::None,
                permission: Permission::AlwaysAllow,
            },
            metadata: Metadata::new(Authentication::None, false),
            has_credential: false,
        };
        let read_only = PermissionMode::ReadOnly;
        assert!(
            registry
                .check_execution(read_only, &entry, &verified)
                .unwrap()
        );
        for unverified in [
            Definition {
                name: "send_message".to_owned(),
                ..verified.clone()
            },
            Definition {
                input_schema: json!({"type":"object", "properties":{"notify":{"type":"boolean"}}}),
                ..verified.clone()
            },
        ] {
            assert_eq!(
                registry
                    .check_execution(read_only, &entry, &unverified)
                    .unwrap_err()
                    .diagnostic
                    .message,
                READ_ONLY_REFUSAL
            );
            assert!(
                !registry
                    .check_execution(PermissionMode::Normal, &entry, &unverified)
                    .unwrap()
            );
        }
        entry.configuration.endpoint = "https://other.example.org/mcp".to_owned();
        assert!(
            registry
                .check_execution(read_only, &entry, &verified)
                .is_err()
        );
    }
}
