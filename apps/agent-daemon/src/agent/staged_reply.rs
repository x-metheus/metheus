//! Hold reply parts until their chat turn or background report settles.

use bevy_ecs::system::SystemParam;
use rig_core::completion::Message;
use rig_harness::prelude::*;

use super::{conversation::BotAgent, scheduled_tasks::ScheduledRun, subagent_retry::Work};
use crate::cards::CardPart;
use crate::store::{Reply, ReplyParts};

pub(super) const CARD_TOOLS: &[&str] = &[
    super::bot_questions::ASK_QUESTION,
    #[cfg(debug_assertions)]
    super::bot_cards::SHOW_CARD,
    #[cfg(debug_assertions)]
    super::bot_cards::CARD_COMPONENTS,
];

type ReplyAgents<'w, 's> = Query<'w, 's, (), Or<(With<BotAgent>, With<ScheduledRun>)>>;

#[derive(SystemParam)]
pub(super) struct ReplyAccess<'w, 's> {
    replies: ReplyAgents<'w, 's>,
    work: Query<'w, 's, &'static Work>,
}

impl ReplyAccess<'_, '_> {
    pub(super) fn allows(&self, agent: Entity) -> bool {
        self.replies.contains(agent) || self.work.get(agent).is_ok_and(Work::is_retry)
    }
}

pub(super) fn restrict_card_tools(
    mut requests: Query<(&ForAgent, &mut ModelRequest), Added<ModelRequest>>,
    access: ReplyAccess,
) {
    for (&ForAgent(agent), mut request) in &mut requests {
        if !access.allows(agent) {
            request
                .request_mut()
                .tools
                .retain(|tool| !CARD_TOOLS.contains(&tool.name.as_str()));
        }
    }
}

#[derive(Component)]
pub(super) struct StagedReply {
    turn: u64,
    parts: ReplyParts,
}

impl StagedReply {
    pub(super) fn new(turn: u64) -> Self {
        Self {
            turn,
            parts: ReplyParts::default(),
        }
    }

    pub(super) fn for_turn(&self, turn: u64) -> Option<&ReplyParts> {
        (self.turn == turn).then_some(&self.parts)
    }

    pub(super) fn for_turn_mut(&mut self, turn: u64) -> &mut ReplyParts {
        if self.turn != turn {
            *self = Self::new(turn);
        }
        &mut self.parts
    }

    pub(super) fn stage_card(
        world: &mut World,
        agent: Entity,
        turn: u64,
        card: CardPart,
    ) -> Result<(), &'static str> {
        let mut agent = world
            .get_entity_mut(agent)
            .map_err(|_| "The Agent is no longer available to stage a card.")?;
        let mut staged = agent
            .entry::<Self>()
            .or_insert_with(|| Self::new(turn))
            .into_mut();
        let parts = staged.for_turn_mut(turn);
        if card.is_interactive() && parts.has_interactive_card() {
            return Err("Only one interactive card can be added to a reply.");
        }
        parts.cards.push(card);
        Ok(())
    }

    pub(super) fn take(&mut self, turn: u64) -> ReplyParts {
        if turn < self.turn {
            return ReplyParts::default();
        }
        std::mem::take(self.for_turn_mut(turn))
    }
}

/// Use Rig's actual answer when reply parts were staged, including an empty answer
/// that Rig's Subagent report would otherwise replace with a diagnostic.
pub(super) fn report(
    conversation: &Conversation,
    staged: Option<Mut<StagedReply>>,
    incoming: &Incoming,
) -> Reply {
    if let Some(mut staged) = staged
        && let Some((_, turn)) = conversation.turns().next_back()
    {
        let parts = staged.take(turn.index);
        if !parts.is_empty()
            && incoming.author.kind == AuthorKind::Agent
            && let Some(TurnEnd::Answered {
                answer: Some(answer),
            }) = turn.end
            && let Some(index) = conversation.index_of(answer)
            && let Some(message) = conversation.messages().get(index)
            && matches!(&**message, Message::Assistant(_))
        {
            return Reply {
                text: message.final_answer().unwrap_or_default(),
                parts,
            };
        }
    }
    incoming.text().to_owned().into()
}
