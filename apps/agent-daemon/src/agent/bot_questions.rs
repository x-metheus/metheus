use rig_core::completion::FinishReason;
use rig_core::effect::Answered;
use rig_core::message::StopReason;
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::conversation::ConversationTools;
use super::staged_reply::{ReplyAccess, StagedReply};
use crate::cards::{CardPart, Question, QuestionForm};

pub(super) const ASK_QUESTION: &str = "ask_question";

pub(super) fn register(app: &mut App) {
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .shared
        .push(ASK_QUESTION);
    app.add_open_tool(
        ASK_QUESTION,
        "Ask a Bot Question. Keep questions and options few. Each question has id, prompt, kind (single, multiple, text), and optional required (default true). For choices, provide options [{id, label}] and optionally other: true. IDs are unique across the card.",
        ToolOptions::default(),
        stage_question,
    )
    .add_systems(AgentPass, restrict_question_tool.in_set(PrepareSystems::Edit))
    .add_observer(complete_empty_stop);
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QuestionArgs {
    // Keep the common tool schema compact. Decode and validate the full question in Rust.
    #[schemars(with = "Vec<serde_json::Value>")]
    questions: Vec<Question>,
}

fn restrict_question_tool(
    mut requests: Query<(&ForAgent, &mut ModelRequest), Added<ModelRequest>>,
    access: ReplyAccess,
) {
    for (&ForAgent(agent), mut request) in &mut requests {
        if !access.allows(agent) {
            request
                .request_mut()
                .tools
                .retain(|tool| tool.name.as_str() != ASK_QUESTION);
        }
    }
}

fn stage_question(
    called: On<ToolCalled<QuestionArgs>>,
    decisions: Query<&Decision>,
    calls: Query<&CallOf>,
    turns: Query<(&TurnOf, &Turn), Without<TurnOutcome>>,
    access: ReplyAccess,
    mut commands: Commands,
) {
    let call = called.call;
    let agent = called.agent;
    if !decisions
        .get(call)
        .is_ok_and(|decision| !decision.is_decided())
    {
        return;
    }
    let staged = (|| {
        let turn = calls
            .get(call)
            .ok()
            .and_then(|&CallOf(turn)| turns.get(turn).ok())
            .filter(|(owner, _)| owner.0 == agent && access.allows(agent))
            .ok_or("A Bot Question requires a reply published to the Conversation.")?;
        QuestionForm::build(&called.args.questions).map(|form| (turn.1.index, form))
    })();
    commands.queue(move |world: &mut World| {
        if world.get::<Decision>(call).is_none_or(Decision::is_decided) {
            return;
        }
        let result = staged.and_then(|(index, form)| {
            let mut agent = world
                .get_entity_mut(agent)
                .map_err(|_| "The Agent is no longer available to stage a Bot Question.")?;
            let mut staged = agent
                .entry::<StagedReply>()
                .or_insert_with(|| StagedReply::new(index))
                .into_mut();
            let parts = staged.for_turn_mut(index);
            if !parts.cards.is_empty() {
                return Err("Only one interactive card can be added to a reply.".into());
            }
            let id = Uuid::new_v4();
            parts.cards.push(CardPart::Question { id, form });
            Ok(id)
        });
        let result = match result {
            Ok(id) => ToolResult::success(json!({ "cardId": id }).into()),
            Err(reason) => ToolResult::failed(ToolExecutionError::refused(reason)),
        };
        if let Some(mut decision) = world.get_mut::<Decision>(call) {
            decision.decide(Decider::plugin(ASK_QUESTION), result);
        }
    });
}

type CompletingCalls<'w, 's> = Query<
    'w,
    's,
    (&'static CallOf, &'static ForAgent, &'static mut Outcome),
    (With<TurnCall>, Without<SupersededBy>),
>;

fn complete_empty_stop(
    added: On<Add<Settled>>,
    mut calls: CompletingCalls,
    turns: Query<&Turn, (With<TurnOf>, Without<TurnOutcome>)>,
    staged: Query<&StagedReply>,
) {
    let Ok((&CallOf(turn), &ForAgent(agent), mut outcome)) = calls.get_mut(added.entity) else {
        return;
    };
    let (Ok(turn), Ok(staged)) = (turns.get(turn), staged.get(agent)) else {
        return;
    };
    if !staged
        .for_turn(turn.index)
        .is_some_and(|parts| !parts.cards.is_empty())
    {
        return;
    }
    let Ok(Answered::Completion(response)) = &mut outcome.0 else {
        return;
    };
    if response.choice.is_empty()
        && matches!(response.finish_reason(), Some(FinishReason::Stop))
        && matches!(response.stop(), StopReason::Stop)
    {
        // Rig 0.47.1 skips empty choices, leaving the tool result where it expects an answer.
        std::sync::Arc::make_mut(response)
            .choice
            .push(AssistantContent::Text("".into()));
    }
}
