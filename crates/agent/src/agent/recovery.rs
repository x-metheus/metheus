//! Rig lifecycle signals for work that survives only as durable state on restart.

use std::collections::HashMap;

use rig_basics::subagents::{Awaiting, MESSAGE, Request, SpawnedAgent, TASK};
use rig_harness::AppExit;
use rig_harness::prelude::*;
use uuid::Uuid;

use super::Writer;
use super::conversation::BotAgent;
use super::effect_owners::InheritedTurn;
use super::redirect::REDIRECT_WORK;
use super::scheduled_tasks::ActionAttempt;
use metheus_daemon_core::logging::agent_wait;
use metheus_daemon_core::store::{
    Store,
    work::{DelegationId, Report, ReportCoverage, SubagentId, TurnFailure, UserMessageSource},
};

#[derive(Resource)]
pub(super) struct Journal {
    pub(super) store: Store,
    messages: HashMap<RequestId, Delegation>,
}

#[derive(Component, Clone)]
pub(super) struct Delegation {
    bot: Uuid,
    source: Option<UserMessageSource>,
    turn: Uuid,
    request: RequestId,
}

/// The live mapping belongs to the child Rig uses for this Subagent. Keep requests in
/// admission order, independent of when Rig removes them from the parent's Awaiting.
#[derive(Component)]
pub(super) struct Delegations {
    pub(super) id: SubagentId,
    open: Vec<(RequestId, DelegationId)>,
    scheduled_brief: Option<RequestId>,
}

impl Default for Delegations {
    fn default() -> Self {
        Self {
            id: SubagentId(Uuid::new_v4()),
            open: Vec::new(),
            scheduled_brief: None,
        }
    }
}

impl Delegations {
    fn record(&mut self, writer: &Writer, origin: &Delegation) -> bool {
        let request = DelegationId(Uuid::new_v4());
        let report = Report {
            agent: self.id,
            request,
        };
        if let Some(source) = origin.source
            && !writer.0.delegated(source, origin.turn, report)
        {
            return false;
        }
        self.open.push((origin.request.clone(), request));
        true
    }

    /// Rig adds its own brief first. Restore the outstanding user requests after it so
    /// the replacement reports to the same Delegations as the retired attempt.
    pub(super) fn resume(&mut self, awaiting: &mut Awaiting, replacement: &AgentId) {
        self.scheduled_brief = awaiting
            .0
            .iter()
            .rev()
            .find(|request| request.to == *replacement)
            .map(|request| request.id.clone());
        awaiting.0.extend(self.open.iter().map(|(id, _)| Request {
            id: id.clone(),
            to: replacement.clone(),
        }));
    }

    /// A scheduled attempt can finish the Run only after its latest correction.
    pub(super) fn is_current_attempt(&self, author: &Author) -> bool {
        let expected = self
            .open
            .last()
            .map(|(id, _)| id)
            .or(self.scheduled_brief.as_ref());
        expected.is_some() && expected == author.request.as_ref()
    }

    /// A terminal refusal can end an Action before Rig produces a report.
    pub(super) fn finish_pending(&mut self) -> Option<ReportCoverage> {
        self.take_through(self.open.len().checked_sub(1)?)
    }

    /// The caller has matched the sender and its parent. Only that sender's requests
    /// through the named one are retired by Rig 0.47.1.
    pub(super) fn reported(&mut self, author: &Author) -> Option<ReportCoverage> {
        let named = author.request.as_ref()?;
        let index = self.open.iter().rposition(|(id, _)| id == named)?;
        self.take_through(index)
    }

    fn take_through(&mut self, index: usize) -> Option<ReportCoverage> {
        let mut covered = self.open.drain(..=index);
        let (_, request) = covered.next_back()?;
        Some(ReportCoverage {
            named: Report {
                agent: self.id,
                request,
            },
            additional: covered.map(|(_, id)| id).collect(),
        })
    }
}

#[derive(Component)]
pub(super) struct ResolvedDelegations {
    pub(super) coverage: ReportCoverage,
    pub(super) outcome: Result<(), TurnFailure>,
}

#[derive(Component, Default)]
pub(super) struct DeliveredReports(pub(super) Vec<ReportCoverage>);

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

/// Match SubagentsPlugin's request_of for calls made by a model reply.
pub(super) fn request_id(agent: &AgentId, at: CallRef) -> RequestId {
    RequestId(format!("{}:{}", agent.0, at.wire()))
}

impl Journal {
    pub(super) fn discard_bot(&mut self, bot: Uuid) {
        self.messages.retain(|_, origin| origin.bot != bot);
    }

    pub(super) fn prepare_delegation(
        &mut self,
        input: Option<(UserMessageSource, &super::conversation::ModelUserInput)>,
        reports: Option<&DeliveredReports>,
        (bot, agent): (&BotAgent, &AgentId),
        turn: Uuid,
        tool: &ToolRequest,
        place: &InReply,
    ) -> Option<Delegation> {
        let name = tool.call.function.name.as_str();
        if !matches!(name, TASK | MESSAGE | REDIRECT_WORK) {
            return None;
        }
        let source = if name == REDIRECT_WORK {
            let (_, authored) = input?;
            let evidence = tool.call.function.arguments.get("evidence")?.as_str()?;
            Some(authored.authored_evidence(evidence, Some(&self.store))?)
        } else {
            input.map(|(source, _)| source)
        };
        let source = source.or_else(|| {
            let report = reports?.0.last()?;
            match agent_wait("report_source", || {
                self.store.report_source(bot.0, &report.named)
            }) {
                Ok(source) => source,
                Err(_) => {
                    tracing::error!(
                        error_code = "delegation_provenance_failed",
                        "Could not read delegation provenance"
                    );
                    None
                }
            }
        });
        let origin = Delegation {
            bot: bot.0,
            source,
            turn,
            request: request_id(agent, place.at()),
        };
        if matches!(name, MESSAGE | REDIRECT_WORK) {
            self.messages.insert(origin.request.clone(), origin.clone());
        }
        Some(origin)
    }
}

fn on_spawned(
    added: On<Add<SpawnedAgent>>,
    spawns: Query<(&ChildOf, &SpawnedAgent)>,
    origins: Query<&Delegation>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((parent, &SpawnedAgent(child))) = spawns.get(added.entity) else {
        return;
    };
    let Ok(origin) = origins.get(parent.parent()) else {
        return;
    };
    let mut delegations = Delegations::default();
    if delegations.record(&writer, origin) {
        commands.entity(child).insert(delegations);
    } else {
        commands.write_message(AppExit::error());
    }
}

fn on_message(
    added: On<Add<Incoming>>,
    incoming: Query<(&Incoming, &ForAgent)>,
    mut agents: Query<(&mut Delegations, Option<&mut ActionAttempt>)>,
    mut journal: ResMut<Journal>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((message, &ForAgent(target))) = incoming.get(added.entity) else {
        return;
    };
    let (Some(request), Ok((mut delegations, attempt))) =
        (&message.author.request, agents.get_mut(target))
    else {
        return;
    };
    let Some(origin) = journal.messages.remove(request) else {
        return;
    };
    if delegations.record(&writer, &origin) {
        if let Some(mut attempt) = attempt {
            attempt.retain_instruction(message.text());
        }
        commands.entity(target).insert(InheritedTurn(origin.turn));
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
    reports: Query<(&ResolvedDelegations, &ForAgent, Option<&DeliveredIn>)>,
    roots: Query<&BotAgent>,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    let Ok((resolved, &ForAgent(root), turn)) = reports.get(delivered.entity) else {
        return;
    };
    let Ok(&BotAgent(bot)) = roots.get(root) else {
        return;
    };
    let report = resolved.coverage.clone();
    if let Some(&DeliveredIn(turn)) = turn {
        // The Bot can answer successfully even after a failed Subagent.
        commands
            .entity(turn)
            .entry::<DeliveredReports>()
            .or_default()
            .and_modify(move |mut reports| reports.0.push(report));
    } else {
        writer.0.consumed_report(bot, report, resolved.outcome);
    }
}
