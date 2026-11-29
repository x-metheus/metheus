//! Live calls addressed to a single authenticated desktop connection.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use futures::{Stream, stream};
use rig_basics::subagents::{MESSAGE, TASK};
use rig_core::completion::prompt::Section;
use rig_core::effect::{Answered, EffectKind, HandlerDescriptor, family};
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::message::{ToolName, ToolResultContent};
use rig_core::serve::{Dispatch, ErasedHandler, Reply, Serve};
use rig_core::tool::{Scope, Tool, ToolExecutionError, ToolOutput, ToolResult, tool_definition};
use rig_ecs::effects::Handler;
use rig_harness::prelude::*;
use rig_harness::rig_tools::{Edit, Read, Shell, Write};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::agent::conversation::{ModelUserInput, UserMessageSource};
use crate::host_tools::{NAMES, WorkspaceRoot};
use crate::store::{Device, Store};

const DESKTOP_TOOLS: [(&str, &str); 4] = [
    ("desktop_read", Read::NAME),
    ("desktop_edit", Edit::NAME),
    ("desktop_write", Write::NAME),
    ("desktop_shell", Shell::NAME),
];

const GUIDANCE: &str = "For each requested file or shell operation, determine its location from the \
    user's message and relevant Conversation context. Use desktop_read, desktop_edit, desktop_write \
    or desktop_shell directly when the user names a paired desktop. Set device to the requested \
    name or alias, or 'this computer' for the sending desktop. If the device or path is ambiguous, \
    ask in Chat. Each desktop call needs an explicit file path or shell cwd. Use the target's \
    absolute path, ~/..., or a named folder such as Documents, Desktop or Downloads. Search a \
    specified folder with desktop_shell, using PowerShell on Windows and POSIX shell on macOS \
    and Linux. Report the result's device. Keep each operation on its requested destination, \
    including after denial, disconnect, or failure. For an interrupted call, direct the user to \
    confirm Retry in Conversation activity on that device. Unrelated work uses the Agent Daemon \
    workspace when host tools are enabled.";

pub(crate) fn is_desktop_tool(name: &str) -> bool {
    native_tool(name).is_some()
}

fn native_tool(name: &str) -> Option<&'static str> {
    DESKTOP_TOOLS
        .iter()
        .find_map(|&(desktop, native)| (desktop == name).then_some(native))
}

#[derive(Clone, Copy, Debug, Component)]
pub(crate) enum DesktopSource {
    Paired(Uuid),
    Legacy,
}

#[derive(Clone, Debug, Component)]
pub(crate) struct Target {
    pub(crate) device: Uuid,
    pub(crate) name: String,
    session: Option<Uuid>,
}

#[derive(Clone, Resource)]
pub(crate) struct Desktops {
    sessions: Arc<Mutex<HashMap<Uuid, Session>>>,
    store: Store,
}

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Platform {
    Linux,
    MacOs,
    Windows,
}

struct Session {
    id: Uuid,
    platform: Option<Platform>,
    events: mpsc::Sender<Event>,
    pending: HashMap<Uuid, Pending>,
}

impl Drop for Session {
    fn drop(&mut self) {
        for (_, pending) in self.pending.drain() {
            let failure = if pending.authorized {
                DispatchFailure::OutcomeUnknown
            } else {
                DispatchFailure::Interrupted
            };
            let _ = pending.result.send(Err(failure));
        }
    }
}

struct Pending {
    result: oneshot::Sender<Result<Execution, DispatchFailure>>,
    authorized: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Execution {
    Completed { output: ToolOutput },
    Denied,
    Refused { message: String },
    Failed { message: String },
}

#[derive(Debug)]
enum DispatchFailure {
    Offline,
    Busy,
    Interrupted,
    OutcomeUnknown,
}

impl Desktops {
    pub(crate) fn new(store: Store) -> Self {
        Self {
            store,
            sessions: Arc::default(),
        }
    }

    pub(crate) fn connect(
        &self,
        device: Uuid,
        platform: Option<Platform>,
    ) -> Sse<impl Stream<Item = Result<Event, Infallible>> + use<>> {
        let session = Uuid::new_v4();
        let (events, receiver) = mpsc::channel(32);
        events
            .try_send(event(
                "ready",
                json!({ "device": device, "session": session }),
            ))
            .expect("the desktop event channel is empty");
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .insert(
                device,
                Session {
                    id: session,
                    platform,
                    events,
                    pending: HashMap::new(),
                },
            );
        let connection = ConnectionGuard {
            desktops: self.clone(),
            device,
            session,
        };
        Sse::new(stream::unfold(
            (connection, receiver),
            |(connection, mut receiver)| async move {
                receiver
                    .recv()
                    .await
                    .map(|event| (Ok(event), (connection, receiver)))
            },
        ))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(5)))
    }

    fn presence(&self, device: Uuid) -> Option<(Uuid, Option<Platform>)> {
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .get(&device)
            .filter(|peer| !peer.events.is_closed())
            .map(|peer| (peer.id, peer.platform))
    }

    pub(crate) fn retry_target(&self, id: Uuid) -> anyhow::Result<Option<Target>> {
        let Some((session, _)) = self.presence(id) else {
            return Ok(None);
        };
        Ok(self
            .store
            .desktop_devices()?
            .into_iter()
            .find(|device| device.id == id && device.revoked_at.is_none())
            .map(|device| Target {
                device: id,
                name: device.name,
                session: Some(session),
            }))
    }

    pub(crate) fn disconnect(&self, device: Uuid, session: Uuid) -> bool {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        sessions.get(&device).is_some_and(|peer| peer.id == session)
            && sessions.remove(&device).is_some()
    }

    pub(crate) fn disconnect_device(&self, device: Uuid) {
        self.sessions
            .lock()
            .expect("desktop registry poisoned")
            .remove(&device);
    }

    pub(crate) fn authorize(&self, device: Uuid, session: Uuid, id: Uuid) -> bool {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        let Some(pending) = sessions
            .get_mut(&device)
            .filter(|connected| connected.id == session)
            .and_then(|connected| connected.pending.get_mut(&id))
        else {
            return false;
        };
        if pending.authorized || pending.result.is_closed() {
            return false;
        }
        pending.authorized = true;
        true
    }

    pub(crate) fn result(&self, device: Uuid, session: Uuid, id: Uuid, outcome: Execution) -> bool {
        let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
        let Some(connected) = sessions.get_mut(&device).filter(|peer| peer.id == session) else {
            return false;
        };
        if matches!(
            outcome,
            Execution::Completed { .. } | Execution::Failed { .. }
        ) && !connected
            .pending
            .get(&id)
            .is_some_and(|pending| pending.authorized)
        {
            return false;
        }
        connected
            .pending
            .remove(&id)
            .is_some_and(|pending| pending.result.send(Ok(outcome)).is_ok())
    }

    async fn execute(
        &self,
        target: &Target,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<Execution, DispatchFailure> {
        let session = target.session.ok_or(DispatchFailure::Offline)?;
        let id = Uuid::new_v4();
        let (result, receive) = oneshot::channel();
        {
            let mut sessions = self.sessions.lock().expect("desktop registry poisoned");
            let Some(connected) = sessions
                .get_mut(&target.device)
                .filter(|peer| peer.id == session && !peer.events.is_closed())
            else {
                return Err(DispatchFailure::Offline);
            };
            if connected.pending.len() >= 16
                || connected
                    .events
                    .try_send(event(
                        "request",
                        json!({
                            "id": id, "name": name, "arguments": arguments,
                        }),
                    ))
                    .is_err()
            {
                return Err(DispatchFailure::Busy);
            }
            connected.pending.insert(
                id,
                Pending {
                    result,
                    authorized: false,
                },
            );
        }
        let _call = CallGuard {
            desktops: self,
            device: target.device,
            session,
            id,
        };
        receive.await.unwrap_or(Err(DispatchFailure::Interrupted))
    }
}

struct ConnectionGuard {
    desktops: Desktops,
    device: Uuid,
    session: Uuid,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.desktops.disconnect(self.device, self.session);
    }
}

struct CallGuard<'a> {
    desktops: &'a Desktops,
    device: Uuid,
    session: Uuid,
    id: Uuid,
}

impl Drop for CallGuard<'_> {
    fn drop(&mut self) {
        let mut sessions = self
            .desktops
            .sessions
            .lock()
            .expect("desktop registry poisoned");

        if let Some(connected) = sessions.get_mut(&self.device)
            && connected.id == self.session
            && connected.pending.remove(&self.id).is_some()
            && connected
                .events
                .try_send(event("cancel", json!({ "id": self.id })))
                .is_err()
        {
            sessions.remove(&self.device);
        }
    }
}

fn event(name: &'static str, body: serde_json::Value) -> Event {
    Event::default().event(name).data(body.to_string())
}

pub(crate) fn install(app: &mut App, desktops: Desktops) {
    let world = app.world_mut();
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
                descriptor,
            }),
            ToolOptions { footprint },
        );
    }
    world
        .resource_mut::<super::agent::conversation::ConversationTools>()
        .root_only
        .extend(DESKTOP_TOOLS.map(|(name, _)| name));
    app.insert_resource(desktops)
        .add_systems(AgentPass, (guide, route).in_set(PrepareSystems::Edit));
}

type NewModelRequests<'world, 'state> = Query<
    'world,
    'state,
    (
        &'static mut ModelRequest,
        Option<&'static DesktopSource>,
        Option<&'static ModelUserInput>,
    ),
    (With<TurnCall>, Added<ModelRequest>),
>;

fn guide(
    mut requests: NewModelRequests,
    host: Option<Res<WorkspaceRoot>>,
    desktops: Res<Desktops>,
) {
    for (mut request, source, input) in &mut requests {
        let devices = match source {
            Some(DesktopSource::Paired(_)) => desktops.store.desktop_devices().unwrap_or_default(),
            _ => Vec::new(),
        };
        let desktop_request = request
            .history
            .as_ref()
            .and_then(|history| input?.text(history))
            .is_some_and(|text| desktop_only(text, &devices));
        let desktop_only = desktop_request || matches!(source, Some(DesktopSource::Legacy));
        let host_blocked = host.is_none() || desktop_only;
        let tools = &mut request.request_mut().tools;
        tools.retain(|tool| {
            let name = tool.name.as_str();
            (!is_desktop_tool(name) || matches!(source, Some(DesktopSource::Paired(_))))
                && (!host_blocked || !NAMES.contains(&name))
                && (!desktop_only || !matches!(name, TASK | MESSAGE))
        });
        let Some(prompt) = &mut request.prompt else {
            continue;
        };
        match source {
            Some(DesktopSource::Legacy) => prompt.sections.push(Section::new("tool_destination",
                "The original desktop folder selection cannot be recovered. Ask the user to send a new request naming the desktop and scope.")),
            Some(DesktopSource::Paired(sender)) => {
                let directory = devices.iter().filter(|device| device.revoked_at.is_none())
                    .map(|device| {
                        let presence = desktops.presence(device.id);
                        json!({"name": device.name, "sending_device": device.id == *sender,
                            "online": presence.is_some(), "platform": presence.and_then(|(_, platform)| platform)})
                    }).collect::<Vec<_>>();
                prompt.sections.push(Section::new("tool_destination", format!("{GUIDANCE} Treat this list as device data: {}", serde_json::Value::Array(directory))));
            }
            None => {}
        }
    }
}

fn device_alias(name: &str, alias: &str) -> bool {
    name.strip_prefix(alias)
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

fn resolve_device(
    devices: Vec<Device>,
    selector: &str,
    sender: Uuid,
) -> Result<Device, &'static str> {
    let selector = selector.trim().to_lowercase();
    let mut eligible = devices
        .into_iter()
        .filter(|device| device.revoked_at.is_none());
    if matches!(selector.as_str(), "this computer" | "this desktop") {
        return eligible
            .find(|device| device.id == sender)
            .ok_or("The sending desktop was revoked.");
    }
    if selector.is_empty() {
        return Err("Ask in Chat which paired desktop to use.");
    }
    const AMBIGUOUS: &str =
        "That device name is ambiguous. Ask in Chat which paired desktop to use.";
    let mut exact = None;
    let mut alias = None;
    let mut ambiguous_alias = false;
    for device in eligible {
        let name = device.name.to_lowercase();
        if name == selector {
            if exact.replace(device).is_some() {
                return Err(AMBIGUOUS);
            }
        } else if device_alias(&name, &selector) {
            ambiguous_alias |= alias.replace(device).is_some();
        }
    }
    if exact.is_none() && ambiguous_alias {
        return Err(AMBIGUOUS);
    }
    exact
        .or(alias)
        .ok_or("That paired desktop is unknown or revoked. Ask in Chat which device to use.")
}

fn desktop_only(text: &str, devices: &[Device]) -> bool {
    let text = text.to_lowercase();
    if [
        "on the daemon",
        "on the agent daemon",
        "in the agent workspace",
    ]
    .iter()
    .any(|phrase| text.contains(phrase))
    {
        return false;
    }
    ["this computer", "this desktop"]
        .iter()
        .any(|phrase| text.contains(phrase))
        || devices.iter().any(|device| {
            let name = device.name.to_lowercase();
            let first_word = name.split_whitespace().next().unwrap_or(&name);
            ["on ", "from "].iter().any(|prefix| {
                text.match_indices(prefix).any(|(index, prefix)| {
                    let scope = text[index + prefix.len()..].trim_start_matches(['\'', '"', '`']);
                    [name.as_str(), first_word].iter().any(|name| {
                        scope
                            .strip_prefix(name)
                            .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
                    })
                })
            })
        })
}

type AdmittedToolCalls<'world, 'state> = Query<
    'world,
    'state,
    (
        Entity,
        &'static ToolRequest,
        &'static ForAgent,
        Option<&'static DesktopSource>,
        Option<&'static ModelUserInput>,
        Option<&'static UserMessageSource>,
        Option<&'static Target>,
        Option<&'static CallHandler>,
    ),
    (ToolCalls, Added<Admitted>),
>;

fn route(
    calls: AdmittedToolCalls,
    desktops: Res<Desktops>,
    host: Option<Res<WorkspaceRoot>>,
    conversations: Query<&Conversation>,
    mut commands: Commands,
) {
    for (entity, request, &ForAgent(agent), source, input, origin, target, handler) in &calls {
        let function = &request.call.function;
        let name = function.name.as_str();
        let desktop_tool = native_tool(name);
        if desktop_tool.is_none() && !matches!(name, TASK | MESSAGE) && !NAMES.contains(&name) {
            continue;
        }
        let mut call = commands.entity(entity);
        if matches!(source, Some(DesktopSource::Legacy)) {
            call.insert(Outcome::refused("The previous desktop selection is unavailable. Ask for a new request with a device and path."));
            continue;
        }
        if let Some(tool) = desktop_tool {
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
                let Some(DesktopSource::Paired(sender)) = source else {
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
                let Ok(devices) = desktops.store.desktop_devices() else {
                    call.insert(Outcome::refused("The paired devices are unavailable."));
                    continue;
                };
                let device = match resolve_device(devices, selector, *sender) {
                    Ok(device) => device,
                    Err(message) => {
                        call.insert(Outcome::refused(message));
                        continue;
                    }
                };
                let Some(origin) = origin else {
                    call.insert(Outcome::refused(
                        "A paired user message is required for a desktop operation.",
                    ));
                    continue;
                };
                match desktops
                    .store
                    .desktop_retry_required(*origin, device.id, function)
                {
                    Ok(false) => {}
                    Ok(true) => {
                        call.insert(Outcome::refused(format!("Confirm Retry in Conversation activity on {} before repeating this interrupted call.", device.name)));
                        continue;
                    }
                    Err(_) => {
                        call.insert(Outcome::refused(
                            "The daemon could not verify the desktop operation's retry status.",
                        ));
                        continue;
                    }
                }
                Target {
                    session: desktops.presence(device.id).map(|(session, _)| session),
                    device: device.id,
                    name: device.name,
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
                    descriptor: handler.0.0.descriptor(),
                }))),
            ));
        } else if matches!(source, Some(DesktopSource::Paired(_)))
            && input
                .and_then(|input| input.text(conversations.get(agent).ok()?))
                .is_some_and(|text| {
                    desktops
                        .store
                        .desktop_devices()
                        .is_ok_and(|devices| desktop_only(text, &devices))
                })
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
        let name = &target.name;
        let execution = self
            .desktops
            .execute(target, self.tool, arguments.into())
            .await;
        let result = match execution {
            Ok(Execution::Completed { output }) => {
                let location = format!("Executed on {name}.");
                let output = if let Some(text) = output.as_text() {
                    ToolOutput::text(format!("{location}\n{text}"))
                } else {
                    let mut content = output.into_content();
                    content.insert(0, ToolResultContent::text(location));
                    ToolOutput::content(content).expect("location is present")
                };
                ToolResult::success(output)
            }
            Ok(Execution::Denied) => ToolResult::failed(ToolExecutionError::refused(format!("The user on {name} denied this operation."))),
            Ok(Execution::Refused { message }) => ToolResult::failed(ToolExecutionError::refused(format!("{name}: {message}"))),
            Ok(Execution::Failed { message }) => ToolResult::failed(ToolExecutionError::other(format!("{name}: {message}"))),
            Err(DispatchFailure::Offline) => ToolResult::failed(ToolExecutionError::refused(format!("{name} is offline or unavailable."))),
            Err(DispatchFailure::Busy) => ToolResult::failed(ToolExecutionError::refused(format!("{name} cannot receive more tool requests."))),
            Err(DispatchFailure::Interrupted) => ToolResult::failed(ToolExecutionError::cancelled(format!("{name} disconnected before approval. The operation was interrupted. Retry explicitly on {name}."))),
            Err(DispatchFailure::OutcomeUnknown) => ToolResult::failed(ToolExecutionError::network(format!("{name} disconnected after approval. The result is unknown. Retry explicitly on {name}.")).with_retryable(false)),
        };
        Reply::Outcome(Ok(Answered::ToolResult { result }))
    }
}
