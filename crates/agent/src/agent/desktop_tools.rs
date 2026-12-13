//! Execution Target selection and translation for Target Device calls.

#[cfg(test)]
mod tests;
mod transfer;

use super::bot_computer::{Computer, is_computer_tool};
use bevy_ecs::system::SystemParam;
use metheus_protocol::operation::{Operation, OperationKind};
use metheus_protocol::target_device::{CompletedOutput, ContentItem, Execution};
use rig_core::completion::prompt::Section;
use rig_core::effect::{Answered, EffectKind, HandlerDescriptor, family};
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::message::{ImageMediaType, MimeType, ToolFunction, ToolResultContent};
use rig_core::serve::{Dispatch, ErasedHandler, Reply, Serve};
use rig_core::tool::{ToolExecutionError, ToolOutput, ToolResult, decode_args};
use rig_ecs::effects::Handler;
use rig_harness::prelude::*;
use serde_json::{Value, json};
use uuid::Uuid;

use super::AbortOnDrop;
use super::conversation::UserMessageOrigin;
use super::credential_scopes::CredentialScopes;
use super::effect_owners::EffectOwners;
use super::execution;
use super::execution_permissions::ExecutionScopes;
use super::host_tools::WorkspaceRoot;
use super::tool_errors::{dispatch_error, protection_error, reference_error};
use metheus_daemon_core::approvals::{self, ReviewArguments, Source};
use metheus_daemon_core::desktop_tools::credentials::{
    AttachmentRequest, CredentialFailure, Proposal, UNAVAILABLE,
};
use metheus_daemon_core::desktop_tools::{
    Consent, DesktopApproval, Destination, DispatchFailure, TargetDevices,
};
use metheus_daemon_core::ephemeral_credentials::CredentialScope;
use metheus_daemon_core::execution_scope::{ExecutionScope, PermissionMode, READ_ONLY_REFUSAL};
use metheus_daemon_core::execution_target::{DeviceSession, Place, PlaceKind, is_host};
use metheus_daemon_core::host_tools::{NAMES, has_attachments};
use metheus_daemon_core::store::Store;
use metheus_daemon_core::store::recovery::ReceiptOwner;
use metheus_daemon_core::store::recovery::dispatch::{DispatchError, EffectPermit};

const READ_ONLY_COMPUTER: &str = "This Scheduled Task is read-only. Use tool_search for Agent Workspace file reads or structured browser inspection of existing pages. Only use approved reads. Do not navigate or change data. Report blocked steps, including Takeover or verification, without switching targets or guessing results.";
const SCHEDULED_COMPUTER: &str = "Use tool_search for Bot Computer operations, including structured browser tools. Keep each step on the target in the saved plan. Each operation and cross-environment transfer needs its own authorization. Never run commands on a paired desktop. Report unavailable, paused or uncertain steps without changing targets or assuming success. For verification, stop and request human help.";

const GUIDANCE: &str = "For read, edit, write and shell, set target to host or the full paired device name the user chose. Ask in Chat if the target is unclear, ambiguous or unavailable. Do not switch targets after a refusal or failure. On host use Agent Workspace paths. On a device give an absolute path, ~/ path or named folder such as Documents, and specify cwd for shell. Use PowerShell on Windows and a POSIX shell on macOS or Linux. Device credential attachments require native approval over HTTPS.";

const CREDENTIALS: &str = "credentials";
use metheus_daemon_core::activity_problems::DESKTOP_CREDENTIAL_APPROVAL_REQUIRED as UNATTENDED_CODE;
const UNATTENDED: &str = "Credentialed desktop shell commands require approval on the Target Device. Review the Credential Vault in Desktop Settings. Use interactive Chat for a command that needs a desktop credential attachment.";

pub(super) const SCHEDULED_SHELL: &str = "Scheduled Tasks cannot run commands on a paired desktop.";

fn scheduled_shell_error(credentials: bool) -> ToolExecutionError {
    if !credentials {
        return ToolExecutionError::refused(SCHEDULED_SHELL);
    }
    ToolExecutionError::refused(UNATTENDED)
        .with_code(UNATTENDED_CODE)
        .with_model_feedback(
            json!({"status": "refused", "code": UNATTENDED_CODE, "message": UNATTENDED})
                .to_string(),
        )
}

pub(super) fn credential_attempt(function: &ToolFunction) -> bool {
    metheus_daemon_core::host_tools::credential_attempt(function.name.as_str(), &function.arguments)
}

#[derive(Clone, Copy, Debug, Component)]
pub(super) struct DesktopSource(pub(super) Uuid);

#[derive(Clone, Debug, Component)]
pub(super) struct Target {
    bot: Uuid,
    source: Option<Source>,
    device: Uuid,
    session: Option<DeviceSession>,
    pub(super) approval: DesktopApproval,
    pub(super) name: String,
}

#[derive(Clone, Resource)]
struct Desktops {
    sessions: TargetDevices,
    store: Store,
}

pub(crate) fn install(app: &mut App, sessions: TargetDevices, store: Store) {
    transfer::install(app);
    app.insert_resource(Desktops { sessions, store })
        .add_systems(
            AgentPass,
            // Append target guidance after reply guidance on every daemon start.
            (
                guide.after(super::staged_reply::restrict_card_tools),
                select_target,
            )
                .in_set(super::tool_discovery::Eligibility),
        );
}

/// Chat requires a paired sender. Scheduled Runs use the saved plan's permissions.
#[derive(SystemParam)]
pub(super) struct DeviceAccess<'w, 's> {
    desktops: Option<Res<'w, Desktops>>,
    sources: Query<'w, 's, &'static DesktopSource>,
}

impl DeviceAccess<'_, '_> {
    fn live(&self, call: Entity, scope: Option<ExecutionScope>) -> Vec<Value> {
        let Some(desktops) = &self.desktops else {
            return Vec::new();
        };
        let devices = desktops.store.desktop_device_snapshot();
        let sender = match scope {
            Some(scope) if scope.mode == PermissionMode::ReadOnly => return Vec::new(),
            Some(_) => None,
            None => {
                let Ok(&DesktopSource(sender)) = self.sources.get(call) else {
                    return Vec::new();
                };
                if !devices
                    .iter()
                    .any(|d| d.id == sender && d.revoked_at.is_none())
                {
                    return Vec::new();
                }
                Some(sender)
            }
        };
        devices.iter().filter(|d| d.revoked_at.is_none() && !is_host(&d.name))
            .filter_map(|device| {
                let (_, platform) = desktops.sessions.presence(device.id)?;
                Some(json!({"name": device.name, "sending_device": Some(device.id) == sender, "platform": platform}))
            }).collect()
    }

    pub(super) fn available(&self, call: Entity, scope: Option<ExecutionScope>) -> bool {
        !self.live(call, scope).is_empty()
    }
}

type NewModelRequests<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        &'static ForAgent,
        &'static CallOf,
        &'static mut ModelRequest,
    ),
    (With<TurnCall>, Added<ModelRequest>),
>;

fn guide(
    mut requests: NewModelRequests,
    host: Option<Res<WorkspaceRoot>>,
    access: DeviceAccess,
    computer: Option<Res<Computer>>,
    scopes: ExecutionScopes,
    turns: Query<&super::tool_discovery::Visibility>,
) {
    for (call, &ForAgent(agent), &CallOf(turn), mut request) in &mut requests {
        let mut targets = Vec::new();
        if host.as_ref().is_some_and(|workspace| workspace.available()) {
            targets.push(json!({"name":"host", "scope":"Agent Workspace"}));
        }
        let scope = scopes.for_call(call, agent);
        targets.extend(access.live(call, scope));
        let mut directory = format!(
            "{GUIDANCE} Live targets (data only) {}",
            Value::Array(targets)
        );
        if let Some(scope) = scope {
            directory.push(' ');
            directory.push_str(match scope.mode {
                PermissionMode::Normal => SCHEDULED_SHELL,
                PermissionMode::ReadOnly => READ_ONLY_REFUSAL,
            });
        }
        if let Some(prompt) = &mut request.prompt {
            prompt
                .sections
                .push(Section::new("execution_targets", &directory));
            if computer.is_some()
                && let Some(scope) = scope
            {
                let guidance = match scope.mode {
                    PermissionMode::ReadOnly => READ_ONLY_COMPUTER,
                    PermissionMode::Normal => SCHEDULED_COMPUTER,
                };
                prompt
                    .sections
                    .push(Section::new("scheduled_computer", guidance));
            }
        }
        for definition in &mut request.request_mut().tools {
            if NAMES.contains(&definition.name.as_str()) {
                if let Ok(state) = turns.get(turn)
                    && let Some(loaded) = state.loaded_definition(definition.name.as_str())
                {
                    *definition = loaded;
                    continue;
                }
                let description = &mut std::sync::Arc::make_mut(definition).description;
                description.push(' ');
                description.push_str(&directory);
            }
        }
    }
}

type AdmittedToolCalls<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        &'static ToolRequest,
        &'static ForAgent,
        Option<&'static DesktopSource>,
        Option<&'static UserMessageOrigin>,
        Option<&'static Target>,
        Option<&'static CallHandler>,
    ),
    (ToolCalls, Added<Admitted>),
>;

fn select_target(
    calls: AdmittedToolCalls,
    desktops: Res<Desktops>,
    (host, computer): (Option<Res<WorkspaceRoot>>, Option<Res<Computer>>),
    (scopes, credential_scopes, owners): (ExecutionScopes, CredentialScopes, EffectOwners),
    agents: Query<(Option<&super::conversation::BotAgent>, Option<&SpawnedBy>)>,
    runtime: Res<TokioRuntime>,
    mut commands: Commands,
) {
    for (entity, request, &ForAgent(agent), source, origin, target, handler) in &calls {
        let function = &request.call.function;
        let name = function.name.as_str();
        let mut call = commands.entity(entity);
        let scope = scopes.for_call(entity, agent);
        if is_computer_tool(name) {
            if scope.is_some()
                && let Some(service) = &computer
                && let Some(bot) = super::conversation::owning_bot(agent, &agents)
                && service.paused(bot)
            {
                call.insert(Outcome::refused(super::bot_computer::PAUSED));
            }
            continue;
        }
        let Some(operation) = execution::operation(name) else {
            continue;
        };
        let Some(selector) = execution::selector(function) else {
            call.insert(Outcome::refused(
                "Ask in Chat which target to use, host or a named paired device.",
            ));
            continue;
        };
        if is_host(selector) {
            if target.is_some() || !host.as_ref().is_some_and(|root| root.available()) {
                call.insert(Outcome::refused(
                    "The host Agent Workspace is unavailable. Ask in Chat which target to use.",
                ));
            }
            continue;
        }
        let attaches_credentials = credential_attempt(function);
        if operation == OperationKind::Shell && scope.is_some() {
            call.insert(Outcome::from(ToolResult::failed(scheduled_shell_error(
                attaches_credentials,
            ))));
            continue;
        }
        if scope.is_some_and(|scope| !scope.mode.allows_operation(PlaceKind::Device, operation)) {
            call.insert(Outcome::refused(READ_ONLY_REFUSAL));
            continue;
        }
        let path_argument = if operation == OperationKind::Shell {
            "cwd"
        } else {
            "path"
        };
        if function
            .arguments
            .get(path_argument)
            .and_then(Value::as_str)
            .is_none_or(|path| path.trim().is_empty())
        {
            call.insert(Outcome::refused(
                "Ask in Chat for a specific file or folder on this desktop.",
            ));
            continue;
        }
        let target = if let Some(target) = target {
            target.clone()
        } else {
            let bot = if scope.is_some() {
                let Some(bot) = super::conversation::owning_bot(agent, &agents) else {
                    call.insert(Outcome::refused(
                        "Cannot verify the Bot for this Scheduled Task.",
                    ));
                    continue;
                };
                bot
            } else if let (Some(DesktopSource(sender)), Some(origin)) = (source, origin)
                && desktops
                    .store
                    .desktop_device_snapshot()
                    .iter()
                    .any(|d| d.id == *sender && d.revoked_at.is_none())
            {
                origin.0.bot
            } else {
                call.insert(Outcome::refused(
                    "A paired user message is required. Ask in Chat which target to use.",
                ));
                continue;
            };
            let device = match desktops.sessions.resolve_device(selector) {
                Ok(device) => device,
                Err(error) => {
                    call.insert(Outcome::refused(error.to_string()));
                    continue;
                }
            };
            Target {
                bot,
                source: scopes.approval_source(entity, agent, bot, origin),
                device: device.id,
                session: device.session,
                approval: DesktopApproval::default(),
                name: device.name,
            }
        };
        let Some(handler) = handler else {
            call.insert(Outcome::refused("The selected operation is unavailable."));
            continue;
        };
        call.insert((
            target.clone(),
            CallHandler(Handler(ErasedHandler::new(DesktopCall {
                desktops: desktops.clone(),
                target,
                operation,
                owner: owners.for_call(entity, agent, scope),
                unattended: scope.is_some(),
                scope: attaches_credentials
                    .then(|| credential_scopes.for_call(entity, agent))
                    .flatten(),
                runtime: runtime.0.clone(),
                descriptor: handler.0.0.descriptor(),
            }))),
        ));
    }
}

struct DesktopCall {
    desktops: Desktops,
    target: Target,
    operation: OperationKind,
    scope: Option<CredentialScope>,
    owner: Option<ReceiptOwner>,
    unattended: bool,
    runtime: tokio::runtime::Handle,
    descriptor: HandlerDescriptor,
}

impl Serve for DesktopCall {
    type Family = family::Tool;

    fn descriptor(&self) -> HandlerDescriptor {
        self.descriptor.clone()
    }

    async fn serve(&self, kind: EffectKind, _: Dispatch) -> Reply {
        let EffectKind::ToolCall { args, .. } = kind else {
            return Reply::Outcome(Err(ErrorReport::new(
                ErrorKind::Internal,
                "expected a desktop tool call",
            )));
        };
        let target = &self.target;
        let Ok(mut arguments) =
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&args)
        else {
            return Reply::Outcome(Ok(Answered::ToolResult {
                result: ToolResult::failed(ToolExecutionError::invalid_args(
                    "invalid desktop tool arguments",
                )),
            }));
        };
        arguments.remove("target");
        let attachment = if self.operation == OperationKind::Shell {
            match arguments.remove(CREDENTIALS).filter(has_attachments) {
                Some(input) => {
                    let entries = match serde_json::from_value(input) {
                        Ok(entries) => entries,
                        Err(_) => {
                            return tool_failure(ToolExecutionError::invalid_args(
                                "Select one or more credential handles and fields for the attachment.",
                            ));
                        }
                    };
                    match AttachmentRequest::new(entries, self.scope.clone()) {
                        Ok(request) => Some(request),
                        Err(error) => return tool_failure(reference_error(error)),
                    }
                }
                None => None,
            }
        } else {
            None
        };
        let arguments = Value::Object(arguments);
        // Rig's model argument decoder accepts whole floats for integer fields.
        let request = match self.operation {
            OperationKind::Read => decode_args(&arguments).map(Operation::Read),
            OperationKind::Edit => decode_args(&arguments).map(Operation::Edit),
            OperationKind::Write => decode_args(&arguments).map(Operation::Write),
            OperationKind::Shell => decode_args(&arguments).map(Operation::Shell),
        };
        let Ok(request) = request else {
            return tool_failure(ToolExecutionError::invalid_args(
                "Invalid desktop tool arguments.",
            ));
        };
        let mut call = DeviceCall {
            desktops: &self.desktops,
            name: &target.name,
            bot: target.bot,
            source: target.source,
            approval: target.approval.clone(),
            owner: self.owner,
            runtime: &self.runtime,
            unattended: self.unattended,
            attachment,
        };
        let Some(session) = target.session else {
            // Invalid edits, recovery conflicts and unavailable credentials have always
            // taken precedence over the offline result. Never select a later connection.
            let error = match call.prepare(target.device, request).await {
                Ok(_) => offline(&target.name),
                Err(error) => error,
            };
            return tool_failure(error);
        };
        let result = execution::Handler::Device(call)
            .run(Place::Device(session), request)
            .await
            .map_or_else(ToolResult::failed, ToolResult::success);
        Reply::Outcome(Ok(Answered::ToolResult { result }))
    }
}

pub(super) struct DeviceCall<'a> {
    desktops: &'a Desktops,
    name: &'a str,
    bot: Uuid,
    source: Option<Source>,
    approval: DesktopApproval,
    owner: Option<ReceiptOwner>,
    runtime: &'a tokio::runtime::Handle,
    unattended: bool,
    attachment: Option<AttachmentRequest>,
}

impl DeviceCall<'_> {
    async fn prepare(
        &mut self,
        device: Uuid,
        request: Operation,
    ) -> Result<(Operation, Option<Proposal>, Option<EffectPermit>), ToolExecutionError> {
        if self.unattended && matches!(request, Operation::Shell(_)) {
            return Err(scheduled_shell_error(self.attachment.is_some()));
        }
        let store = self.desktops.store.clone();
        let attachment = self.attachment.take();
        let (bot, owner) = (self.bot, self.owner);
        let task = self.runtime.spawn(async move {
            let entries = attachment
                .as_ref()
                .map_or(&[][..], AttachmentRequest::entries);
            let effect = store
                .prepare_desktop_effect(bot, owner, device, &request, entries)
                .await?;
            Ok((request, attachment, effect))
        });
        let _abort = AbortOnDrop(task.abort_handle());
        let (request, attachment, effect) = task
            .await
            .unwrap_or_else(|cause| Err(DispatchError::storage(cause.into())))
            .map_err(|error| dispatch_error(&error))?;
        let credentials = if let Some(attachment) = attachment {
            let vault = self.desktops.store.vault();
            match self
                .runtime
                .spawn(async move { attachment.propose(&vault).await })
                .await
            {
                Ok(Ok(proposal)) => Some(proposal),
                Ok(Err(CredentialFailure::Protection(error))) => {
                    return Err(protection_error(error));
                }
                resolved => {
                    let message = match resolved {
                        Ok(Err(CredentialFailure::Refused(message))) => message,
                        _ => UNAVAILABLE,
                    };
                    return Err(ToolExecutionError::refused(message).with_model_feedback(message));
                }
            }
        } else {
            None
        };
        Ok((request, credentials, effect))
    }

    pub(super) async fn run(
        mut self,
        session: DeviceSession,
        request: Operation,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let (request, credentials, effect) = self.prepare(session.id(), request).await?;
        let name = self.name;
        let desktops = self.desktops.sessions.clone();
        let destination = Destination {
            bot: self.bot,
            device: session.id(),
            session: Some(session.session()),
            approval: self.approval,
        };
        let source = self.source;
        let target = name.to_owned();
        let store = self.desktops.store.clone();
        let task = self.runtime.spawn(async move {
            let repeat = effect
                .as_ref()
                .is_some_and(EffectPermit::requires_confirmation);
            let consent = match (credentials, repeat) {
                (Some(proposal), false) => Consent::Credentials {
                    proposal,
                    repeat: None,
                },
                (credentials, _) => {
                    let operation = match &request {
                        Operation::Read(args) => format!("{:?}", args.path),
                        Operation::Edit(args) => format!("{:?}", args.path),
                        Operation::Write(args) => format!("{:?}", args.path),
                        Operation::Shell(args) => format!(
                            "{:?}\n{}",
                            args.cwd.as_deref().unwrap_or_default(),
                            args.command
                        ),
                    };
                    let proposal = approvals::Proposal {
                        bot: destination.bot,
                        source,
                        target: approvals::Target::device(target),
                        display: None,
                        tool: request.kind().name().into(),
                        operation,
                        arguments: ReviewArguments::Device(request.clone()),
                    };
                    let check =
                        approvals::Check::paired_devices(destination.bot, vec![destination.device]);
                    let decision = if repeat {
                        approvals::authorize_repeat(&store, proposal, check).await
                    } else {
                        super::approvals::authorize_attempt(&store, proposal, check).await
                    };
                    match decision {
                        Ok(Some(authorization)) => match credentials {
                            Some(proposal) => Consent::Credentials {
                                proposal,
                                repeat: Some(authorization),
                            },
                            None => Consent::Ordinary(authorization),
                        },
                        Ok(None) => {
                            return Ok(Execution::Refused {
                                message: "The operation was denied or its approval expired.".into(),
                            });
                        }
                        Err(error) => {
                            return Err(DispatchFailure::Guard(DispatchError::storage(error)));
                        }
                    }
                }
            };
            desktops
                .execute(&destination, request, consent, effect)
                .await
        });
        let _abort = AbortOnDrop(task.abort_handle());
        let execution = task.await.unwrap_or(Err(DispatchFailure::Interrupted));
        match execution {
            Ok(Execution::Completed { output }) => Ok(tool_output(name, output)),
            Ok(Execution::Denied {}) => Err(ToolExecutionError::refused(format!(
                "The user on {name} denied this operation."
            ))),
            Ok(Execution::Refused { message }) => {
                Err(ToolExecutionError::refused(format!("{name}: {message}")))
            }
            Ok(Execution::Failed { message }) => {
                Err(ToolExecutionError::other(format!("{name}: {message}")))
            }
            Err(DispatchFailure::Offline) => Err(offline(name)),
            Err(DispatchFailure::Busy) => Err(ToolExecutionError::refused(format!(
                "{name} cannot receive more tool requests."
            ))),
            Err(DispatchFailure::NativeConsentRequired) => Err(ToolExecutionError::refused(
                "Credential delivery requires an updated Desktop App paired over trusted HTTPS. For an older pairing, pair the Target Device again over HTTPS and request a new call on the newly paired device.",
            )),
            Err(DispatchFailure::Interrupted) => Err(ToolExecutionError::cancelled(format!(
                "{name} disconnected before returning a result. Ask the user to reconnect the Target Device before requesting the operation again."
            ))),
            Err(DispatchFailure::OutcomeUnknown) => {
                Err(dispatch_error(&DispatchError::OutcomeUnknown))
            }
            Err(DispatchFailure::VaultProtection(error)) => Err(protection_error(error)),
            Err(DispatchFailure::Guard(error)) => Err(dispatch_error(&error)),
        }
    }
}

fn offline(name: &str) -> ToolExecutionError {
    ToolExecutionError::refused(format!(
        "{name} is offline or unavailable. Ask in Chat which target to use."
    ))
}

fn tool_failure(error: ToolExecutionError) -> Reply {
    Reply::Outcome(Ok(Answered::ToolResult {
        result: ToolResult::failed(error),
    }))
}

fn tool_output(device: &str, output: CompletedOutput) -> ToolOutput {
    let location = format!("Executed on {device}.");
    if let [ContentItem::Text { text }] = output.as_slice() {
        return ToolOutput::text(format!("{location}\n{text}"));
    }
    let mut content = vec![ToolResultContent::text(location)];
    content.extend(output.into_items().into_iter().map(|item| match item {
        ContentItem::Text { text } => ToolResultContent::text(text),
        ContentItem::Image { mime_type, data } => {
            ToolResultContent::image_base64(data, ImageMediaType::from_mime_type(&mime_type), None)
        }
    }));
    ToolOutput::content(content).expect("location is present")
}
