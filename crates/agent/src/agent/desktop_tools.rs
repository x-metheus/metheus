//! Agent tool registration, routing, and translation for Target Device calls.

mod routing;
#[cfg(test)]
mod tests;
mod transfer;

use super::bot_computer::{Computer, is_computer_tool};
use bevy_ecs::system::SystemParam;
use metheus_protocol::operation::Operation;
use metheus_protocol::target_device::{CompletedOutput, ContentItem, Execution};
use rig_basics::subagents::{MESSAGE, TASK};
use rig_core::completion::prompt::Section;
use rig_core::effect::{Answered, EffectKind, HandlerDescriptor, family};
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::message::{ImageMediaType, MimeType, ToolFunction, ToolName, ToolResultContent};
use rig_core::serve::{Dispatch, ErasedHandler, Reply, Serve};
use rig_core::tool::{
    Scope, Tool, ToolExecutionError, ToolOutput, ToolResult, decode_args, tool_definition,
};
use rig_ecs::effects::Handler;
use rig_harness::prelude::*;
use rig_harness::rig_tools::{Edit, Read, Shell, Write};
use routing::{Environment, Selection};
use serde_json::{Value, json};
use uuid::Uuid;

use super::AbortOnDrop;
use super::conversation::UserMessageOrigin;
use super::credential_scopes::CredentialScopes;
use super::effect_owners::EffectOwners;
use super::execution;
use super::execution_permissions::ExecutionScopes;
use super::host_tools::WorkspaceRoot;
use super::reply_files::NAME as ATTACH_FILES;
use super::tool_errors::{dispatch_error, protection_error, reference_error};
use metheus_daemon_core::approvals::{self, ReviewArguments, Source};
use metheus_daemon_core::credential_attachments::MAX_ATTACHMENTS;
use metheus_daemon_core::desktop_tools::credentials::{
    AttachmentRequest, CredentialFailure, Proposal, UNAVAILABLE,
};
use metheus_daemon_core::desktop_tools::{
    Consent, DesktopApproval, Destination, DispatchFailure, TargetDevices,
};
use metheus_daemon_core::ephemeral_credentials::CredentialScope;
use metheus_daemon_core::execution_target::{DeviceSession, Place, device_alias, resolve_device};
use metheus_daemon_core::host_tools::NAMES;
use metheus_daemon_core::store::recovery::ReceiptOwner;
use metheus_daemon_core::store::recovery::dispatch::{DispatchError, EffectPermit};
use metheus_daemon_core::store::{Device, Store};

pub(crate) const DESKTOP_SHELL: &str = "desktop_shell";
const DESKTOP_TOOLS: [(&str, &str); 4] = [
    ("desktop_read", Read::NAME),
    ("desktop_edit", Edit::NAME),
    ("desktop_write", Write::NAME),
    (DESKTOP_SHELL, Shell::NAME),
];

const COMPUTER_GUIDANCE: &str = "For unqualified computer work use tool_search for 'computer' first. \
    Use host_tools in the Agent Workspace for files and commands. Only use paired devices when named. \
    Ask in Chat before acting if a device, file or account is ambiguous. Never change targets \
    after refusal, disconnect, unavailability or retry. Transfers need separate approval.";

const READ_ONLY_COMPUTER: &str = "This Scheduled Task is read-only. Use tool_search for Agent Workspace file reads or structured browser inspection of existing pages. Only use approved reads. Do not navigate or change data. Report blocked steps, including Takeover or verification, without switching targets or guessing results.";
const SCHEDULED_COMPUTER: &str = "Use tool_search for Bot Computer operations, including structured browser tools. Keep each step on the target in the saved plan. Each operation and cross-environment transfer needs its own authorization. Never run commands on a paired desktop. Report unavailable, paused or uncertain steps without changing targets or assuming success. For verification, stop and request human help.";

const GUIDANCE: &str = "Route each file or shell operation using the request and Conversation. \
    Use tool_search for paired desktop operations. If the requested desktop is offline, report it. Set device \
    to its name or alias, or 'this computer' ('这台电脑') for the sender. '在 Mac mini 上读取合同' \
    names Mac mini. Give an explicit path or cwd: absolute, ~/..., or a named folder such as \
    Documents, Desktop or Downloads. Search folders with desktop_shell using PowerShell on Windows \
    and POSIX shell on macOS and Linux. Report the device. Keep the destination after denial, \
    disconnect or failure. If an outcome is unknown, verify external state or consult the user in Chat. \
    Only the original Target Device can approve and run a repeat. In mixed requests use the \
    separate Workspace path or command the user gave. In Chinese, separate operations with \
    punctuation and name the Agent Workspace explicitly. Ask in Chat if device, path or scope is unclear or shared.";

const CREDENTIALS: &str = "credentials";
use metheus_daemon_core::activity_problems::DESKTOP_CREDENTIAL_APPROVAL_REQUIRED as UNATTENDED_CODE;
const UNATTENDED: &str = "Credentialed desktop shell commands require approval on the Target Device. Review the Credential Vault in Desktop Settings. Use interactive Chat for a command that needs a desktop credential attachment.";

fn has_attachments(value: &Value) -> bool {
    value.as_array().is_none_or(|entries| !entries.is_empty())
}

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

fn credential_schema() -> Value {
    json!({
        "type": "array", "maxItems": MAX_ATTACHMENTS,
        "description": "Optional Vault or one-time credential fields. The approved command reads the raw contents from the paths in METHEUS_CREDENTIAL_FILE_1, METHEUS_CREDENTIAL_FILE_2, and so on, in the listed order. Each use requires approval on the Target Device over HTTPS. Never put credential values in the command or arguments.",
        "items": {"type": "object", "additionalProperties": false, "required": ["handle", "field"], "properties": {
            "handle": {"type": "string"}, "field": {"type": "string"}
        }}
    })
}

pub(super) fn credential_attempt(function: &ToolFunction) -> bool {
    matches!(
        execution::operation(function.name.as_str()),
        Some((_, metheus_protocol::operation::OperationKind::Shell))
    ) && function
        .arguments
        .get(CREDENTIALS)
        .is_some_and(has_attachments)
}

pub(crate) fn is_desktop_tool(name: &str) -> bool {
    native_tool(name).is_some()
}

pub(super) fn native_tool(name: &str) -> Option<&'static str> {
    DESKTOP_TOOLS
        .iter()
        .find_map(|&(desktop, native)| (desktop == name).then_some(native))
}

#[derive(Clone, Copy, Debug, Component)]
pub(super) struct DesktopSource(pub(super) Uuid);

#[derive(Component, Clone)]
pub(super) struct RoutingInput {
    normalized: std::sync::Arc<str>,
}

impl RoutingInput {
    pub(super) fn new(text: &str) -> Self {
        Self {
            normalized: text.to_lowercase().into(),
        }
    }

    // Explicit Bot Screen destinations survive restarts without an executor.
    // Ordinary deployments keep their existing routing for unqualified requests.
    pub(super) fn routes_computer(&self, computer: Option<&Computer>) -> bool {
        computer.is_some() || names_computer(&self.normalized)
    }

    // Subagents do not receive the paired desktop directory. Keep the
    // parent's restriction even if their generated task omits the target.
    pub(super) fn delegated_tools(&self) -> impl Fn(&&str) -> bool {
        let destination = Selection::new(&self.normalized, &[]).single_environment();
        move |&name| match name {
            _ if is_computer_tool(name) => destination == Some(Environment::Computer),
            _ if NAMES.contains(&name) || name == ATTACH_FILES => {
                destination == Some(Environment::Workspace)
            }
            _ => true,
        }
    }
}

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
    let desktops = Desktops { sessions, store };
    let world = app.world_mut();
    let runtime = world.resource::<TokioRuntime>().0.clone();
    let definitions = [
        tool_definition(&Read::default()),
        tool_definition(&Edit::default()),
        tool_definition(&Write::default()),
        tool_definition(&Shell::default()),
    ];
    for ((name, tool), mut definition) in DESKTOP_TOOLS.into_iter().zip(definitions) {
        definition.name = ToolName::new(name).expect("registered desktop tool name");
        definition.description = if tool == Shell::NAME {
            "Run a PowerShell command on Windows or a POSIX shell command on macOS or Linux in the specified desktop folder.".into()
        } else {
            format!("On a paired desktop, {}", definition.description)
        };
        let properties = &mut definition.parameters["properties"];
        properties["device"] = json!({"type": "string", "description":
            "Paired device name or alias as requested by the user. Use 'this computer' for the sender."});
        let scope = "An absolute desktop path, a ~/ path, or a path starting with a native folder such as Documents.";
        if tool == Shell::NAME {
            properties["cwd"] = json!({"type": "string", "description": scope});
            properties[CREDENTIALS] = credential_schema();
        } else {
            properties["path"]["description"] = json!(scope);
        }
        let required = definition.parameters["required"]
            .as_array_mut()
            .expect("Rig tool has required arguments");
        required.push(json!("device"));
        if tool == "shell" {
            required.push(json!("cwd"));
        }
        let descriptor =
            HandlerDescriptor::tool(name, &definition.description, definition.parameters.clone());
        let footprint = (tool == "read").then_some(Touches::Reads(Scope::Anything));
        world.spawn_tool(
            definition,
            ErasedHandler::new(DesktopCall {
                desktops: desktops.clone(),
                target: None,
                tool,
                scope: None,
                owner: None,
                unattended: false,
                runtime: runtime.clone(),
                descriptor,
            }),
            ToolOptions { footprint },
        );
    }
    use super::tool_discovery::{Loading, Native};
    Native::root_only(
        Loading::Deferred,
        "desktop_read",
        "Read a paired device file",
    )
    .aliases(&["read desktop file", "读取电脑文件", "读取设备文件"])
    .register(app);
    Native::root_only(
        Loading::Deferred,
        "desktop_edit",
        "Edit a paired device file",
    )
    .aliases(&["edit desktop file", "修改电脑文件", "编辑设备文件"])
    .register(app);
    Native::root_only(
        Loading::Deferred,
        "desktop_write",
        "Write a paired device file",
    )
    .aliases(&["write desktop file", "写入电脑文件", "写入设备文件"])
    .register(app);
    Native::root_only(
        Loading::Deferred,
        DESKTOP_SHELL,
        "Run a paired device shell command",
    )
    .aliases(&["run desktop command", "电脑上执行命令", "设备终端"])
    .register(app);
    app.insert_resource(desktops).add_systems(
        AgentPass,
        (guide, route).in_set(super::tool_discovery::Eligibility),
    );
}

type NewModelRequests<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        &'static ForAgent,
        &'static mut ModelRequest,
        Option<&'static DesktopSource>,
        Option<&'static RoutingInput>,
    ),
    (With<TurnCall>, Added<ModelRequest>),
>;

fn guide(
    mut requests: NewModelRequests,
    host: Option<Res<WorkspaceRoot>>,
    desktops: Res<Desktops>,
    computer: Option<Res<Computer>>,
    scopes: ExecutionScopes,
) {
    for (call, &ForAgent(agent), mut request, source, input) in &mut requests {
        let scope = scopes.for_call(call, agent);
        let devices = source
            .map(|_| desktops.store.desktop_device_snapshot())
            .unwrap_or_default();
        let text = input.map_or("", |input| input.normalized.as_ref());
        let desktop_request = (source.is_some()
            && chinese_desktop_selectors(text, &devices).next().is_some())
            || names_desktop(text, &devices);
        let selection = input
            .filter(|input| input.routes_computer(computer.as_deref()))
            .map(|_| Selection::new(text, &devices));
        if let (Some(selected), Some(prompt)) = (&selection, &mut request.prompt) {
            let guidance = if computer.is_none() {
                super::bot_computer::UNAVAILABLE
            } else if selected.allows(Environment::Computer) {
                use metheus_daemon_core::execution_scope::PermissionMode;
                match scope.map(|s| s.mode) {
                    Some(PermissionMode::ReadOnly) => READ_ONLY_COMPUTER,
                    Some(PermissionMode::Normal) => SCHEDULED_COMPUTER,
                    None => COMPUTER_GUIDANCE,
                }
            } else if selected.allows(Environment::Workspace)
                && selected.allows(Environment::Desktop)
            {
                "Keep each paired device and Agent Workspace operation on its own target. Transferring data requires separate approval."
            } else {
                selected.refusal()
            };
            prompt
                .sections
                .push(Section::new("computer_destination", guidance));
        }
        let tools = &mut request.request_mut().tools;
        tools.retain(|tool| {
            let name = tool.name.as_str();
            if is_computer_tool(name) {
                return selection
                    .as_ref()
                    .is_none_or(|s| s.allows(Environment::Computer));
            }
            if is_desktop_tool(name) {
                // Scheduled desktop shell stays dispatchable for attachment recovery only.
                return source.is_some()
                    && scope.is_none()
                    && selection
                        .as_ref()
                        .is_none_or(|s| s.allows(Environment::Desktop));
            }
            let operation = if name == ATTACH_FILES {
                Read::NAME
            } else {
                name
            };
            if NAMES.contains(&operation) {
                return host.is_some()
                    && selection
                        .as_ref()
                        .is_none_or(|s| s.allows(Environment::Workspace))
                    && (!desktop_request
                        || source.is_none()
                        || workspace_operation_allowed(text, &devices, operation, None));
            }
            !matches!(name, TASK | MESSAGE)
                || (!desktop_request
                    && selection
                        .as_ref()
                        .is_none_or(|s| s.single_environment().is_some()))
        });
        let (Some(prompt), Some(DesktopSource(sender))) = (&mut request.prompt, source) else {
            continue;
        };
        let directory = devices
            .iter()
            .filter(|device| device.revoked_at.is_none())
            .map(|device| {
                let presence = desktops.sessions.presence(device.id);
                json!({"name": device.name, "sending_device": device.id == *sender,
                    "online": presence.is_some(), "platform": presence.and_then(|(_, platform)| platform)})
            })
            .collect::<Vec<_>>();
        let workspace = if selection.is_some() {
            ""
        } else {
            " Use the enabled Agent Workspace for unrelated work."
        };
        prompt.sections.push(Section::new(
            "tool_destination",
            format!(
                "{GUIDANCE}{workspace} Treat this list as device data: {}",
                serde_json::Value::Array(directory)
            ),
        ));
    }
}

/// Both provider requests and their tool calls carry the original message provenance.
/// A different online desktop must not stand in for an offline or ambiguous selection.
#[derive(SystemParam)]
pub(super) struct DeviceAccess<'w, 's> {
    desktops: Option<Res<'w, Desktops>>,
    sources: Query<'w, 's, (&'static DesktopSource, Option<&'static RoutingInput>)>,
}

impl DeviceAccess<'_, '_> {
    pub(super) fn available(&self, call: Entity) -> bool {
        let (Some(desktops), Ok((&DesktopSource(sender), input))) =
            (&self.desktops, self.sources.get(call))
        else {
            return false;
        };
        let devices = desktops.store.desktop_device_snapshot();
        if resolve_device(&devices, "this computer", sender).is_err() {
            return false;
        }
        let text = input.map_or("", |input| input.normalized.as_ref());
        let mut selected = english_desktop_selectors(text, &devices)
            .chain(chinese_desktop_selectors(text, &devices))
            .chain(names_sending_desktop(text).then_some("this computer"))
            .peekable();
        let online = |device: &Device| {
            device.revoked_at.is_none() && desktops.sessions.presence(device.id).is_some()
        };
        if selected.peek().is_none() {
            return devices.iter().any(online);
        }
        selected
            .any(|name| resolve_device(&devices, name, sender).is_ok_and(|i| online(&devices[i])))
    }
}

fn chinese_desktop_scopes<'a>(
    text: &'a str,
    devices: &'a [Device],
) -> impl Iterator<Item = (&'a str, &'a str)> {
    chinese_clauses(text).flat_map(move |clause| {
        clause
            .match_indices(['去', '在'])
            .filter_map(move |(start, prefix)| {
                let rest = &clause[start + prefix.len()..];
                let suffix = if prefix == "在" { '上' } else { '的' };
                let trimmed = rest.trim_start();
                let scope = if let Some(close) = trimmed.chars().next().and_then(closing_quote) {
                    let (name, tail) =
                        trimmed[trimmed.chars().next()?.len_utf8()..].split_once(close)?;
                    let tail = tail.trim_start().strip_prefix(suffix)?.trim_start();
                    (name.trim(), tail)
                } else {
                    rest.match_indices(suffix)
                        .filter_map(|(end, _)| {
                            let raw = &rest[..end];
                            let name = raw.trim();
                            let tail = rest[end + suffix.len_utf8()..].trim_start();
                            if name.is_empty() {
                                return None;
                            }
                            let padded = raw.starts_with(char::is_whitespace)
                                && raw.ends_with(char::is_whitespace);
                            let operation = prefix == "在" && chinese_operation(tail).is_some();
                            // Prefer an operation boundary, then the longest equally ranked paired name.
                            if name == "这台电脑" || is_workspace_selector(name) {
                                return Some(((name, tail), (operation, 3, name.len())));
                            }
                            // A paired name can contain the qualifier's suffix.
                            let lower = name.to_lowercase();
                            let rank = devices
                                .iter()
                                .map(|device| {
                                    let paired = device.name.to_lowercase();
                                    if paired == lower {
                                        3
                                    } else if device_alias(&paired, &lower) {
                                        2
                                    } else {
                                        0
                                    }
                                })
                                .max()
                                .unwrap_or_default();
                            let length = if rank > 0 {
                                name.len()
                            } else {
                                rest.len() - end
                            };
                            (rank > 0 || operation || name.is_ascii() || padded)
                                .then_some(((name, tail), (operation, rank, length)))
                        })
                        .max_by_key(|&(_, rank)| rank)?
                        .0
                };
                (!scope.0.is_empty()
                    && !is_workspace_selector(scope.0)
                    && !matches!(scope.0, "bot 电脑" | "bot电脑" | "bot computer"))
                .then_some(scope)
            })
    })
}

fn chinese_desktop_selectors<'a>(
    text: &'a str,
    devices: &'a [Device],
) -> impl Iterator<Item = &'a str> {
    chinese_desktop_scopes(text, devices)
        .map(|(name, _)| name)
        .chain(text.contains("这台电脑").then_some("这台电脑"))
}

fn closing_quote(open: char) -> Option<char> {
    match open {
        '“' => Some('”'),
        '「' => Some('」'),
        '『' => Some('』'),
        '"' | '\'' | '`' => Some(open),
        _ => None,
    }
}

fn chinese_clauses(text: &str) -> impl Iterator<Item = &str> {
    clauses(text, false).map(|(clause, _)| clause)
}

// Keep the separator so a leading location can span commas but stop at
// sentence boundaries. Quoted arguments and file extensions stay intact.
fn clauses(mut text: &str, split_sentences: bool) -> impl Iterator<Item = (&str, Option<char>)> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut quote = None;
        for (index, ch) in text.char_indices() {
            if quote == Some(ch) {
                quote = None;
            } else if quote.is_none() {
                if matches!(ch, '，' | '。' | '；' | '！' | '？' | ',' | ';' | '\n')
                    || (split_sentences
                        && matches!(ch, '.' | '!' | '?')
                        && text[index + 1..].starts_with(char::is_whitespace))
                {
                    let clause = &text[..index];
                    text = &text[index + ch.len_utf8()..];
                    return Some((clause, Some(ch)));
                }
                if ch != '\'' || !text[..index].ends_with(char::is_alphanumeric) {
                    quote = closing_quote(ch);
                }
            }
        }
        Some((std::mem::take(&mut text), None))
    })
}

fn names_computer(text: &str) -> bool {
    [
        "bot computer",
        "bot screen",
        "bot 电脑",
        "bot电脑",
        "bot 屏幕",
        "bot屏幕",
    ]
    .iter()
    .any(|name| text.contains(name))
}

// A leading location governs coordinated actions until an explicit target
// switch. A trailing selector ("read A on X") applies to that action alone.
fn located_clauses<'a>(
    text: &'a str,
    devices: &'a [Device],
) -> impl Iterator<Item = (Option<&'a str>, &'a str)> {
    let mut location = None;
    let mut continued = false;
    clauses(text, true)
        .flat_map(move |(part, separator)| {
            let inherit = continued;
            continued = matches!(separator, Some(',' | '，'));
            operations(part, devices)
                .enumerate()
                .map(move |(index, clause)| (inherit || index > 0, clause))
        })
        .map(move |(inherit, clause)| {
            if !inherit {
                location = None;
            }
            let trimmed = request_body(
                clause
                    .trim()
                    .trim_start_matches("then ")
                    .trim_start_matches("然后")
                    .trim_start_matches('请'),
            );
            if names_desktop(trimmed, devices)
                || names_workspace(trimmed)
                || names_computer(trimmed)
                || chinese_desktop_selectors(trimmed, devices).next().is_some()
            {
                location = (trimmed.starts_with("on ")
                    || trimmed.starts_with("in ")
                    || trimmed.starts_with("from ")
                    || trimmed.starts_with('在')
                    || ENGLISH_SENDING_DESKTOPS.contains(&trimmed)
                    || trimmed == "这台电脑")
                    .then_some(trimmed);
                (None, clause)
            } else {
                (location, clause)
            }
        })
}

fn is_workspace_selector(selector: &str) -> bool {
    selector.eq_ignore_ascii_case("agent workspace") || selector == "工作区"
}

fn chinese_workspace_clause(text: &str) -> Option<(&'static str, &str)> {
    let text = text.trim_start();
    let text = text.strip_prefix("然后").unwrap_or(text).trim_start();
    if let Some(qualified) = text.strip_prefix('在') {
        let qualified = qualified.trim_start();
        if let Some(step) = qualified.strip_prefix("工作区").and_then(chinese_operation) {
            return Some(step);
        }
        let end = qualified.find(['上', '里', '中'])?;
        if is_workspace_selector(qualified[..end].trim()) {
            return chinese_operation(&qualified[end + '上'.len_utf8()..]);
        }
    }
    let (tool, scope) = chinese_operation(text)?;
    Some((tool, scope.strip_prefix("工作区里的")?.trim_start()))
}

fn chinese_operation(text: &str) -> Option<(&'static str, &str)> {
    let text = text.trim_start();
    for (commands, tool) in [
        (&["读取", "查看", "附上"][..], Read::NAME),
        (&["编辑", "修改"][..], Edit::NAME),
        (&["写入", "创建"][..], Write::NAME),
        (&["运行", "执行"][..], Shell::NAME),
    ] {
        if let Some(scope) = commands
            .iter()
            .find_map(|command| text.strip_prefix(command))
        {
            return Some((tool, scope.trim_start()));
        }
    }
    None
}

const ENGLISH_SENDING_DESKTOPS: [&str; 2] = ["this computer", "this desktop"];

fn names_sending_desktop(text: &str) -> bool {
    ENGLISH_SENDING_DESKTOPS
        .iter()
        .any(|phrase| mentions_scope(text, phrase))
}

fn english_desktop_selectors<'a>(
    text: &'a str,
    devices: &'a [Device],
) -> impl Iterator<Item = &'a str> {
    ["on ", "from "].into_iter().flat_map(move |prefix| {
        text.match_indices(prefix)
            .filter_map(move |(index, prefix)| {
                if text[..index].ends_with(char::is_alphanumeric) {
                    return None;
                }
                let scope = &text[index + prefix.len()..];
                let scope = scope
                    .strip_prefix("the ")
                    .or_else(|| scope.strip_prefix("my "))
                    .unwrap_or(scope)
                    .trim_start_matches(['\'', '"', '`']);
                if ENGLISH_SENDING_DESKTOPS.iter().any(|phrase| {
                    scope
                        .strip_prefix(phrase)
                        .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
                }) {
                    return None;
                }
                devices
                    .iter()
                    .filter_map(|device| {
                        let name = device.name.to_lowercase();
                        let alias_ends =
                            name.rmatch_indices(char::is_whitespace).map(|(end, _)| end);
                        std::iter::once(name.len())
                            .chain(alias_ends)
                            .find(|&end| {
                                end > 0
                                    && scope.strip_prefix(&name[..end]).is_some_and(|rest| {
                                        !rest.starts_with(char::is_alphanumeric)
                                    })
                            })
                            .map(|end| &scope[..end])
                    })
                    .max_by_key(|name| name.len())
            })
    })
}

fn names_desktop(text: &str, devices: &[Device]) -> bool {
    names_sending_desktop(text) || english_desktop_selectors(text, devices).next().is_some()
}

fn names_workspace(text: &str) -> bool {
    [
        "on the daemon",
        "on the agent daemon",
        "agent workspace",
        "工作区",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
}

fn request_body(text: &str) -> &str {
    let text = text.trim_start();
    let text = text
        .strip_prefix("could you ")
        .or_else(|| text.strip_prefix("can you "))
        .unwrap_or(text);
    text.strip_prefix("please ").unwrap_or(text).trim_start()
}

fn operation_tool(text: &str) -> Option<&'static str> {
    match request_body(text).split_whitespace().next()? {
        "read" | "list" | "find" | "search" | "open" | "show" | "check" | "inspect" | "print"
        | "count" | "attach" => Some(Read::NAME),
        "edit" | "update" | "append" => Some(Edit::NAME),
        "write" | "create" | "save" => Some(Write::NAME),
        "run" | "delete" | "copy" | "move" | "remove" => Some(Shell::NAME),
        _ => None,
    }
}

fn operations<'a>(mut text: &'a str, devices: &'a [Device]) -> impl Iterator<Item = &'a str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut quote = None;
        for (index, separator) in text.char_indices() {
            let before = &text[..index];
            if quote == Some(separator) {
                quote = None;
            } else if quote.is_none()
                && (matches!(separator, '"' | '`')
                    || separator == '\'' && !before.ends_with(char::is_alphanumeric))
            {
                quote = Some(separator);
            }
            if quote.is_some() || !matches!(separator, ' ' | ',' | '.' | ';' | '\n' | '!' | '?') {
                continue;
            }
            let tail = &text[index + separator.len_utf8()..];
            if matches!(separator, ',' | '.' | '!' | '?') && !tail.starts_with(char::is_whitespace)
            {
                continue;
            }
            let tail = tail.trim_start();
            let next = tail.strip_prefix("and ").unwrap_or(tail);
            let next = next.strip_prefix("then ").unwrap_or(next);
            if separator == ' ' && next.len() == tail.len() {
                continue;
            }
            // A repeated verb can be omitted when each side names its own desktop.
            if operation_tool(next).is_some()
                || (next.len() != tail.len()
                    && (names_sending_desktop(before) || names_sending_desktop(next))
                    && names_desktop(before, devices)
                    && names_desktop(next, devices))
            {
                let operation = before;
                text = next;
                return Some(operation);
            }
        }
        Some(std::mem::take(&mut text))
    })
}

fn mentions_scope(text: &str, scope: &str) -> bool {
    let path_char = |ch: char| ch.is_alphanumeric() || matches!(ch, '/' | '_' | '-');
    text.match_indices(scope).any(|(start, _)| {
        let after = &text[start + scope.len()..];
        !text[..start]
            .trim_end_matches("./")
            .ends_with(|ch| path_char(ch) || ch == '.')
            && !after
                .strip_prefix('.')
                .unwrap_or(after)
                .starts_with(path_char)
    })
}

fn chinese_mentions_scope(clause: &str, devices: &[Device], scope: &str) -> bool {
    mentions_scope(clause, scope)
        || chinese_workspace_clause(clause)
            .or_else(|| chinese_operation(clause))
            .is_some_and(|(_, arguments)| mentions_scope(arguments, scope))
        || chinese_desktop_scopes(clause, devices).any(|(_, operation)| {
            let arguments =
                chinese_operation(operation).map_or(operation, |(_, arguments)| arguments);
            mentions_scope(arguments, scope)
        })
}

fn source_scope(function: &ToolFunction, name: &str) -> Option<String> {
    let argument = match name {
        Shell::NAME => "command",
        Read::NAME | Edit::NAME | Write::NAME => "path",
        _ => return None,
    };
    normalized_scope(function.arguments.get(argument)?.as_str()?)
}

fn normalized_scope(value: &str) -> Option<String> {
    let scope = value
        .trim()
        .trim_start_matches("./")
        .to_lowercase()
        .replace('\\', "/");
    (!scope.is_empty()).then_some(scope)
}

fn sending_desktop_target_allowed(
    text: &str,
    devices: &[Device],
    sender: Uuid,
    target: usize,
    function: &ToolFunction,
    name: &str,
) -> bool {
    let text = text.to_lowercase();
    if !names_sending_desktop(&text)
        && english_desktop_selectors(&text, devices)
            .all(|selector| resolve_device(devices, selector, sender) == Ok(target))
    {
        return true;
    }
    let text = if text.contains('\\') {
        text.replace('\\', "/")
    } else {
        text
    };
    let mut steps = located_clauses(&text, devices).peekable();
    let first = steps.next().unwrap_or_default();
    let matches_target = |location: &str| {
        let mut named = english_desktop_selectors(location, devices).peekable();
        let sender_matches = if names_sending_desktop(location) {
            devices[target].id == sender
        } else {
            named.peek().is_some()
        };
        sender_matches
            && named.all(|selector| resolve_device(devices, selector, sender) == Ok(target))
    };
    if steps.peek().is_none() {
        return matches_target(first.1);
    }
    let Some(scope) = source_scope(function, name) else {
        return false;
    };
    let basename = scope.rsplit('/').next().unwrap_or(&scope);
    let mut matched = false;
    for (location, operation) in std::iter::once(first).chain(steps) {
        if !mentions_scope(operation, &scope) && !mentions_scope(operation, basename) {
            continue;
        }
        if !matches_target(location.unwrap_or(operation)) {
            return false;
        }
        matched = true;
    }
    matched
}

fn chinese_target_allowed(
    text: &str,
    devices: &[Device],
    sender: Uuid,
    target: usize,
    function: &ToolFunction,
    name: &str,
) -> bool {
    let mut names = chinese_desktop_selectors(text, devices);
    let Some(first) = names.next() else {
        return true;
    };
    if !chinese_clauses(text).any(|clause| chinese_workspace_clause(clause).is_some())
        && resolve_device(devices, first, sender) == Ok(target)
        && names.all(|named| resolve_device(devices, named, sender) == Ok(target))
    {
        return true;
    }
    let Some(scope) = source_scope(function, name) else {
        return false;
    };
    let basename = scope.rsplit('/').next().unwrap_or(&scope);
    let mut matched = false;
    for (location, clause) in located_clauses(text, devices) {
        let lower = clause.to_lowercase().replace('\\', "/");
        let exact = chinese_mentions_scope(&lower, devices, &scope);
        if !exact && !chinese_mentions_scope(&lower, devices, basename) {
            continue;
        }
        let mut names = chinese_desktop_selectors(clause, devices)
            .chain(
                location
                    .into_iter()
                    .flat_map(|prefix| chinese_desktop_selectors(prefix, devices)),
            )
            .peekable();
        if chinese_workspace_clause(clause).is_some()
            || names.peek().is_none()
            || !names.all(|named| resolve_device(devices, named, sender) == Ok(target))
        {
            return false;
        }
        matched |= exact;
    }
    matched
}

fn workspace_allowed(text: &str, devices: &[Device], function: &ToolFunction) -> bool {
    let text = text.to_lowercase().replace('\\', "/");
    if chinese_desktop_selectors(&text, devices).next().is_none() && !names_desktop(&text, devices)
    {
        return true;
    }
    let tool = function.name.as_str();
    if tool == ATTACH_FILES {
        return function
            .arguments
            .get("paths")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .all(|path| {
                normalized_scope(path).is_some_and(|scope| {
                    workspace_operation_allowed(&text, devices, Read::NAME, Some(&scope))
                })
            });
    }
    source_scope(function, tool)
        .is_some_and(|scope| workspace_operation_allowed(&text, devices, tool, Some(&scope)))
}

// In a mixed request, discovery needs a separate Workspace operation. Dispatch also
// requires an unambiguous match for the actual path or command in that operation.
fn workspace_operation_allowed(
    text: &str,
    devices: &[Device],
    tool: &str,
    scope: Option<&str>,
) -> bool {
    let mut workspace = false;
    let paths = scope.map(|path| (path, path.rsplit('/').next().unwrap_or(path)));
    if chinese_desktop_selectors(text, devices).next().is_some() {
        for clause in chinese_clauses(text) {
            let workspace_clause = chinese_workspace_clause(clause);
            if paths.is_some_and(|(path, basename)| {
                !chinese_mentions_scope(clause, devices, path)
                    && !chinese_mentions_scope(clause, devices, basename)
            }) {
                continue;
            }
            if let Some((operation, arguments)) = workspace_clause
                && chinese_desktop_selectors(clause, devices).next().is_none()
                && !names_desktop(clause, devices)
            {
                workspace |=
                    operation == tool && scope.is_none_or(|path| mentions_scope(arguments, path));
            } else if scope.is_some() {
                return false;
            }
        }
        return workspace;
    }
    let mut inherited_desktop = false;
    for operation in operations(text, devices) {
        let operation_tool = operation_tool(operation);
        if names_desktop(operation, devices) {
            if paths.is_some_and(|(path, basename)| {
                mentions_scope(operation, path) || mentions_scope(operation, basename)
            }) {
                return false;
            }
            // A desktop qualifier before the first action can scope the clauses that follow.
            inherited_desktop = operation_tool.is_none();
        } else if operation_tool == Some(tool)
            && scope.is_none_or(|path| mentions_scope(operation, path))
        {
            workspace |= !inherited_desktop || names_workspace(operation);
        }
    }
    workspace
}

type AdmittedToolCalls<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        &'static ToolRequest,
        &'static ForAgent,
        Option<&'static DesktopSource>,
        Option<&'static RoutingInput>,
        Option<&'static UserMessageOrigin>,
        Option<&'static Target>,
        Option<&'static CallHandler>,
    ),
    (ToolCalls, Added<Admitted>),
>;

fn route(
    calls: AdmittedToolCalls,
    desktops: Res<Desktops>,
    (host, computer): (Option<Res<WorkspaceRoot>>, Option<Res<Computer>>),
    (scopes, credential_scopes, owners): (ExecutionScopes, CredentialScopes, EffectOwners),
    agents: Query<(Option<&super::conversation::BotAgent>, Option<&SpawnedBy>)>,
    runtime: Res<TokioRuntime>,
    mut commands: Commands,
) {
    for (entity, request, &ForAgent(agent), source, input, origin, target, handler) in &calls {
        let function = &request.call.function;
        let name = function.name.as_str();
        let desktop_tool = native_tool(name);
        if desktop_tool.is_none()
            && !matches!(name, TASK | MESSAGE | ATTACH_FILES)
            && !is_computer_tool(name)
            && !NAMES.contains(&name)
        {
            continue;
        }
        let mut call = commands.entity(entity);
        let text = input.map(|input| input.normalized.as_ref());
        let devices = desktops.store.desktop_device_snapshot();
        let scope = scopes.for_call(entity, agent);
        // Keep refusal ahead of routing and argument checks, including offline devices.
        if desktop_tool == Some(Shell::NAME) && scope.is_some() {
            call.insert(if credential_attempt(function) {
                Outcome::from(ToolResult::failed(scheduled_shell_error(true)))
            } else {
                Outcome::refused(SCHEDULED_SHELL)
            });
            continue;
        }
        if let Some(input) = input.filter(|input| input.routes_computer(computer.as_deref())) {
            let text = &input.normalized;
            let selection = Selection::new(text, &devices);
            if matches!(name, TASK | MESSAGE) {
                if !matches!(
                    selection.single_environment(),
                    Some(Environment::Workspace | Environment::Computer)
                ) {
                    call.insert(Outcome::refused("Keep separate destinations in the original Conversation. Ask in Chat if the target is unclear."));
                }
                continue;
            }
            let destination = if desktop_tool.is_some() {
                Environment::Desktop
            } else if is_computer_tool(name) {
                Environment::Computer
            } else {
                Environment::Workspace
            };
            if !selection.allows(destination) {
                call.insert(Outcome::refused(selection.refusal()));
                continue;
            }
            if !selection.allows_scope(destination, function, &devices) {
                call.insert(Outcome::refused("Keep the requested desktop, Agent Workspace and Bot Computer steps separate. Ask in Chat which file or command belongs to each."));
                continue;
            }
        }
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
        if let Some(tool) = desktop_tool {
            let attaches_credentials = credential_attempt(function);
            let path_argument = if tool == Shell::NAME { "cwd" } else { "path" };
            if function
                .arguments
                .get(path_argument)
                .and_then(serde_json::Value::as_str)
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
                let Some(DesktopSource(sender)) = source else {
                    call.insert(Outcome::refused("A paired desktop must send the request."));
                    continue;
                };
                let Some(selector) = function
                    .arguments
                    .get("device")
                    .and_then(serde_json::Value::as_str)
                else {
                    call.insert(Outcome::refused("Ask in Chat which paired desktop to use."));
                    continue;
                };
                let index = match resolve_device(&devices, selector, *sender) {
                    Ok(index) => index,
                    Err(error) => {
                        call.insert(Outcome::refused(error.to_string()));
                        continue;
                    }
                };
                if text.is_some_and(|text| {
                    !chinese_target_allowed(text, &devices, *sender, index, function, tool)
                        || !sending_desktop_target_allowed(
                            text, &devices, *sender, index, function, tool,
                        )
                }) {
                    call.insert(Outcome::refused("Ask in Chat which paired desktop to use."));
                    continue;
                }
                let device = &devices[index];
                let Some(origin) = origin else {
                    call.insert(Outcome::refused(
                        "A paired user message is required for a desktop operation.",
                    ));
                    continue;
                };
                Target {
                    bot: origin.0.bot,
                    source: scopes.approval_source(entity, agent, origin.0.bot, Some(origin)),
                    device: device.id,
                    session: desktops.sessions.resolve_session(device).ok(),
                    approval: DesktopApproval::default(),
                    name: device.name.clone(),
                }
            };
            let Some(handler) = handler else {
                continue;
            };
            call.insert((
                target.clone(),
                CallHandler(Handler(ErasedHandler::new(DesktopCall {
                    desktops: desktops.clone(),
                    target: Some(target),
                    tool,
                    owner: owners.for_call(entity, agent, scope),
                    unattended: scope.is_some(),
                    scope: attaches_credentials
                        .then(|| credential_scopes.for_call(entity, agent))
                        .flatten(),
                    runtime: runtime.0.clone(),
                    descriptor: handler.0.0.descriptor(),
                }))),
            ));
        } else if source.is_some()
            && text.is_some_and(|text| !workspace_allowed(text, &devices, function))
        {
            call.insert(Outcome::refused("Use the requested desktop directly. Ask in Chat if its device or path is ambiguous."));
        } else if NAMES.contains(&name) && host.is_none() {
            call.insert(Outcome::refused("Daemon-host file and shell tools are disabled. If relevant, ask the user for a paired desktop and path."));
        }
    }
}

struct DesktopCall {
    desktops: Desktops,
    target: Option<Target>,
    tool: &'static str,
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
        let Some(target) = &self.target else {
            return Reply::Outcome(Ok(Answered::ToolResult {
                result: ToolResult::failed(ToolExecutionError::refused(
                    "A paired desktop target is required.",
                )),
            }));
        };
        let Ok(mut arguments) =
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&args)
        else {
            return Reply::Outcome(Ok(Answered::ToolResult {
                result: ToolResult::failed(ToolExecutionError::invalid_args(
                    "invalid desktop tool arguments",
                )),
            }));
        };
        arguments.remove("device");
        let attachment = if self.tool == Shell::NAME {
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
        let request = match self.tool {
            Read::NAME => decode_args(&arguments).map(Operation::Read),
            Edit::NAME => decode_args(&arguments).map(Operation::Edit),
            Write::NAME => decode_args(&arguments).map(Operation::Write),
            Shell::NAME => decode_args(&arguments).map(Operation::Shell),
            _ => unreachable!("registered desktop tool"),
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
            let consent = if let Some(credentials) = credentials {
                Consent::Credentials(credentials)
            } else {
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
                    target: target.into(),
                    display: None,
                    tool: request.kind().name().into(),
                    operation,
                    arguments: ReviewArguments::Device(request.clone()),
                };
                let check =
                    approvals::Check::paired_devices(destination.bot, vec![destination.device]);
                match super::approvals::authorize_attempt(&store, proposal, check).await {
                    Ok(Some(authorization)) => Consent::Ordinary(authorization),
                    Ok(None) => {
                        return Ok(Execution::Refused {
                            message: "The operation was denied or its approval expired.".into(),
                        });
                    }
                    Err(error) => {
                        return Err(DispatchFailure::Guard(DispatchError::storage(error)));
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
    ToolExecutionError::refused(format!("{name} is offline or unavailable."))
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
