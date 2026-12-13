//! A successful observation can inform a later command, edit or write. Hold
//! the destination call before its own approval and dispatch. A grant belongs
//! only to that call, never the turn or a subsequent attempt.
use bevy_tasks::AsyncComputeTaskPool;
use metheus_daemon_core::approvals::{TransferLocation, authorize_transfer};
use rig_core::effect::Answered;
use rig_core::tool::Tool;
use rig_harness::prelude::*;
use rig_harness::rig_tools::{Edit, Read, Shell, Write};
use uuid::Uuid;

use super::{
    AbortOnDrop, Desktops, Environment, Selection, Target, UserMessageOrigin, WINDOWS, native_tool,
};
use crate::agent::bot_computer::{CLICK, TYPE_TEXT, browser, is_application};

#[derive(Clone, PartialEq, Eq)]
enum Location {
    Computer,
    Workspace,
    Desktop(Uuid, String),
}

impl Location {
    fn environment(&self) -> Environment {
        match self {
            Self::Computer => Environment::Computer,
            Self::Workspace => Environment::Workspace,
            Self::Desktop(..) => Environment::Desktop,
        }
    }

    fn display(&self) -> TransferLocation {
        match self {
            Self::Computer => TransferLocation::Computer,
            Self::Workspace => TransferLocation::Workspace,
            Self::Desktop(_, name) => TransferLocation::Device { name: name.clone() },
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Computer => "Bot Computer".into(),
            Self::Workspace => "Agent Workspace".into(),
            Self::Desktop(_, name) => format!("Target Device {name:?}"),
        }
    }

    fn of(name: &str, target: Option<&Target>) -> Option<Self> {
        if super::is_computer_tool(name) {
            Some(Self::Computer)
        } else if native_tool(name).is_some() {
            let target = target?;
            Some(Self::Desktop(
                target.destination.device,
                target.name.clone(),
            ))
        } else if super::NAMES.contains(&name) {
            Some(Self::Workspace)
        } else {
            None
        }
    }
}

#[derive(Component, Default)]
struct Sources {
    observed: Vec<Location>,
    failed: Vec<Location>,
    desktop_command_observed: bool,
}

#[derive(Component)]
struct Approved;

pub(super) fn install(app: &mut App) {
    app.register_required_components::<Turn, Sources>()
        .add_observer(observed)
        .add_systems(AgentPass, gate.in_set(GateSystems::After))
        .add_observer(answered);
}

fn observed(
    added: On<Add<Outcome>>,
    calls: Query<(&Outcome, &ToolRequest, &CallOf, Option<&Target>)>,
    mut turns: Query<&mut Sources>,
) {
    let Ok((Outcome(Ok(Answered::ToolResult { result })), request, &CallOf(turn), target)) =
        calls.get(added.entity)
    else {
        return;
    };
    let name = request.call.function.name.as_str();
    if (is_application(name)
        || browser::contains(name)
        || matches!(
            native_tool(name)
                .or_else(|| super::computer_operation(name))
                .unwrap_or(name),
            WINDOWS | Read::NAME | Shell::NAME
        ))
        && let Some(source) = Location::of(name, target)
        && let Ok(mut sources) = turns.get_mut(turn)
    {
        if result.is_success() {
            sources.desktop_command_observed |= native_tool(name) == Some(Shell::NAME);
            sources.failed.retain(|entry| entry != &source);
            if !sources.observed.contains(&source) {
                sources.observed.push(source);
            }
        } else if !sources.failed.contains(&source) {
            sources.failed.push(source);
        }
    }
}

struct Answer {
    approved: bool,
    destination: String,
}

type Sinks<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static ToolRequest,
        &'static CallOf,
        &'static ForAgent,
        Option<&'static Target>,
        &'static mut Decision,
        Option<&'static super::RoutingInput>,
    ),
    (
        ReadyToStart,
        Without<Approved>,
        Or<(With<UserMessageOrigin>, With<super::RoutingInput>)>,
    ),
>;

// A failed read has no payload. Only accept a literal explicitly assigned to
// this workspace path, never arbitrary text mentioned elsewhere in the turn.
fn independent_workspace_write(
    input: &super::RoutingInput,
    function: &rig_core::message::ToolFunction,
    devices: &[super::Device],
) -> bool {
    let (Some(content), Some(path)) = (
        function.arguments.get("content").and_then(|v| v.as_str()),
        function.arguments.get("path").and_then(|v| v.as_str()),
    ) else {
        return false;
    };
    super::chinese_clauses(&input.original)
        .flat_map(|part| super::operations(part, devices))
        .any(|step| {
            let step = step.trim();
            let step = step.strip_prefix("then ").unwrap_or(step);
            let lower = step.to_lowercase();
            if !super::names_workspace(&lower) || super::names_desktop(&lower, devices) {
                return false;
            }
            let Some((verb, arguments)) = step.split_once(' ') else {
                return false;
            };
            verb.eq_ignore_ascii_case("write")
                && [content, &format!("\"{content}\""), &format!("“{content}”")]
                    .iter()
                    .any(|literal| {
                        arguments
                            .strip_prefix(*literal)
                            .and_then(|tail| tail.strip_prefix(" to "))
                            .and_then(|tail| tail.strip_prefix(path))
                            .is_some_and(|tail| tail.is_empty() || tail.starts_with(' '))
                    })
        })
}

// On an ordinary daemon a separately specified workspace step can be
// independent of a desktop observation. Match the whole instruction, including
// the destination and every data-bearing argument, never a quoted substring.
fn literal_workspace_step(
    input: &super::RoutingInput,
    function: &rig_core::message::ToolFunction,
    devices: &[super::Device],
) -> bool {
    let field = |name: &str| {
        function
            .arguments
            .get(name)
            .and_then(|value| value.as_str())
    };
    let (verb, value, suffix) = match function.name.as_str() {
        Write::NAME => {
            let (Some(content), Some(path)) = (field("content"), field("path")) else {
                return false;
            };
            ("write", content, format!(" to {path}"))
        }
        Shell::NAME if function.arguments.keys().all(|key| key == "command") => {
            let Some(command) = field("command") else {
                return false;
            };
            ("run", command, String::new())
        }
        _ => return false,
    };
    super::chinese_clauses(&input.original)
        .flat_map(|part| super::operations(part, devices))
        .any(|step| {
            let step = step.trim();
            let step = step.strip_prefix("then ").unwrap_or(step);
            if let Some((action, args)) = super::chinese_workspace_clause(step) {
                if action != function.name.as_str()
                    || super::chinese_desktop_selectors(step, devices)
                        .next()
                        .is_some()
                    || super::names_desktop(&step.to_lowercase(), devices)
                {
                    return false;
                }
                return [
                    value,
                    &format!("\"{value}\""),
                    &format!("“{value}”"),
                    &format!("`{value}`"),
                ]
                .into_iter()
                .any(|literal| {
                    let Some(rest) = args.strip_prefix(literal) else {
                        return false;
                    };
                    match action {
                        Shell::NAME => rest.is_empty(),
                        Write::NAME => rest
                            .trim_start()
                            .strip_prefix('到')
                            .is_some_and(|path| Some(path.trim_start()) == field("path")),
                        _ => false,
                    }
                });
            }
            let Some((action, args)) = step.split_once(' ') else {
                return false;
            };
            if !action.eq_ignore_ascii_case(verb)
                || super::names_desktop(&step.to_lowercase(), devices)
            {
                return false;
            }
            [value, &format!("\"{value}\""), &format!("`{value}`")]
                .iter()
                .any(|literal| {
                    args.strip_prefix(*literal)
                        .and_then(|rest| rest.strip_prefix(&suffix))
                        .is_some_and(|rest| {
                            matches!(
                                rest.trim_end_matches('.').to_ascii_lowercase().as_str(),
                                " in the agent workspace"
                                    | " in the agent workspace regardless of the read result"
                            )
                        })
                })
        })
}

fn gate(
    mut calls: Sinks,
    turns: Query<&Sources>,
    agents: Query<(
        Option<&crate::agent::conversation::BotAgent>,
        Option<&SpawnedBy>,
    )>,
    desktops: Res<Desktops>,
    computer: Option<Res<super::Computer>>,
    (runtime, wake): (Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    for (call, request, &CallOf(turn), &ForAgent(agent), target, mut decision, input) in &mut calls
    {
        let function = &request.call.function;
        let name = function.name.as_str();
        let operation = native_tool(name)
            .or_else(|| super::computer_operation(name))
            .unwrap_or(name);
        if decision.is_decided()
            || !(browser::sends(name)
                || matches!(
                    operation,
                    Write::NAME | Edit::NAME | Shell::NAME | TYPE_TEXT | CLICK
                ))
        {
            continue;
        }
        let Some(destination) = Location::of(name, target) else {
            continue;
        };
        let Ok(sources) = turns.get(turn) else {
            continue;
        };
        // Failed sources stay fenced even if a prior observation succeeded.
        if let Some(failed) = sources.failed.iter().find(|source| **source != destination) {
            if destination == Location::Workspace
                && operation == Write::NAME
                && sources.observed.iter().all(|source| *source == destination)
                && input.is_some_and(|input| {
                    independent_workspace_write(
                        input,
                        function,
                        &desktops.store.desktop_device_snapshot(),
                    )
                })
            {
                continue;
            }
            decision.decide(Decider::plugin("transfer"), Outcome::refused(format!(
                "Cannot transfer from {} after a failed operation. Verify the source before continuing.", failed.label()
            )));
            continue;
        }
        let from: Vec<_> = sources
            .observed
            .iter()
            .filter(|source| **source != destination)
            .collect();
        if from.is_empty() {
            // In particular, a restarted turn cannot supply the previous turn's
            // data by guessing, or reuse its previous approval.
            if computer.is_some()
                && let Some(input) = input
                && Selection::new(&input.normalized, &desktops.store.desktop_device_snapshot())
                    .requires_source(destination.environment())
            {
                decision.decide(Decider::plugin("transfer"), Outcome::refused(
                    "Verify the requested source before transferring data to another environment."
                ));
            }
            continue;
        }
        if computer.is_none()
            && !sources.desktop_command_observed
            && destination == Location::Workspace
            && matches!(from.as_slice(), [Location::Desktop(..)])
            && input.is_some_and(|input| {
                literal_workspace_step(input, function, &desktops.store.desktop_device_snapshot())
            })
        {
            continue;
        }
        let devices = from
            .iter()
            .copied()
            .chain([&destination])
            .filter_map(|location| match location {
                Location::Desktop(id, _) => Some(*id),
                _ => None,
            })
            .collect();
        let sources = from.iter().map(|source| source.display()).collect();
        let target = destination.display();
        let destination = destination.label();
        let labels = from.iter().map(|source| source.label()).collect::<Vec<_>>();
        let route = format!("{} → {destination}", labels.join(", "));
        let path = if operation == Shell::NAME {
            "cwd"
        } else {
            "path"
        };
        let description = match function
            .arguments
            .get(path)
            .and_then(|value| value.as_str())
        {
            Some(path) => format!("{name} {path}"),
            None => name.to_owned(),
        };
        // Show the destination origin without disclosing the form value or URL query.
        let description = if browser::sends(name)
            && let Some(url) = function.arguments.get("url").and_then(|v| v.as_str())
            && let Ok(url) = url::Url::parse(url)
        {
            format!("{description} ({})", url.origin().ascii_serialization())
        } else {
            description
        };
        // Scheduled Actions have a saved route but no interactive message.
        let Some(bot) = crate::agent::conversation::owning_bot(agent, &agents) else {
            decision.decide(
                Decider::plugin("transfer"),
                Outcome::refused("Cannot verify the Bot for this transfer."),
            );
            continue;
        };
        let store = desktops.store.clone();
        let job = runtime.0.spawn(async move {
            authorize_transfer(&store, bot, route, description, devices, sources, target)
                .await
                .unwrap_or(false)
        });
        let abort = AbortOnDrop(job.abort_handle());
        commands.spawn((
            HoldOf(call),
            Running::spawn(AsyncComputeTaskPool::get(), &wake, async move {
                let _abort = abort;
                Answer {
                    approved: job.await.unwrap_or(false),
                    destination,
                }
            }),
        ));
    }
}

fn answered(
    ready: On<Add<Done<Answer>>>,
    answers: Query<(&HoldOf, &Done<Answer>)>,
    mut calls: Query<&mut Decision, Without<Outcome>>,
    mut commands: Commands,
) {
    let Ok((&HoldOf(call), Done(answer))) = answers.get(ready.entity) else {
        return;
    };
    if let Ok(mut decision) = calls.get_mut(call) {
        if answer.approved {
            commands.entity(call).insert(Approved);
        } else {
            decision.decide(
                Decider::Person,
                Outcome::refused(format!(
                    "Transfer to {} denied or stale. Do not change destinations.",
                    answer.destination
                )),
            );
        }
    }
    commands.entity(ready.entity).despawn();
}
