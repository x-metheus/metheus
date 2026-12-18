//! One foreground start per Bot. The first pending Rig input reserves the root
//! until `ActiveTurn` takes over. Both are linked to the Bot, so cancellation
//! releases the reservation without a separate callback or timer.
use std::collections::HashMap;
use std::time::Duration;

use bevy_ecs::relationship::RelationshipTarget;
use rig_ecs::stage::AgentWork;
use rig_harness::prelude::*;
use tokio::time::Instant;
use uuid::Uuid;

use super::{
    BotAgent, CardResponseInput, ContinueWork, Conversations, Journal, ShutdownState,
    ToolFreeSummary, TurnDelivery, UserMessageOrigin, command_bot,
};
use metheus_daemon_core::logging::agent_wait;
use metheus_daemon_core::runtime_port::{CollaborationWake, RuntimeCommand, TurnRequest};
use metheus_daemon_core::settings::ModelAdmissionSnapshot;
use metheus_daemon_core::store::collaboration::{Phase, Rejection, State};
use metheus_daemon_core::store::{Admission, work::RecoveredTurn};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnKind {
    InteractiveChat,
    CardResponse,
    ReportOnly,
    ContinueWork,
    ToolFreeSummary,
}

impl TurnKind {
    /// Classify either an incoming start or its Turn. Summary mode can change
    /// during a Turn, so always consult the live marker before allowing Steer.
    pub(crate) fn of(entity: EntityRef<'_>) -> Self {
        if entity.contains::<ToolFreeSummary>() {
            Self::ToolFreeSummary
        } else if entity.contains::<ContinueWork>() {
            Self::ContinueWork
        } else if entity.contains::<CardResponseInput>() {
            Self::CardResponse
        } else if entity.contains::<TurnDelivery>() || entity.contains::<UserMessageOrigin>() {
            Self::InteractiveChat
        } else {
            Self::ReportOnly
        }
    }

    pub(crate) fn foreground(world: &World, root: Entity) -> Option<Self> {
        if let Some(active) = world.get::<ActiveTurn>(root) {
            return Some(Self::of(world.entity(active.turn())));
        }
        // Rig joins every ready input for an idle Agent in one Start pass.
        // Look through the linked work even before that pass (including holds).
        world.get::<AgentWork>(root)?.iter().find_map(|id| {
            // Discarded Scheduled Task reports can leave a stale relationship.
            let input = world.get_entity(id).ok()?;
            let message = input.get::<Incoming>()?;
            (message.mode != DeliveryMode::Inform
                && !input.contains::<Outcome>()
                && !input.contains::<DeliveredIn>())
            .then(|| Self::of(input))
        })
    }
}

/// Keep each report's original entity linked to its Bot. Memory still sees
/// CommittedReport, and deletion still drops all work through ForAgent.
#[derive(Component)]
struct DeferredReports {
    pending: Vec<(Entity, Incoming)>,
    first: Instant,
    quiet_since: Option<Instant>,
}

const REPORT_QUIET: Duration = Duration::from_secs(3);
const REPORT_MAX: Duration = Duration::from_secs(30);

pub(crate) fn defer_report(world: &mut World, root: Entity, report: Entity) {
    let Ok(mut entity) = world.get_entity_mut(report) else {
        return;
    };
    let Some(message) = entity.take::<Incoming>() else {
        return;
    };
    // Remove the message first, before Rig can admit or record its effect.
    // Reinserting Incoming later assigns a fresh effect after any chat input.
    entity.remove::<Effect>();
    world
        .entity_mut(root)
        .entry::<DeferredReports>()
        .or_insert_with(|| DeferredReports {
            pending: Vec::new(),
            first: Instant::now(),
            quiet_since: None,
        })
        .into_mut()
        .pending
        .push((report, message));
}

pub(crate) fn install_reports(app: &mut App) {
    app.add_systems(PreUpdate, release_reports.after(super::deliver))
        .add_observer(wake_after_turn);
}

fn wake_after_turn(
    ended: On<Remove<ActiveTurn>>,
    pending: Query<(), With<DeferredReports>>,
    wake: Res<Wake>,
) {
    if pending.contains(ended.entity) {
        wake.wake();
    }
}

fn release_reports(world: &mut World) {
    if world
        .get_resource::<super::ShutdownState>()
        .is_some_and(|state| state.0.requested())
    {
        return;
    }
    let roots: Vec<_> = world
        .query_filtered::<Entity, With<DeferredReports>>()
        .iter(world)
        .collect();
    for root in roots {
        release_at(world, root, Instant::now());
    }
}

fn release_at(world: &mut World, root: Entity, now: Instant) {
    // Only join a chat admitted by deliver this frame, including Steer. A
    // previous chat still waiting for a model step predates these reports.
    let chat = world.get::<AgentWork>(root).is_some_and(|work| {
        work.iter().any(|id| {
            world.get_entity(id).is_ok_and(|input| {
                input.contains::<Incoming>()
                    && input.contains::<UserMessageOrigin>()
                    && !input.contains::<Started>()
                    && !input.contains::<Outcome>()
                    && TurnKind::of(input) == TurnKind::InteractiveChat
            })
        })
    });
    let occupied = TurnKind::foreground(world, root).is_some()
        || world.get::<BotAgent>(root).is_some_and(|bot| {
            world
                .get_resource::<Conversations>()
                .is_some_and(|c| c.collaborations.contains_key(&bot.0))
        });
    let mut bot = world.entity_mut(root);
    let mut standalone = None;
    if !chat {
        let mut reports = bot.get_mut::<DeferredReports>().expect("pending reports");
        if occupied {
            // Even at the maximum, wait for the end of the foreground turn.
            reports.quiet_since = None;
            bot.remove::<(WakeAt, Due)>();
            return;
        }
        let quiet = *reports.quiet_since.get_or_insert(now);
        let due = (quiet + REPORT_QUIET).min(reports.first + REPORT_MAX);
        if due > now {
            // The harness alarm only wakes us. Recheck monotonic time and
            // foreground ownership before releasing anything.
            if !bot.contains::<WakeAt>() || bot.contains::<Due>() {
                bot.insert(WakeAt::after(due - now));
            }
            return;
        }
        standalone = reports
            .pending
            .iter()
            .position(|(_, message)| message.mode != DeliveryMode::Inform);
    }
    // A standalone report acquires the root here. Reports joining chat
    // share that turn's pinned connection, even after a settings change.
    if standalone.is_some()
        && let Some(journal) = world.get_resource::<Journal>()
    {
        let snapshot = match agent_wait("foreground_model", || journal.store.foreground_model()) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => return,
            Err(error) => {
                metheus_daemon_core::logging::failure(
                    "foreground_model",
                    "Could not load the report model",
                    &error,
                );
                world.write_message(rig_harness::AppExit::error());
                return;
            }
        };
        let Some(model) = super::resolve_model(world, &snapshot) else {
            return;
        };
        super::refresh_connection(world, root, model);
    }
    let mut bot = world.entity_mut(root);
    bot.remove::<(WakeAt, Due)>();
    let mut batch = bot.take::<DeferredReports>().expect("pending reports");
    // Rig delivers a leading Inform outside the turn. Let the first
    // turn-starting report lead, retaining the original stopped notes.
    if let Some(start) = standalone {
        batch.pending[..=start].rotate_right(1);
    }
    for (report, mut message) in batch.pending {
        if chat {
            message.mode = DeliveryMode::Inform;
        }
        world.entity_mut(report).insert(message);
    }
}

#[tokio::test(start_paused = true)]
async fn overdue_reports_wait_for_the_foreground_answer_then_start_together() {
    use super::tests::frames::Frames;
    use rig_core::message::AssistantContent;

    let mut rig = Frames::new();
    let bot = rig.root;
    rig.start(bot, "Check the workspace");
    let defer = |rig: &mut Frames, text| {
        let report = rig.steer(bot, text);
        defer_report(rig.world(), bot, report);
        report
    };
    let first = defer(&mut rig, "First report");
    tokio::time::advance(Duration::from_secs(29)).await;
    let second = defer(&mut rig, "Second report");
    tokio::time::advance(Duration::from_secs(1)).await;
    release_reports(rig.world());
    assert!(rig.world().get::<Incoming>(first).is_none());
    rig.answer(bot, vec![AssistantContent::text("All checked.")]);
    rig.app.update();
    assert!(rig.world().get::<ActiveTurn>(bot).is_none());
    release_reports(rig.world());
    for report in [first, second] {
        assert_eq!(
            rig.world().get::<Incoming>(report).unwrap().mode,
            DeliveryMode::Steer
        );
    }
    rig.app.update();
    let history = rig.world().get::<Conversation>(bot).unwrap();
    assert_eq!(history.turns().count(), 2);
    assert!(
        matches!(&*history.messages()[1], rig_core::completion::Message::Assistant(reply) if reply.text() == "All checked.")
    );
}

/// A card update can settle without a visible reply. After Memory restores
/// history, mark the boundary in the request so Rig's wire adapter does not
/// join the earlier selection and the current one into one user input.
pub(super) fn separate_card_input(
    mut calls: Query<(&CallOf, &mut ModelRequest), (ReadyToStart, With<TurnCall>)>,
    cards: Query<&Turn, With<CardResponseInput>>,
) {
    use rig_core::{completion::Message, conversation::Entry};
    for (&CallOf(turn), mut request) in &mut calls {
        let (Ok(turn), Some(history)) = (cards.get(turn), request.history.as_mut()) else {
            continue;
        };
        let start = history.start_of(turn.start);
        if start > 0 && matches!(&*history.messages()[start - 1], Message::User { .. }) {
            history.splice(
                start..start,
                [Entry::new(Message::system(
                    "The following Card Response starts a separate turn.",
                ))],
                Author::plugin("metheus-daemon"),
            );
        }
    }
}

pub(super) enum Target {
    Start(ModelAdmissionSnapshot),
    Steer(Entity),
}

/// Only ordinary chat may pass a run of held cards. Recovery and other
/// independent starts still form an ordering barrier for this Bot.
#[derive(Default)]
pub(super) struct Block {
    block_starts: bool,
    collaboration: bool,
    card: CardNote,
}

#[derive(Default)]
enum CardNote {
    #[default]
    None,
    Pending,
    Noted,
}

impl Block {
    fn chat_note(&mut self) -> Option<&'static str> {
        if matches!(self.card, CardNote::Pending) {
            self.card = CardNote::Noted;
            Some("A pending card submission will be handled in a separate turn.")
        } else {
            None
        }
    }
}

pub(super) struct Ready {
    pub request: TurnRequest,
    pub target: Target,
    pub inform: Option<&'static str>,
}

impl Ready {
    fn recovered(bot: Uuid, work: RecoveredTurn) -> Self {
        let Admission::Accepted {
            history,
            message_id,
            text,
            card_response,
            attachments,
            desktop,
            model,
            execution,
        } = work.admission
        else {
            unreachable!("queued work was already admitted")
        };
        Self {
            request: TurnRequest {
                bot,
                history: history.map(|history| *history),
                message_id,
                text,
                card_response: card_response.map(Box::new),
                attachments,
                desktop,
                stream: None,
                execution,
                continuation: work.continuation.map(Box::new),
            },
            target: Target::Start(model),
            inform: work.after_interruption.then_some(
                "The previous task was interrupted and unfinished. Explain this or ask the user before resuming it.",
            ),
        }
    }
}

impl Conversations {
    /// Look only at work already held when this frame began. A waiting chat
    /// gets the next free start ahead of queued cards, but a fresh card on an
    /// idle root must reserve its start immediately, even in a mixed frame.
    pub(super) fn waiting_chat(&self) -> HashMap<Uuid, Block> {
        let mut blocked = HashMap::new();
        for command in self.deferred.iter().rev() {
            match command {
                RuntimeCommand::Message(request) if request.continuation.is_none() => {
                    if request.card_response.is_none() {
                        blocked.entry(request.bot).or_default();
                    }
                }
                RuntimeCommand::Recover(_)
                | RuntimeCommand::Message(_)
                | RuntimeCommand::Collaboration(_) => {
                    blocked.remove(&command_bot(command));
                }
                _ => {}
            }
        }
        blocked
    }

    pub(super) fn schedule_collaboration(
        &mut self,
        world: &mut World,
        wake: CollaborationWake,
        blocked: &mut HashMap<Uuid, Block>,
    ) {
        if wake.stopped() {
            return;
        }
        let bot = wake.work.bot;
        let block = blocked.entry(bot).or_default();
        let occupied = block.block_starts
            || self.collaborations.contains_key(&bot)
            || self
                .roots
                .get(&bot)
                .is_some_and(|&root| TurnKind::foreground(world, root).is_some());
        // No ordinary start on the far side of this item can be coalesced
        // with an earlier input in Rig's next Start pass.
        block.block_starts = true;
        block.collaboration = true;
        // Only Answer has a settlement path here. A Report requires the
        // delivery owner's publication transaction before it can be claimed.
        if !occupied && wake.work.phase == Phase::Answer {
            let writer = &world.resource::<super::Writer>().0;
            match writer.claim_collaboration(wake.work) {
                Ok(Ok(request)) => {
                    if let State::Claimed(attempt) = request.progress.state {
                        self.collaborations
                            .insert(bot, super::collaboration::start(world, wake, attempt));
                    }
                    return;
                }
                Ok(Err(Rejection::Busy)) => (),
                Ok(Err(_)) => {
                    block.block_starts = false;
                    block.collaboration = false;
                    return;
                }
                Err(_) => {
                    world.write_message(rig_harness::AppExit::error());
                    return;
                }
            }
        }
        self.deferred.push_back(RuntimeCommand::Collaboration(wake));
    }

    /// Decide and publish one input at a time in the exclusive delivery system.
    /// A held command keeps its stream and execution lease outside Rig's inbox.
    pub(super) fn schedule(
        &mut self,
        world: &World,
        command: RuntimeCommand,
        blocked: &mut HashMap<Uuid, Block>,
    ) -> anyhow::Result<Option<Ready>> {
        let bot = command_bot(&command);
        let active = self
            .roots
            .get(&bot)
            .and_then(|&root| TurnKind::foreground(world, root).map(|kind| (root, kind)));
        if self.collaborations.contains_key(&bot)
            || blocked.get(&bot).is_some_and(|block| block.collaboration)
                && !active.is_some_and(|(root, _)| world.get::<ActiveTurn>(root).is_some())
        {
            self.deferred.push_back(command);
            return Ok(None);
        }
        // A queued retry orders new starts. Steering uses the existing turn.
        let command = match (active, command) {
            (Some((root, TurnKind::InteractiveChat)), RuntimeCommand::Message(request))
                if request.card_response.is_none() && request.continuation.is_none() =>
            {
                return Ok(Some(Ready {
                    request,
                    target: Target::Steer(root),
                    inform: blocked.get_mut(&bot).and_then(Block::chat_note),
                }));
            }
            (_, command) => command,
        };
        if let RuntimeCommand::Message(request) = &command
            && request.card_response.is_some()
            && request.continuation.is_none()
            && (active.is_some() || blocked.contains_key(&bot))
        {
            let block = blocked.entry(bot).or_default();
            if matches!(block.card, CardNote::None) {
                block.card = CardNote::Pending;
            }
            self.deferred.push_back(command);
            return Ok(None);
        }
        if blocked.get(&bot).is_some_and(|block| block.block_starts) {
            self.deferred.push_back(command);
            return Ok(None);
        }
        let store = &world.resource::<Journal>().store;
        let held = match (active, command) {
            (None, RuntimeCommand::Message(request)) => {
                if let Some(snapshot) = agent_wait("foreground_model", || store.foreground_model())?
                {
                    return Ok(Some(Ready {
                        request,
                        target: Target::Start(snapshot),
                        inform: blocked.get_mut(&bot).and_then(Block::chat_note),
                    }));
                }
                RuntimeCommand::Message(request)
            }
            (None, RuntimeCommand::Recover(source)) => {
                // Recovery reads the selection and input together, only once idle.
                let history = self.scheduled_history(bot);
                if let Some(work) =
                    agent_wait("load_queued", || store.load_queued(source, history))?
                {
                    return Ok(Some(Ready::recovered(bot, work)));
                }
                RuntimeCommand::Recover(source)
            }
            (_, command) => command,
        };
        blocked.entry(bot).or_default().block_starts = true;
        self.deferred.push_back(held);
        Ok(None)
    }
}

/// Holds a completing root turn call (tool or model) for one pass while a
/// steering chat message that arrived in the same frame finishes draining from
/// `pending` and receives `Started` in `Stage::Start`, so the follow-up model
/// request includes it instead of dispatching without it.
#[derive(Component)]
struct SteerOrderHold(Entity);

#[derive(Component)]
struct SteerOrderChecked(u8);

type SettlingRootCall = (ReadyToSettle, Or<(ToolCalls, (ModelCalls, With<TurnCall>))>);
type UnstartedSteer = (
    With<UserMessageOrigin>,
    Without<Started>,
    Without<Outcome>,
    Without<Settled>,
    Without<SupersededBy>,
    Without<Holds>,
);

#[derive(bevy_ecs::system::SystemParam)]
struct SteerOrderState<'w, 's> {
    roots: Query<'w, 's, (&'static ActiveTurn, Option<&'static AgentWork>), With<BotAgent>>,
    turns: Query<'w, 's, EntityRef<'static>, With<Turn>>,
    incoming: Query<'w, 's, (&'static Incoming, &'static Decision), UnstartedSteer>,
    conversations: Option<Res<'w, Conversations>>,
    shutdown: Option<Res<'w, ShutdownState>>,
    wake: Option<Res<'w, Wake>>,
}

impl SteerOrderState<'_, '_> {
    fn shutting_down(&self) -> bool {
        self.shutdown
            .as_ref()
            .is_some_and(|state| state.0.requested())
    }

    fn pending_commands(&self) -> bool {
        !self.shutting_down()
            && self
                .conversations
                .as_ref()
                .is_some_and(|conv| !conv.pending.is_empty())
    }

    fn has_unstarted_steer(&self, work: Option<&AgentWork>) -> bool {
        work.into_iter().flat_map(AgentWork::iter).any(|id| {
            self.incoming.get(id).is_ok_and(|(msg, decision)| {
                msg.mode == DeliveryMode::Steer && !decision.is_decided()
            })
        })
    }
}

pub(super) fn install_steer_order(app: &mut App) {
    app.add_systems(PreUpdate, release_steer_order_holds.after(super::deliver))
        .add_systems(
            AgentPass,
            (
                hold_call_for_incoming_steer.in_set(ReviewSystems::Act),
                release_steer_order_holds.after(rig_ecs::stage::Stage::Start),
            ),
        );
}

fn hold_call_for_incoming_steer(
    calls: Query<(Entity, &ForAgent, &CallOf, Option<&SteerOrderChecked>), SettlingRootCall>,
    state: SteerOrderState,
    mut commands: Commands,
) {
    if state.shutting_down() {
        return;
    }
    let pending_commands = state.pending_commands();
    let mut held_for_pending = false;
    for (call, &ForAgent(agent), &CallOf(turn), checked) in &calls {
        let count = checked.map_or(0, |seen| seen.0);
        if count >= 2 {
            continue;
        }
        let Ok((active, work)) = state.roots.get(agent) else {
            continue;
        };
        if active.turn() != turn {
            continue;
        }
        if !state
            .turns
            .get(turn)
            .ok()
            .is_some_and(|turn| TurnKind::of(turn) == TurnKind::InteractiveChat)
        {
            continue;
        }
        if pending_commands || state.has_unstarted_steer(work) {
            commands.spawn((HoldOf(call), SteerOrderHold(agent)));
            commands.entity(call).insert(SteerOrderChecked(count + 1));
            held_for_pending |= pending_commands;
        }
    }
    if held_for_pending && let Some(wake) = &state.wake {
        wake.wake();
    }
}

fn release_steer_order_holds(
    holds: Query<(Entity, &SteerOrderHold)>,
    state: SteerOrderState,
    mut commands: Commands,
) {
    let shutting_down = state.shutting_down();
    let pending_commands = state.pending_commands();
    for (hold, &SteerOrderHold(agent)) in &holds {
        if shutting_down {
            commands.entity(hold).despawn();
            continue;
        }
        if pending_commands {
            continue;
        }
        let unstarted = state
            .roots
            .get(agent)
            .ok()
            .is_some_and(|(_, work)| state.has_unstarted_steer(work));
        if !unstarted {
            commands.entity(hold).despawn();
        }
    }
}
