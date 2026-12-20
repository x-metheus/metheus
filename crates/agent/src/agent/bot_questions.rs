use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::staged_reply::{ReplyAccess, StagedReply, restrict_card_tools};
use super::tool_discovery::{Eligibility, Loading, Native};
use metheus_daemon_core::cards::{AuthorizationScope, CardPart, Question, QuestionForm};

pub(crate) const ASK_QUESTION: &str = "ask_question";

pub(super) fn register(app: &mut App) {
    Native::shared(Loading::Deferred, ASK_QUESTION, "Ask the user a question")
        .aliases(&[
            "ask a question",
            "clarify",
            "choice card",
            "提问",
            "询问用户",
            "选择卡",
        ])
        .register(app);
    app.add_open_tool(
        ASK_QUESTION,
        "Group ordinary choices and short answers without lookup. Use show_card for visual choices. \
         blocking=false if optional. Unique IDs. Each {id,prompt,kind:single|multiple|text,required?:bool (default true),options?:[{id,label}],other?:bool}.",
        ToolOptions::default(),
        stage_question,
    )
    .add_systems(AgentPass, restrict_card_tools.in_set(Eligibility));
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QuestionArgs {
    blocking: Option<bool>,
    #[serde(default, rename = "authorizationScope")]
    authorization_scope: Option<AuthorizationScope>,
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
    let authorization_scope = called.args.authorization_scope.clone();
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
            if let Some(scope) = &authorization_scope {
                scope.validate()?;
            }
            StagedReply::stage_card(
                world,
                agent,
                index,
                CardPart::Question {
                    id,
                    blocking,
                    authorization_scope,
                    form,
                },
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
