//! Hold reply parts until their chat turn or background report settles.

use std::sync::Arc;

use bevy_ecs::system::SystemParam;
use rig_core::completion::{FinishReason, Message, Section};
use rig_core::effect::Answered;
use rig_core::message::StopReason;
use rig_harness::prelude::*;

use super::{
    conversation::{BotAgent, ReplyTurn},
    scheduled_tasks::ScheduledRun,
};
use metheus_daemon_core::cards::CardPart;
use metheus_daemon_core::store::{Reply, ReplyParts};

pub(super) const CARD_TOOLS: &[&str] = &[
    super::bot_questions::ASK_QUESTION,
    super::bot_cards::SHOW_CARD,
    super::bot_cards::CARD_COMPONENTS,
];

const REPLY_GUIDANCE: &str = "Honor this turn's format. Prefer the simplest fit. Keep code, diffs, static tables, \
    standalone images and attachments native. Simple follow-ups in prose. Use tool_search to load ask_question for choices or short answers, \
    show_card for charts, record actions or coordinated inputs, card_components only for missing schemas or examples. \
    One submission path per decision, unrelated ones separate. \
    Block only for necessary input. Offer useful visuals and only feasible, permitted actions (usually 1–3 suggestions, one primary per group). \
    Use dedicated approvals and credential requests. State missing data, known timestamps, staleness and estimate basis. \
    Label simulated data and use it only for explicitly requested examples or prototypes. \
    Use Activity Status and task views for long work. No persistent dashboards.";

type ReplyAgents<'w, 's> = Query<'w, 's, (), Or<(With<BotAgent>, With<ScheduledRun>)>>;

#[derive(SystemParam)]
pub(super) struct ReplyAccess<'w, 's> {
    replies: ReplyAgents<'w, 's>,
}

impl ReplyAccess<'_, '_> {
    pub(super) fn allows(&self, agent: Entity) -> bool {
        self.replies.contains(agent)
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
        } else if let Some(prompt) = &mut request.prompt {
            prompt
                .sections
                .push(Section::new("replies", REPLY_GUIDANCE));
        }
    }
}

#[derive(Component)]
pub(super) struct StagedReply {
    turn: u64,
    parts: ReplyParts,
    computer_files: Vec<(
        uuid::Uuid,
        metheus_daemon_core::bot_computer::BotComputer,
        super::bot_computer::Access,
    )>,
}

impl StagedReply {
    pub(super) fn new(turn: u64) -> Self {
        Self {
            turn,
            parts: ReplyParts::default(),
            computer_files: Vec::new(),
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

    pub(super) fn attach_computer_file(
        &mut self,
        turn: u64,
        file: metheus_daemon_core::attachments::Stored,
        computer: metheus_daemon_core::bot_computer::BotComputer,
        access: super::bot_computer::Access,
    ) -> bool {
        let parts = self.for_turn_mut(turn);
        if parts.attachments.len() >= super::reply_images::MAX_REPLY_IMAGES {
            return false;
        }
        let id = file.metadata.id;
        parts.attachments.push(file);
        self.computer_files.push((id, computer, access));
        true
    }

    pub(super) fn update(
        world: &World,
        agent: Entity,
        turn: u64,
        id: uuid::Uuid,
    ) -> Option<&CardPart> {
        world
            .get::<Self>(agent)?
            .for_turn(turn)?
            .updates
            .iter()
            .find(|card| card.update_id() == Some(id))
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
        if let Some(id) = card.update_id() {
            if let Some(previous) = parts
                .updates
                .iter_mut()
                .find(|prior| prior.update_id() == Some(id))
            {
                if matches!(previous, CardPart::Withdrawn { .. })
                    || matches!(card, CardPart::Withdrawn { .. })
                {
                    return Err("Withdrawal conflicts with another staged change to this card.");
                }
                *previous = card;
            } else {
                parts.updates.push(card);
            }
        } else {
            parts.cards.push(card);
        }
        Ok(())
    }

    pub(super) fn take(&mut self, turn: u64) -> ReplyParts {
        if turn < self.turn {
            return ReplyParts::default();
        }
        let mut parts = std::mem::take(self.for_turn_mut(turn));
        for (id, computer, access) in self.computer_files.drain(..) {
            if computer.automation_revision(access.bot) != Some(access.control) {
                parts.attachments.retain(|file| file.metadata.id != id);
            }
        }
        parts
    }
}

type SettlingModelCall = (With<TurnCall>, ReadyToSettle, Without<SupersededBy>);
type OpenTurn = (With<TurnOf>, Without<TurnOutcome>);

/// Rig needs an assistant entry to settle a clean completion with an empty choice.
/// Accept it when the Turn has staged parts or previously committed text.
pub(super) fn accept_empty_completion(
    mut calls: Query<(&ForAgent, &CallOf, &mut Outcome), SettlingModelCall>,
    turns: Query<(&Turn, Option<&ReplyTurn>), OpenTurn>,
    staged: Query<&StagedReply>,
) {
    for (&ForAgent(agent), &CallOf(turn), mut outcome) in &mut calls {
        let Ok((turn, reply)) = turns.get(turn) else {
            continue;
        };
        let Ok(Answered::Completion(response)) = &mut outcome.0 else {
            continue;
        };
        if !matches!(response.stop(), StopReason::Stop) {
            continue;
        }
        let parts = staged
            .get(agent)
            .ok()
            .and_then(|staged| staged.for_turn(turn.index));
        let image_only = parts.is_some_and(|parts| !parts.attachments.is_empty())
            && !response
                .choice
                .iter()
                .any(|content| content.as_text().is_some());
        let accepts_empty_choice = reply.is_some_and(ReplyTurn::has_interim_reply)
            || parts.is_some_and(|parts| {
                !parts.updates.is_empty()
                    || parts.cards.iter().any(|card| {
                        matches!(card, CardPart::BotCard { .. })
                            || matches!(response.finish_reason(), Some(FinishReason::Stop))
                    })
            });
        if image_only || (accepts_empty_choice && response.choice.is_empty()) {
            Arc::make_mut(response)
                .choice
                .push(AssistantContent::text(""));
        }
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

#[cfg(test)]
mod tests {
    use metheus_protocol::bot_card::BotCardMessages;
    use rig_core::{completion::CompletionResponse, message::Origin};
    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn an_empty_stop_without_a_finish_reason_accepts_a_staged_bot_card() {
        let mut app = App::new();
        app.add_systems(Update, accept_empty_completion);
        let world = app.world_mut();
        let agent = world.spawn(Conversation::default()).id();
        let turn = world.spawn(TurnOf(agent)).id();
        let index = world.get::<Turn>(turn).unwrap().index;
        StagedReply::stage_card(
            world,
            agent,
            index,
            CardPart::BotCard {
                id: Uuid::nil(),
                summary: "Build summary".into(),
                catalog_version: 1,
                revision: 1,
                responses: Vec::new(),
                messages: Box::new(BotCardMessages::new(
                    Uuid::nil(),
                    "1.0",
                    "https://metheus.app/bot-card/v1",
                    vec![
                        serde_json::from_value(json!({"id": "root", "component": "Divider"}))
                            .unwrap(),
                    ],
                    json!({}),
                )),
            },
        )
        .unwrap();
        let response = CompletionResponse::new(
            vec![],
            Default::default(),
            Origin::new("fixture", "fixture", "empty-stop"),
            serde_json::Value::Null,
        );
        let call = world
            .spawn((
                TurnCall,
                CallOf(turn),
                ForAgent(agent),
                Outcome(Ok(Answered::Completion(Arc::new(response)))),
            ))
            .id();
        app.update();
        let Ok(Answered::Completion(response)) = &app.world().get::<Outcome>(call).unwrap().0
        else {
            panic!("expected the completed model response");
        };
        assert_eq!(response.finish_reason(), None);
        assert_eq!(response.choice, [AssistantContent::text("")]);
    }
}
