//! Rig lifecycle signals for work that survives only as durable state on restart.

use std::collections::HashMap;

use rig_basics::subagents::{MESSAGE, Report as RigReport, SpawnedAgent, TASK};
use rig_harness::AppExit;
use rig_harness::prelude::*;
use uuid::Uuid;

use super::conversation::BotAgent;
use super::effect_owners::InheritedTurn;
use super::redirect::REDIRECT_WORK;
use crate::conversation_writer::ConversationWriter;
use crate::logging::agent_wait;
use crate::store::{
    Store,
    work::{Report, UserMessageSource},
};

#[derive(Resource)]
pub(super) struct Journal {
    pub(super) store: Store,
    messages: HashMap<String, (UserMessageSource, Uuid)>,
}

#[derive(Component)]
pub(super) struct Delegation {
    source: UserMessageSource,
    turn: Uuid,
    request: String,
}

#[derive(Component, Default)]
pub(super) struct DeliveredReports(pub(super) Vec<Report>);

pub(super) fn register(app: &mut App, store: &Store) {
    app.insert_resource(Journal {
        store: store.clone(),
        messages: HashMap::new(),
    })
    .add_observer(on_spawned)
    .add_observer(on_message)
    .add_observer(on_tool_settled)
    .add_observer(on_report);
}

impl Journal {
    pub(super) fn discard_bot(&mut self, bot: Uuid) {
        self.messages.retain(|_, (source, _)| source.bot != bot);
    }

    pub(super) fn prepare_delegation(
        &mut self,
        source: Option<UserMessageSource>,
        reports: Option<&DeliveredReports>,
        bot: Uuid,
        turn: Uuid,
        tool: &ToolRequest,
        place: &InReply,
    ) -> Option<Delegation> {
        let name = tool.call.function.name.as_str();
        if !matches!(name, TASK | MESSAGE | REDIRECT_WORK) {
            return None;
        }
        let source = source.or_else(|| {
            let report = reports?.0.last()?;
            match agent_wait("report_source", || self.store.report_source(bot, report)) {
                Ok(source) => source,
                Err(_) => {
                    tracing::error!(
                        error_code = "delegation_provenance_failed",
                        "Could not read delegation provenance"
                    );
                    None
                }
            }
        })?;
        // This is the request identifier used by SubagentsPlugin::task and ::message.
        let request = format!("{bot}:{}", place.at().wire());
        if matches!(name, MESSAGE | REDIRECT_WORK) {
            self.messages.insert(request.clone(), (source, turn));
        }
        Some(Delegation {
            source,
            turn,
            request,
        })
    }
}

fn on_spawned(
    added: On<Add<SpawnedAgent>>,
    spawns: Query<(&ChildOf, &SpawnedAgent)>,
    origins: Query<&Delegation>,
    agents: Query<&AgentId>,
    writer: Res<ConversationWriter>,
    mut commands: Commands,
) {
    let Ok((parent, &SpawnedAgent(child))) = spawns.get(added.entity) else {
        return;
    };
    let (Ok(origin), Ok(agent)) = (origins.get(parent.parent()), agents.get(child)) else {
        return;
    };
    if !writer.delegated(
        origin.source,
        origin.turn,
        Report {
            request: origin.request.clone(),
            agent: agent.0.clone(),
        },
    ) {
        commands.write_message(AppExit::error());
    }
}

fn on_message(
    added: On<Add<Incoming>>,
    incoming: Query<(&Incoming, &ForAgent)>,
    agents: Query<&AgentId, Without<BotAgent>>,
    mut journal: ResMut<Journal>,
    writer: Res<ConversationWriter>,
    mut commands: Commands,
) {
    let Ok((message, &ForAgent(target))) = incoming.get(added.entity) else {
        return;
    };
    let (Some(request), Ok(agent)) = (&message.author.request, agents.get(target)) else {
        return;
    };
    let Some((source, turn)) = journal.messages.remove(&request.0) else {
        return;
    };
    if writer.delegated(
        source,
        turn,
        Report {
            request: request.0.clone(),
            agent: agent.0.clone(),
        },
    ) {
        commands.entity(target).insert(InheritedTurn(turn));
    } else {
        commands
            .entity(added.entity)
            .try_insert_if_new(Outcome::refused("work could not be stored"));
        commands.write_message(AppExit::error());
    }
}

fn on_tool_settled(
    added: On<Add<Settled>>,
    calls: Query<&Delegation>,
    mut journal: ResMut<Journal>,
) {
    if let Ok(origin) = calls.get(added.entity) {
        journal.messages.remove(&origin.request);
    }
}

fn on_report(
    delivered: On<Add<DeliveredAs>>,
    reports: Query<(&Incoming, &ForAgent, Option<&DeliveredIn>), With<RigReport>>,
    roots: Query<&BotAgent>,
    writer: Res<ConversationWriter>,
    mut commands: Commands,
) {
    let Ok((incoming, &ForAgent(root), turn)) = reports.get(delivered.entity) else {
        return;
    };
    let (Some(agent), Some(request), Ok(&BotAgent(bot))) = (
        &incoming.author.from,
        &incoming.author.request,
        roots.get(root),
    ) else {
        return;
    };
    let report = Report {
        request: request.0.clone(),
        agent: agent.clone(),
    };
    if let Some(&DeliveredIn(turn)) = turn {
        commands
            .entity(turn)
            .entry::<DeliveredReports>()
            .or_default()
            .and_modify(|mut reports| reports.0.push(report));
    } else {
        writer.consumed_report(bot, report);
    }
}
