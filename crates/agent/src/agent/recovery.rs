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
    open: Vec<OpenDelegation>,
    scheduled_brief: Option<RequestId>,
}

struct OpenDelegation {
    request: RequestId,
    durable: DelegationId,
    // Work can be rebound to a later report Turn. Keep the creating Turn
    // alongside the exact request admitted by the writer.
    created_by: Uuid,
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
        self.open.push(OpenDelegation {
            request: origin.request.clone(),
            durable: request,
            created_by: origin.turn,
        });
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
        awaiting.0.extend(self.open.iter().map(|open| Request {
            id: open.request.clone(),
            to: replacement.clone(),
        }));
    }

    /// A scheduled attempt can finish the Run only after its latest correction.
    pub(super) fn is_current_attempt(&self, author: &Author) -> bool {
        let expected = self
            .open
            .last()
            .map(|open| &open.request)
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
        self.reported_for(author, None)
            .map(|(coverage, _)| coverage)
    }

    /// Test the same prefix we retire, including all additional requests.
    pub(super) fn reported_for(
        &mut self,
        author: &Author,
        turn: Option<Uuid>,
    ) -> Option<(ReportCoverage, bool)> {
        let named = author.request.as_ref()?;
        let index = self.open.iter().rposition(|open| &open.request == named)?;
        let current = self.open[..=index]
            .iter()
            .any(|open| Some(open.created_by) == turn);
        Some((self.take_through(index)?, current))
    }

    fn take_through(&mut self, index: usize) -> Option<ReportCoverage> {
        let mut covered = self.open.drain(..=index);
        let request = covered.next_back()?.durable;
        Some(ReportCoverage {
            named: Report {
                agent: self.id,
                request,
            },
            additional: covered.map(|open| open.durable).collect(),
        })
    }
}

#[test]
fn additional_requests_confer_relevance_but_later_requests_do_not() {
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let third = Uuid::new_v4();
    let mut delegations = Delegations::default();
    let mut record = |request: &str, created_by| {
        let durable = DelegationId(Uuid::new_v4());
        delegations.open.push(OpenDelegation {
            request: RequestId(request.into()),
            durable,
            created_by,
        });
        durable
    };
    let earlier = record("earlier", first);
    let named = record("named", second);
    let unrelated = record("unrelated", second);
    let later = record("later", third);
    let report = |id: &str| Author::agent("child", Some(RequestId(id.into())));
    let (coverage, relevant) = delegations
        .reported_for(&report("named"), Some(first))
        .unwrap();
    assert!(relevant);
    assert_eq!(coverage.named.request, named);
    assert_eq!(coverage.additional, [earlier]);
    let (coverage, relevant) = delegations
        .reported_for(&report("unrelated"), Some(third))
        .unwrap();
    assert!(!relevant);
    assert_eq!(coverage.named.request, unrelated);
    assert!(coverage.additional.is_empty());
    assert_eq!(delegations.finish_pending().unwrap().named.request, later);
}

#[derive(Component)]
pub(super) struct ResolvedDelegations {
    pub(super) coverage: ReportCoverage,
    pub(super) outcome: Result<(), TurnFailure>,
}

#[derive(Component, Default)]
pub(super) struct DeliveredReports(pub(super) Vec<ReportCoverage>);

#[tokio::test(start_paused = true)]
async fn coalesced_reports_settle_in_the_turn_without_a_direct_consume() {
    use super::conversation::{scheduler, tests::frames::Frames};
    use metheus_daemon_core::conversation_writer;

    let mut rig = Frames::new();
    let root = rig.root;
    let (writer, writes) = conversation_writer::channel();
    rig.app
        .insert_resource(Writer(writer))
        .add_observer(on_report);
    scheduler::install_reports(&mut rig.app);
    let mut originals = Vec::new();
    // A stopped-agent note alone is consumed directly. With a report it
    // must join the same turn even when the note arrived first.
    for (sender, mode, outcome) in [
        ("stopped", DeliveryMode::Inform, Err(TurnFailure::BotFailed)),
        ("completed", DeliveryMode::Steer, Ok(())),
    ] {
        let coverage = ReportCoverage {
            named: Report {
                agent: SubagentId(Uuid::new_v4()),
                request: DelegationId(Uuid::new_v4()),
            },
            additional: vec![DelegationId(Uuid::new_v4())],
        };
        originals.push(coverage.clone());
        let author = Author::agent(sender, Some(RequestId(sender.into())));
        let report = rig
            .world()
            .spawn((
                ForAgent(root),
                Incoming::new(sender, mode).with_author(author),
                ResolvedDelegations { coverage, outcome },
            ))
            .id();
        scheduler::defer_report(rig.world(), root, report);
    }
    rig.app.update();
    tokio::time::advance(std::time::Duration::from_secs(3)).await;
    rig.app.update();
    let turn = rig.world().get::<ActiveTurn>(root).unwrap().turn();
    let reports = &rig.world().get::<DeliveredReports>(turn).unwrap().0;
    assert_eq!(reports.len(), 2);
    assert!(originals.iter().all(|original| reports.contains(original)));
    assert!(
        writes.is_empty(),
        "consumed_report would release work before the answer"
    );
}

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
