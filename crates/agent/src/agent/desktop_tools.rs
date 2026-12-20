//! Execution Target selection and translation for Target Device calls.

mod transfer;

use super::bot_computer::{Computer, is_computer_tool};
use bevy_ecs::system::SystemParam;
use metheus_protocol::operation::{Operation, OperationKind};
use metheus_protocol::target_device::{CompletedOutput, ContentItem, Execution};
use rig_core::completion::{Message, prompt::Section};
use rig_core::message::{ImageMediaType, MimeType, ToolFunction, ToolResultContent};
use rig_core::tool::{ToolExecutionError, ToolOutput, ToolResult};
use rig_harness::prelude::*;
use serde_json::{Value, json};
use uuid::Uuid;

use super::conversation::{ModelUserInput, UserMessageOrigin};
use super::credential_scopes::CredentialScopes;
use super::effect_owners::EffectOwners;
use super::execution::{self, Call, Target};
use super::execution_permissions::ExecutionScopes;
use super::host_approval::Host;
use super::host_tools::{HostCredentialFiles, HostSeen, WorkspaceRoot};
use super::tool_errors::{dispatch_error, protection_error, reference_error};
use metheus_daemon_core::approvals::{self, ReviewArguments};
use metheus_daemon_core::credential_attachments::Attachment;
use metheus_daemon_core::desktop_tools::credentials::{AttachmentRequest, CredentialFailure};
use metheus_daemon_core::desktop_tools::{
    Consent, DesktopApproval, Destination, DispatchFailure, TargetDevices,
};
use metheus_daemon_core::execution_dispatch::DispatchContract;
use metheus_daemon_core::execution_scope::{ExecutionScope, PermissionMode, READ_ONLY_REFUSAL};
use metheus_daemon_core::execution_target::{
    BOT_COMPUTER, Place, PlaceKind, ResolvedDevice, is_host,
};
use metheus_daemon_core::store::recovery::dispatch::{DispatchError, EffectPermit};
use metheus_daemon_core::store::{Device, Store};

const READ_ONLY_COMPUTER: &str = "This Scheduled Task is read-only. Use tool_search for Agent Workspace file reads or structured browser inspection of existing pages. Only use approved reads. Do not navigate or change data. Report blocked steps, including Takeover or verification, without switching targets or guessing results.";
const SCHEDULED_COMPUTER: &str = "Use tool_search for Bot Computer operations, including structured browser tools. Keep each step on the target in the saved plan. Each operation and cross-environment transfer needs its own authorization. Never run commands on a paired desktop. Report unavailable, paused or uncertain steps without changing targets or assuming success. For verification, stop and request human help.";

const GUIDANCE: &str = "For read, edit, write and shell, set target to bot_computer or the stable Target Device ID shown in live targets. Ask in Chat if the target is unclear or unavailable. Do not switch targets after a refusal or failure. On bot_computer use Agent Workspace paths. On a device give an absolute path, ~/ path or named folder such as Documents, and specify cwd for shell. Use PowerShell on Windows and a POSIX shell on macOS or Linux. Device credential attachments require native approval over HTTPS.";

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Component)]
pub(super) struct DesktopSource(pub(super) Uuid);

impl DesktopSource {
    pub(super) fn paired(self, devices: &[Device]) -> bool {
        devices
            .iter()
            .any(|d| d.id == self.0 && d.revoked_at.is_none())
    }
}

const DEICTIC_DEVICE_PHRASES: [&str; 12] = [
    "this computer",
    "this device",
    "this machine",
    "this mac",
    "this pc",
    "this laptop",
    "这台电脑",
    "这台设备",
    "這台電腦",
    "這台設備",
    "このコンピュータ",
    "このデバイス",
];

fn argument_boundary_before(before: &str) -> bool {
    before
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '/' | '\\' | '.' | '_' | '-' | ':'))
}

fn argument_boundary_after(after: &str) -> bool {
    let mut chars = after.chars();
    match chars.next() {
        None => true,
        Some('.') => chars
            .next()
            .is_none_or(|next| !next.is_alphanumeric() && !matches!(next, '/' | '\\' | '_' | '-')),
        Some(c) => !c.is_alphanumeric() && !matches!(c, '/' | '\\' | '_' | '-'),
    }
}

fn name_boundary_ok(context: &str, start: usize, len: usize) -> bool {
    let before_ok = context[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '/' | '\\' | '_' | '-'));
    let after_ok = context[start + len..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '/' | '\\' | '_' | '-'));
    before_ok && after_ok
}

fn strip_deictic_phrases(context: &str) -> String {
    let mut cleaned = context.to_owned();
    for phrase in DEICTIC_DEVICE_PHRASES {
        let mut out = String::with_capacity(cleaned.len());
        let mut cursor = 0;
        for (start, matched) in cleaned.match_indices(phrase) {
            if start < cursor {
                continue;
            }
            if name_boundary_ok(&cleaned, start, matched.len()) {
                out.push_str(&cleaned[cursor..start]);
                out.push(' ');
                cursor = start + matched.len();
            }
        }
        out.push_str(&cleaned[cursor..]);
        cleaned = out;
    }
    cleaned
}

fn is_leading_target_phrase(segment: &str, devices: &[(Uuid, &str, bool)]) -> bool {
    let trimmed = segment.trim();
    if trimmed.contains(',') {
        return false;
    }
    let Some(rest) = ["on ", "from ", "at ", "for ", "in "]
        .iter()
        .find_map(|prep| trimmed.strip_prefix(prep))
    else {
        return false;
    };
    let rest = rest.trim();
    if rest.is_empty() || DEICTIC_DEVICE_PHRASES.contains(&rest) {
        return false;
    }
    let without_det = rest
        .strip_prefix("my ")
        .or_else(|| rest.strip_prefix("the "))
        .map(str::trim)
        .filter(|s| !s.is_empty() && !DEICTIC_DEVICE_PHRASES.contains(s));
    devices.iter().any(|&(_, name, paired)| {
        if !paired {
            return false;
        }
        let lowered = name.trim().to_lowercase();
        lowered == rest || without_det.is_some_and(|candidate| lowered == candidate)
    })
}

fn match_device_origin(
    messages: &[(DesktopSource, &str)],
    target_id: Uuid,
    argument: &str,
    devices: &[(Uuid, &str, bool)],
) -> Option<DesktopSource> {
    if argument.is_empty() {
        return None;
    }
    for &(sender, text) in messages.iter().rev() {
        for (index, _) in text.match_indices(argument) {
            if !argument_boundary_before(&text[..index])
                || !argument_boundary_after(&text[index + argument.len()..])
            {
                continue;
            }
            // Scope names to the instruction clause containing this argument.
            // Preserve leading prepositional target phrases like "On Phone, read …"
            // while still terminating trailing clauses like "… on this computer, report back to Phone."
            let before = text[..index].to_lowercase();
            let after = text[index + argument.len()..].to_lowercase();
            let mut prefix = before.as_str();
            let mut suffix = after.as_str();
            for boundary in [" and ", ". ", ";", "\n", ", then "] {
                if let Some((_, last)) = prefix.rsplit_once(boundary) {
                    prefix = last;
                }
                if let Some((first, _)) = suffix.split_once(boundary) {
                    suffix = first;
                }
            }
            if let Some((lead, rest)) = prefix.rsplit_once(", ") {
                let immediate_lead = lead.rsplit_once(", ").map_or(lead, |(_, tail)| tail);
                if is_leading_target_phrase(immediate_lead, devices) {
                    let lead_start = lead.len() - immediate_lead.len();
                    prefix = &prefix[lead_start..];
                } else {
                    prefix = rest;
                }
            }
            if let Some((first, _)) = suffix.split_once(", ") {
                suffix = first;
            }
            // Strip deictic phrases before explicit remote-name matching so
            // neither a device named "this computer" nor a device named
            // "Computer" can hijack "on this computer".
            let explicit_context = strip_deictic_phrases(&format!("{prefix} {suffix}"));
            let mut targets = devices.iter().filter(|&&(id, name, paired)| {
                if !paired {
                    return false;
                }
                let lowered = name.trim().to_lowercase();
                if id != sender.0 && DEICTIC_DEVICE_PHRASES.contains(&lowered.as_str()) {
                    return false;
                }
                !lowered.is_empty()
                    && explicit_context
                        .match_indices(&lowered)
                        .any(|(i, matched)| name_boundary_ok(&explicit_context, i, matched.len()))
            });
            // A unique explicit non-deictic name takes precedence. Deictic or
            // unnamed requests belong only to the author of this exact argument.
            let matches = match targets.next() {
                Some(&(id, _, _)) => id == target_id && targets.next().is_none(),
                None => sender.0 == target_id,
            };
            if matches {
                return Some(sender);
            }
        }
    }
    None
}

impl ModelUserInput {
    fn multiple_senders(&self) -> bool {
        let mut senders = self.messages.iter().filter_map(|m| m.desktop);
        let Some(first) = senders.next() else {
            return false;
        };
        senders.any(|sender| sender.0 != first.0)
    }

    /// The selector supplies the destination. A literal path or command supplied
    /// by another sender cannot be rebound to it by an unrelated follow-up.
    fn device_origin(
        &self,
        device: &ResolvedDevice,
        function: &ToolFunction,
        devices: &[Device],
    ) -> Option<DesktopSource> {
        let argument = function
            .arguments
            .get("command")
            .or_else(|| function.arguments.get("path"))?
            .as_str()?
            .trim();
        let authored: Vec<(DesktopSource, &str)> = self
            .messages
            .iter()
            .filter_map(|m| Some((m.desktop?, m.text()?)))
            .collect();
        let paired: Vec<(Uuid, &str, bool)> = devices
            .iter()
            .map(|d| (d.id, d.name.as_str(), d.revoked_at.is_none()))
            .collect();
        match_device_origin(&authored, device.id(), argument, &paired)
    }

    // Only project tags into the model's history. Rig IDs, attachments, and
    // the original messages used for evidence and persistence stay intact.
    fn tag_senders(&self, history: &mut rig_core::conversation::Conversation, devices: &[Device]) {
        use std::sync::Arc;
        for message in self.messages.iter() {
            let Some(index) = history.index_of(message.entry) else {
                continue;
            };
            let Some(mut entry) = history.entry(index) else {
                continue;
            };
            let Message::User { content } = Arc::make_mut(&mut entry.message) else {
                continue;
            };
            let Some(UserContent::Text(text)) = content.first_mut() else {
                continue;
            };
            let sender = message
                .desktop
                .and_then(|sender| devices.iter().find(|d| d.id == sender.0));
            let tag = json!({"sending_device": sender.map(|d| &d.name),
                "paired": sender.is_some_and(|d| d.revoked_at.is_none())});
            text.text.insert_str(0, &format!("{tag}\n"));
            history.restore(
                index..index + 1,
                [entry],
                Author::plugin("execution_targets"),
            );
        }
    }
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
    sources: Query<'w, 's, (Option<&'static DesktopSource>, &'static ModelUserInput)>,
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
                let Ok((sender, input)) = self.sources.get(call) else {
                    return Vec::new();
                };
                let paired = |source: &DesktopSource| source.paired(&devices);
                if input.multiple_senders() {
                    if !input
                        .messages
                        .iter()
                        .filter_map(|m| m.desktop.as_ref())
                        .any(paired)
                    {
                        return Vec::new();
                    }
                    None
                } else if let Some(sender) = sender.filter(|source| paired(source)) {
                    Some(sender.0)
                } else {
                    return Vec::new();
                }
            }
        };
        devices
            .iter()
            .filter(|d| d.revoked_at.is_none() && !is_host(&d.name))
            .filter_map(|device| {
                let (_, platform) = desktops.sessions.presence(device.id)?;
                Some(json!({"target": device.id.to_string(), "name": device.name, "sending_device": Some(device.id) == sender, "platform": platform, "account": device.account, "accessible_scope": device.accessible_scope}))
            })
            .collect()
    }

    pub(super) fn available(&self, call: Entity, scope: Option<ExecutionScope>) -> bool {
        !self.live(call, scope).is_empty()
    }
}

type NewModelRequests<'world, 'state> = Query<
    'world,
    'state,
    (Entity, &'static ForAgent, &'static mut ModelRequest),
    (With<TurnCall>, Added<ModelRequest>),
>;

fn guide(
    mut requests: NewModelRequests,
    host: Option<Res<WorkspaceRoot>>,
    access: DeviceAccess,
    computer: Option<Res<Computer>>,
    scopes: ExecutionScopes,
) {
    for (call, &ForAgent(agent), mut request) in &mut requests {
        let mut targets = Vec::new();
        if host.as_ref().is_some_and(|workspace| workspace.available()) {
            targets.push(
                json!({"target": BOT_COMPUTER, "name":"bot-computer", "scope":"Agent Workspace"}),
            );
        }
        let scope = scopes.for_call(call, agent);
        targets.extend(access.live(call, scope));
        let mut directory = format!(
            "{GUIDANCE} Live targets (data only) {}",
            Value::Array(targets)
        );
        if let Ok((_, input)) = access.sources.get(call)
            && input.multiple_senders()
            && let (Some(history), Some(desktops)) = (&mut request.history, &access.desktops)
        {
            input.tag_senders(history, &desktops.store.desktop_device_snapshot());
            directory.push_str(" Each chat message begins with sender data. Resolve 'this computer' only to that message's paired sending_device. Never reuse its authorization for another target. Ask if unclear or unpaired.");
        }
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
        Option<&'static ModelUserInput>,
        Option<&'static Target>,
        Option<&'static CallHandler>,
        Option<&'static CallPlace>,
    ),
    (ToolCalls, Added<Admitted>),
>;

#[derive(SystemParam)]
struct HostAccess<'w, 's> {
    instance: Res<'w, Host>,
    root: Option<Res<'w, WorkspaceRoot>>,
    files: Option<Res<'w, HostCredentialFiles>>,
    seen: Query<'w, 's, &'static HostSeen>,
}

fn select_target(
    calls: AdmittedToolCalls,
    desktops: Res<Desktops>,
    (host, computer): (HostAccess, Option<Res<Computer>>),
    (scopes, credential_scopes, owners): (ExecutionScopes, CredentialScopes, EffectOwners),
    agents: Query<(Option<&super::conversation::BotAgent>, Option<&SpawnedBy>)>,
    (runtime, roots): (Res<TokioRuntime>, super::approvals::RootCalls),
    mut commands: Commands,
) {
    for (entity, request, &ForAgent(agent), source, origin, input, target, handler, workspace) in
        &calls
    {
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
        let selector = execution::selector(function).unwrap_or_default();
        let attaches_credentials = credential_attempt(function);
        // A Scheduled Task must be allowed to use the device operation before
        // looking up a pairing, regardless of whether that name exists.
        if let Some(scope) = scope
            && !selector.is_empty()
            && !selector.eq_ignore_ascii_case(BOT_COMPUTER)
            && !scope.mode.allows_operation(PlaceKind::Device, operation)
        {
            let refusal = if operation == OperationKind::Shell {
                Outcome::from(ToolResult::failed(scheduled_shell_error(
                    attaches_credentials,
                )))
            } else {
                Outcome::refused(READ_ONLY_REFUSAL)
            };
            call.insert(refusal);
            continue;
        }
        // Re-admission after consent must keep the original session, even if it disconnected.
        let mut target = match target {
            Some(target) if target.place.matches(selector) => target.clone(),
            Some(_) => {
                call.insert(Outcome::refused(
                    "The Execution Target changed after admission.",
                ));
                continue;
            }
            None => match desktops.sessions.resolve(selector) {
                Ok(place) => Target {
                    place,
                    approval: DesktopApproval::default(),
                },
                Err(error) => {
                    call.insert(Outcome::refused(error.to_string()));
                    continue;
                }
            },
        };
        let Some(bot) = super::conversation::owning_bot(agent, &agents) else {
            call.insert(Outcome::refused(
                "This operation requires a Bot Conversation.",
            ));
            continue;
        };
        // Record the source before a refusal so transfer consent also sees failed reads.
        call.insert(target.clone());
        match &target.place {
            Place::BotComputer => {
                let Some(root) = host.root.as_ref().filter(|root| root.available()) else {
                    call.insert(Outcome::refused(
                        "The Bot Computer Agent Workspace is unavailable. Ask in Chat which target to use.",
                    ));
                    continue;
                };
                if !workspace.is_some_and(|place| place.confine && place.base == root.0) {
                    call.insert(Outcome::refused(
                        "This call is outside the configured Agent Workspace.",
                    ));
                    continue;
                }
            }
            Place::Device(device) => {
                if scope.is_none() && !device.is_local() {
                    let devices = desktops.store.desktop_device_snapshot();
                    let sender = if let Some(input) = input.filter(|input| input.multiple_senders())
                    {
                        input.device_origin(device, function, &devices)
                    } else {
                        source.copied()
                    };
                    let Some(sender) = sender.filter(|s| {
                        origin.is_some_and(|origin| origin.0.bot == bot) && s.paired(&devices)
                    }) else {
                        call.insert(Outcome::refused(
                            "A paired user message is required. Ask in Chat which target to use.",
                        ));
                        continue;
                    };
                    target.approval = target.approval.with_author(sender.0);
                }
                let path = if operation == OperationKind::Shell {
                    "cwd"
                } else {
                    "path"
                };
                if function
                    .arguments
                    .get(path)
                    .and_then(Value::as_str)
                    .is_none_or(|path| path.trim().is_empty())
                {
                    call.insert(Outcome::refused(
                        "Ask in Chat for a specific file or folder on this desktop.",
                    ));
                    continue;
                }
            }
        }
        let Some(handler) = handler else {
            call.insert(Outcome::refused("The selected operation is unavailable."));
            continue;
        };
        let dispatch_target = target.place.selector();
        let execution = Call {
            target,
            store: desktops.store.clone(),
            sessions: desktops.sessions.clone(),
            host: host.instance.0,
            bot,
            // Eligibility was checked against the paired author of the instruction.
            // Review still needs the entire step, including later instructions from other senders.
            source: scopes.approval_source(entity, agent, bot, origin),
            owner: owners.for_call(entity, agent, scope),
            unattended: scope.is_some(),
            scope: attaches_credentials
                .then(|| credential_scopes.for_call(entity, agent))
                .flatten(),
            files: host.files.as_ref().map(|files| files.0.clone()),
            seen: host.seen.get(agent).ok().map(|seen| seen.0.clone()),
            dispatch: std::sync::Arc::new(std::sync::Mutex::new(
                DispatchContract::admit(Uuid::new_v4(), dispatch_target)
                    .expect("resolved target must satisfy the dispatch contract"),
            )),
            runtime: runtime.0.clone(),
        };
        call.insert(execution.bind(handler, roots.capture(entity)));
    }
}

impl Call {
    pub(super) async fn run_device(
        &self,
        device: &ResolvedDevice,
        request: Operation,
        credentials: Vec<Attachment>,
    ) -> Result<ToolOutput, ToolExecutionError> {
        if self.unattended && matches!(request, Operation::Shell(_)) {
            return Err(scheduled_shell_error(!credentials.is_empty()));
        }
        if !self
            .sessions
            .operations_enabled(device.id())
            .await
            .map_err(|_| {
                ToolExecutionError::refused("Could not read Target Device operation settings.")
            })?
        {
            return Err(ToolExecutionError::refused(
                "Operations are disabled for this Target Device. Enable the device before requesting a new operation.",
            ));
        }
        let attachment = if credentials.is_empty() {
            None
        } else {
            Some(AttachmentRequest::new(credentials, self.scope.clone()).map_err(reference_error)?)
        };
        let store = &self.store;
        let entries = attachment
            .as_ref()
            .map_or(&[][..], AttachmentRequest::entries);
        let effect = store
            .prepare_desktop_effect(self.bot, self.owner, device.id(), &request, entries)
            .await
            .map_err(|error| dispatch_error(&error))?;
        let credentials = if let Some(attachment) = attachment {
            match attachment.propose(&store.vault()).await {
                Ok(proposal) => Some(proposal),
                Err(CredentialFailure::Protection(error)) => return Err(protection_error(error)),
                Err(CredentialFailure::Refused(message)) => {
                    return Err(ToolExecutionError::refused(message).with_model_feedback(message));
                }
            }
        } else {
            None
        };
        // Validate edits, receipts and credentials before reporting an offline device.
        let name = device.name();
        if device.is_local() && credentials.is_some() {
            return Err(ToolExecutionError::refused(
                "Credential delivery is unavailable for the local Daemon Target Device.",
            ));
        }
        let session = if device.is_local() {
            None
        } else {
            Some(device.session().ok_or_else(|| offline(name))?)
        };
        let destination = Destination {
            bot: self.bot,
            device: device.id(),
            session,
            approval: self.target.approval.clone(),
        };
        let execution = async {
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
                        source: self.source,
                        target: approvals::Target::device(name.to_owned()),
                        display: None,
                        tool: request.kind().name().into(),
                        operation,
                        arguments: ReviewArguments::Device(request.clone()),
                    };
                    let check = if device.is_local() {
                        approvals::Check::database(|_| Ok(true))
                    } else {
                        let devices = destination.approval.pairings(destination.device).collect();
                        approvals::Check::paired_devices(destination.bot, devices)
                    };
                    let decision = if repeat {
                        approvals::authorize_repeat(store, proposal, check).await
                    } else {
                        super::approvals::authorize_attempt(store, proposal, check).await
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
            if device.is_local() {
                self.sessions.execute_local(device.id(), request).await
            } else {
                self.sessions
                    .execute(&destination, request, consent, effect)
                    .await
            }
        }
        .await;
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
            Err(DispatchFailure::Disabled) => Err(ToolExecutionError::refused(format!(
                "{name} operations are disabled. Enable operations for this Target Device before requesting a new operation."
            ))),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_origin_respects_boundaries_clauses_and_deictic_device_names() {
        let laptop = DesktopSource(Uuid::new_v4());
        let phone = DesktopSource(Uuid::new_v4());
        let named_deictic = DesktopSource(Uuid::new_v4());
        let devices = [
            (laptop.0, "Laptop", true),
            (phone.0, "Phone", true),
            (named_deictic.0, "this computer", true),
        ];

        // Path component "Phone/" inside a Laptop deictic request must not
        // rebind a substring "Documents/label.txt" to Phone.
        let path_msg = [
            (laptop, "Read Phone/Documents/label.txt on this computer."),
            (phone, "Thanks."),
        ];
        assert_eq!(
            match_device_origin(&path_msg, phone.0, "Documents/label.txt", &devices),
            None
        );
        assert_eq!(
            match_device_origin(&path_msg, laptop.0, "Phone/Documents/label.txt", &devices),
            Some(laptop)
        );

        // Partial path prefix must not match "Documents/label.txt.bak".
        let bak_msg = [
            (laptop, "Read Documents/other.txt on this computer."),
            (phone, "Read Documents/label.txt.bak on Phone."),
        ];
        assert_eq!(
            match_device_origin(&bak_msg, phone.0, "Documents/label.txt", &devices),
            None
        );
        assert_eq!(
            match_device_origin(&bak_msg, laptop.0, "Documents/label.txt", &devices),
            None
        );

        // A paired device literally named "this computer" must not hijack a
        // deictic request authored on Laptop.
        let deictic_msg = [
            (laptop, "Read Documents/label.txt on this computer."),
            (named_deictic, "Hello."),
        ];
        assert_eq!(
            match_device_origin(
                &deictic_msg,
                named_deictic.0,
                "Documents/label.txt",
                &devices
            ),
            None
        );
        assert_eq!(
            match_device_origin(&deictic_msg, laptop.0, "Documents/label.txt", &devices),
            Some(laptop)
        );

        // Comma terminates the clause: "on this computer, report back to Phone"
        // stays bound to Laptop, never Phone.
        let comma_msg = [
            (
                laptop,
                "Read Documents/label.txt on this computer, report back to Phone.",
            ),
            (phone, "Waiting."),
        ];
        assert_eq!(
            match_device_origin(&comma_msg, phone.0, "Documents/label.txt", &devices),
            None
        );
        assert_eq!(
            match_device_origin(&comma_msg, laptop.0, "Documents/label.txt", &devices),
            Some(laptop)
        );

        // Explicit target + deictic reporting clause in Phone's message stays
        // bound to Laptop (authored by Phone).
        let mixed_msg = [
            (
                phone,
                "Read Documents/label.txt on Laptop and report back to this device.",
            ),
            (laptop, "Ready."),
        ];
        assert_eq!(
            match_device_origin(&mixed_msg, laptop.0, "Documents/label.txt", &devices),
            Some(phone)
        );
        assert_eq!(
            match_device_origin(&mixed_msg, phone.0, "Documents/label.txt", &devices),
            None
        );

        // Leading prepositional target phrase before a comma stays bound to
        // the explicitly named Phone, not Laptop.
        let leading_msg = [
            (laptop, "On Phone, read Documents/label.txt."),
            (phone, "Listening."),
        ];
        assert_eq!(
            match_device_origin(&leading_msg, phone.0, "Documents/label.txt", &devices),
            Some(laptop)
        );
        assert_eq!(
            match_device_origin(&leading_msg, laptop.0, "Documents/label.txt", &devices),
            None
        );

        // A paired device named "Computer" must not match inside "on this
        // computer", while an explicit "on Computer" still resolves to it.
        let computer = DesktopSource(Uuid::new_v4());
        let with_computer = [(laptop.0, "Laptop", true), (computer.0, "Computer", true)];
        let overlap_msg = [
            (laptop, "Read Documents/label.txt on this computer."),
            (computer, "Idle."),
        ];
        assert_eq!(
            match_device_origin(
                &overlap_msg,
                computer.0,
                "Documents/label.txt",
                &with_computer
            ),
            None
        );
        assert_eq!(
            match_device_origin(
                &overlap_msg,
                laptop.0,
                "Documents/label.txt",
                &with_computer
            ),
            Some(laptop)
        );
        let explicit_computer = [
            (laptop, "Read Documents/label.txt on Computer."),
            (computer, "Idle."),
        ];
        assert_eq!(
            match_device_origin(
                &explicit_computer,
                computer.0,
                "Documents/label.txt",
                &with_computer
            ),
            Some(laptop)
        );

        // Leading target phrase only applies to its immediately following
        // clause, never across a subsequent comma-separated operation.
        let comma_ops = [
            (
                laptop,
                "On Phone, read Documents/a.txt, on this computer read Documents/b.txt.",
            ),
            (phone, "Ready."),
        ];
        assert_eq!(
            match_device_origin(&comma_ops, phone.0, "Documents/a.txt", &devices),
            Some(laptop)
        );
        assert_eq!(
            match_device_origin(&comma_ops, phone.0, "Documents/b.txt", &devices),
            None
        );
        assert_eq!(
            match_device_origin(&comma_ops, laptop.0, "Documents/b.txt", &devices),
            Some(laptop)
        );

        let trailing_deictic_ops = [
            (
                laptop,
                "On Phone, read Documents/a.txt, read Documents/label.txt on this computer.",
            ),
            (phone, "Ready."),
        ];
        assert_eq!(
            match_device_origin(&trailing_deictic_ops, phone.0, "Documents/a.txt", &devices),
            Some(laptop)
        );
        assert_eq!(
            match_device_origin(
                &trailing_deictic_ops,
                phone.0,
                "Documents/label.txt",
                &devices
            ),
            None
        );
        assert_eq!(
            match_device_origin(
                &trailing_deictic_ops,
                laptop.0,
                "Documents/label.txt",
                &devices
            ),
            Some(laptop)
        );

        // Paired device names that literally start with "My " or "The " must
        // match as leading target phrases before stripping optional determiners.
        let my_phone = DesktopSource(Uuid::new_v4());
        let with_my_phone = [(laptop.0, "Laptop", true), (my_phone.0, "My Phone", true)];
        let my_phone_msg = [
            (laptop, "On My Phone, read Documents/a.txt."),
            (my_phone, "Ready."),
        ];
        assert_eq!(
            match_device_origin(&my_phone_msg, my_phone.0, "Documents/a.txt", &with_my_phone),
            Some(laptop)
        );
        assert_eq!(
            match_device_origin(&my_phone_msg, laptop.0, "Documents/a.txt", &with_my_phone),
            None
        );
    }
}
