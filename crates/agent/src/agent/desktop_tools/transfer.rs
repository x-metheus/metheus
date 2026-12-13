//! Each turn records actual observations. A change of destination needs
//! consent for that call only, before its own approval and dispatch.
use bevy_tasks::AsyncComputeTaskPool;
use metheus_daemon_core::approvals::{TransferLocation, authorize_transfer};
use metheus_protocol::operation::OperationKind;
use rig_core::effect::Answered;
use rig_harness::prelude::*;
use uuid::Uuid;

use super::{AbortOnDrop, Desktops, Target};
use crate::agent::{bot_computer, execution};

// A browser or screen observation can contain signed-in data. Moving it to
// the host workspace (including a shell command) still crosses a boundary.
#[derive(Clone, PartialEq, Eq)]
enum Location {
    Computer,
    Workspace,
    Desktop(Uuid, String),
}

impl Location {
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

    fn of(request: &ToolRequest, target: Option<&Target>) -> Option<Self> {
        let function = &request.call.function;
        let name = function.name.as_str();
        if bot_computer::observes(name) {
            return Some(Self::Computer);
        }
        if let Some(target) = target {
            return Some(Self::Desktop(target.device, target.name.clone()));
        }
        // A refused or unresolved device request never observed the workspace.
        execution::operation(name)?;
        metheus_daemon_core::execution_target::is_host(execution::selector(function)?)
            .then_some(Self::Workspace)
    }
}

#[derive(Component, Default)]
struct Sources {
    observed: Vec<Location>,
    failed: Vec<Location>,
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
    let Ok((outcome, request, &CallOf(turn), target)) = calls.get(added.entity) else {
        return;
    };
    let name = request.call.function.name.as_str();
    let operation = execution::operation(name);
    if !bot_computer::observes(name)
        && !matches!(operation, Some(OperationKind::Read | OperationKind::Shell))
    {
        return;
    }
    let (Some(source), Ok(mut sources)) = (Location::of(request, target), turns.get_mut(turn))
    else {
        return;
    };
    if let Ok(Answered::ToolResult { result }) = &outcome.0
        && result.is_success()
        && (operation != Some(OperationKind::Shell)
            || result
                .output()
                .as_text()
                .and_then(|text| rig_harness::rig_tools::split_status(text).1)
                .is_none_or(|status| status == "[exit code 0]"))
    {
        sources.failed.retain(|entry| entry != &source);
        if !sources.observed.contains(&source) {
            sources.observed.push(source);
        }
    } else if !sources.failed.contains(&source) {
        sources.failed.push(source);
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
    ),
    (ReadyToStart, Without<Approved>),
>;

fn gate(
    mut calls: Sinks,
    turns: Query<&Sources>,
    agents: Query<(
        Option<&crate::agent::conversation::BotAgent>,
        Option<&SpawnedBy>,
    )>,
    desktops: Res<Desktops>,
    (runtime, wake): (Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    for (call, request, &CallOf(turn), &ForAgent(agent), target, mut decision) in &mut calls {
        let function = &request.call.function;
        let name = function.name.as_str();
        let operation = execution::operation(name);
        if decision.is_decided()
            || !(bot_computer::sends_data(name)
                || matches!(
                    operation,
                    Some(OperationKind::Write | OperationKind::Edit | OperationKind::Shell)
                ))
        {
            continue;
        }
        let Some(destination) = Location::of(request, target) else {
            continue;
        };
        let Ok(sources) = turns.get(turn) else {
            continue;
        };
        // A failed observation supersedes any earlier success at the same
        // source. Only a successful observation there can clear the failure.
        if let Some(failed) = sources.failed.iter().find(|source| **source != destination) {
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
        let path = if operation == Some(OperationKind::Shell) {
            "cwd"
        } else {
            "path"
        };
        let label = operation.map(OperationKind::name).unwrap_or(name);
        let description = match function
            .arguments
            .get(path)
            .and_then(|value| value.as_str())
        {
            Some(path) => format!("{label} {path}"),
            None => label.to_owned(),
        };
        // Show the destination origin without disclosing the form value or URL query.
        let description = if bot_computer::sends_data(name)
            && let Some(url) = function.arguments.get("url").and_then(|v| v.as_str())
            && let Ok(url) = url::Url::parse(url)
        {
            format!("{description} ({})", url.origin().ascii_serialization())
        } else {
            description
        };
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
