use rig_core::completion::FinishReason;
use rig_core::effect::Answered;
use rig_core::message::StopReason;
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::conversation::{BotAgent, ConversationTools};
use crate::cards::{CardPart, Question, QuestionForm};

pub(super) const ASK_QUESTION: &str = "ask_question";

pub(super) fn register(app: &mut App) {
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .root_only
        .push(ASK_QUESTION);
    app.add_open_tool(
        ASK_QUESTION,
        "Ask a Bot Question. Keep questions and options few. Each question has id, prompt, kind (single, multiple, text), and optional required (default true). For choices, provide options [{id, label}] and optionally other: true. IDs are unique across the card.",
        ToolOptions::default(),
        stage_question,
    )
    .add_observer(prepare_turn)
    .add_observer(complete_empty_stop);
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QuestionArgs {
    // Every root model call carries this schema. Decode and validate the full question in Rust.
    #[schemars(with = "Vec<serde_json::Value>")]
    questions: Vec<Question>,
}

#[derive(Component, Default)]
pub(super) struct QuestionTurn(pub(super) Option<CardPart>);

fn prepare_turn(
    added: On<Add<TurnOf>>,
    turns: Query<&TurnOf>,
    roots: Query<(), With<BotAgent>>,
    mut commands: Commands,
) {
    if let Ok(&TurnOf(agent)) = turns.get(added.entity)
        && roots.contains(agent)
    {
        commands
            .entity(added.entity)
            .try_insert_if_new(QuestionTurn::default());
    }
}

fn stage_question(
    called: On<ToolCalled<QuestionArgs>>,
    mut decisions: Query<&mut Decision>,
    calls: Query<&CallOf>,
    mut turns: Query<(&TurnOf, &mut QuestionTurn), Without<TurnOutcome>>,
) {
    let Ok(mut decision) = decisions.get_mut(called.call) else {
        return;
    };
    if decision.is_decided() {
        return;
    }
    let turn = calls
        .get(called.call)
        .ok()
        .and_then(|&CallOf(turn)| turns.get_mut(turn).ok());
    let staged = match turn {
        Some((&TurnOf(agent), mut stage)) if agent == called.agent => {
            if stage.0.is_some() {
                Err("Only one interactive card can be added to a reply.".into())
            } else {
                QuestionForm::build(&called.args.questions).map(|form| {
                    let id = Uuid::new_v4();
                    stage.0 = Some(CardPart::Question { id, form });
                    id
                })
            }
        }
        _ => Err("A question must belong to the Bot's current conversation turn.".into()),
    };
    let result = match staged {
        Ok(id) => ToolResult::success(json!({ "cardId": id }).into()),
        Err(reason) => ToolResult::failed(ToolExecutionError::refused(reason)),
    };
    decision.decide(Decider::plugin(ASK_QUESTION), result);
}

type CompletingCalls<'w, 's> =
    Query<'w, 's, (&'static CallOf, &'static mut Outcome), (With<TurnCall>, Without<SupersededBy>)>;

fn complete_empty_stop(
    added: On<Add<Settled>>,
    mut calls: CompletingCalls,
    turns: Query<&QuestionTurn, (With<TurnOf>, Without<TurnOutcome>)>,
) {
    let Ok((&CallOf(turn), mut outcome)) = calls.get_mut(added.entity) else {
        return;
    };
    if !turns.get(turn).is_ok_and(|stage| stage.0.is_some()) {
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
