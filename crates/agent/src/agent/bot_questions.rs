use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::conversation::ConversationTools;
use super::staged_reply::{ReplyAccess, StagedReply, restrict_card_tools};
use metheus_daemon_core::cards::{CardPart, Question, QuestionForm};

pub(crate) const ASK_QUESTION: &str = "ask_question";

pub(super) fn register(app: &mut App) {
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .shared
        .push(ASK_QUESTION);
    app.add_open_tool(
        ASK_QUESTION,
        "Ask related questions together. Use separate calls for independent decisions. Set blocking to false if work can continue without an answer (default true). Keep questions and options few. Each question has id, prompt, kind (single, multiple, text), and optional required (default true). For choices, provide options [{id, label}] and optionally other: true. IDs are unique across the card.",
        ToolOptions::default(),
        stage_question,
    )
    .add_systems(AgentPass, restrict_card_tools.in_set(PrepareSystems::Edit));
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QuestionArgs {
    blocking: Option<bool>,
    // Keep the common tool schema compact. Decode and validate the full question in Rust.
    #[schemars(with = "Vec<serde_json::Value>")]
    questions: Vec<Question>,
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
    let blocking = called.args.blocking.unwrap_or(true);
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
            let id = Uuid::new_v4();
            StagedReply::stage_card(
                world,
                agent,
                index,
                CardPart::Question { id, blocking, form },
            )?;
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
