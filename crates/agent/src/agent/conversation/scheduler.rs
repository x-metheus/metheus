//! One foreground start per Bot. The first pending Rig input reserves the root
//! until `ActiveTurn` takes over. Both are linked to the Bot, so cancellation
//! releases the reservation without a separate callback or timer.
use std::collections::HashSet;

use bevy_ecs::relationship::RelationshipTarget;
use rig_ecs::stage::AgentWork;
use rig_harness::prelude::*;
use uuid::Uuid;

use super::{
    CardResponseInput, ContinueWork, Conversations, Journal, ToolFreeSummary, TurnDelivery,
    UserMessageOrigin, command_bot,
};
use metheus_daemon_core::logging::agent_wait;
use metheus_daemon_core::runtime_port::{RuntimeCommand, TurnRequest};
use metheus_daemon_core::settings::ModelAdmissionSnapshot;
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

pub(super) struct Ready {
    pub request: TurnRequest,
    pub target: Target,
    pub after_interruption: bool,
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
            after_interruption: work.after_interruption,
        }
    }
}

impl Conversations {
    /// Decide and publish one input at a time in the exclusive delivery system.
    /// A held command keeps its stream and execution lease outside Rig's inbox.
    pub(super) fn schedule(
        &mut self,
        world: &World,
        command: RuntimeCommand,
        blocked: &mut HashSet<Uuid>,
    ) -> anyhow::Result<Option<Ready>> {
        let bot = command_bot(&command);
        if blocked.contains(&bot) {
            self.deferred.push_back(command);
            return Ok(None);
        }
        let active = self
            .roots
            .get(&bot)
            .and_then(|&root| TurnKind::foreground(world, root).map(|kind| (root, kind)));
        let store = &world.resource::<Journal>().store;
        let held = match (active, command) {
            (Some((root, TurnKind::InteractiveChat)), RuntimeCommand::Message(request))
                if request.card_response.is_none() && request.continuation.is_none() =>
            {
                return Ok(Some(Ready {
                    request,
                    target: Target::Steer(root),
                    after_interruption: false,
                }));
            }
            (None, RuntimeCommand::Message(request)) => {
                if let Some(snapshot) = agent_wait("foreground_model", || store.foreground_model())?
                {
                    return Ok(Some(Ready {
                        request,
                        target: Target::Start(snapshot),
                        after_interruption: false,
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
        blocked.insert(bot);
        self.deferred.push_back(held);
        Ok(None)
    }
}
