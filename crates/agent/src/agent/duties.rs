use super::tool_discovery::{Loading, Native};
use rig_harness::prelude::{
    App, AppToolsExt, CallOf, Component, Conversation, Decider, Decision, On, Query, SystemPrompt,
    ToolCalled, ToolExecutionError, ToolOptions, ToolResult,
};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::conversation::{ModelUserInput, UserMessageOrigin};
use metheus_daemon_core::duties::Update;

pub(super) const SET_DUTIES: &str = "set_bot_duties";
const MAX_DUTIES_BYTES: usize = 8192;
const POLICY: &str = "Follow saved duties. For explicit ongoing changes in the latest user text call set_bot_duties once. \
    Clarify ambiguity. Confirm only on success. Explain if unavailable. \
    Clicks and one-off requests never set duties or UserMemory defaults.";

pub(super) fn system_prompt(duties: Option<&str>) -> SystemPrompt {
    SystemPrompt(match duties {
        Some(duties) => format!("{POLICY}\n\nCurrent ongoing Bot duties:\n{duties}"),
        None => POLICY.to_owned(),
    })
}

pub(super) fn register(app: &mut App) {
    Native::root_only(Loading::Deferred, SET_DUTIES, "Set this Bot's duties")
        .aliases(&["ongoing duties", "职责", "长期任务"])
        .register(app);
    app.add_open_tool(
        SET_DUTIES,
        "Replace this Bot's ongoing duties.",
        ToolOptions::default(),
        stage_update,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DutyArgs {
    /// All retained and new duties, max 8192 UTF-8 bytes.
    duties: String,
    /// Exact contiguous instruction from latest user text.
    evidence: String,
}

#[derive(Component, Default)]
pub(super) struct DutyTurn {
    pub(super) replacement: Option<Update>,
}

fn stage_update(
    called: On<ToolCalled<DutyArgs>>,
    mut decisions: Query<&mut Decision>,
    inputs: Query<(&CallOf, &ModelUserInput, &UserMessageOrigin)>,
    conversations: Query<&Conversation>,
    mut turns: Query<&mut DutyTurn>,
) {
    let Ok(mut decision) = decisions.get_mut(called.call) else {
        return;
    };
    if decision.is_decided() {
        return;
    }

    let duties = called.args.duties.trim();
    let evidence = called.args.evidence.trim();
    let input = inputs.get(called.call).ok().and_then(
        |(&CallOf(turn), &input, &UserMessageOrigin(source))| {
            Some((
                turns.get_mut(turn).ok()?,
                input.text(conversations.get(called.agent).ok()?)?,
                source,
            ))
        },
    );
    let result = match input {
        Some((mut turn, text, source))
            if turn.replacement.is_none()
                && !duties.is_empty()
                && duties.len() <= MAX_DUTIES_BYTES
                && !evidence.is_empty()
                && evidence.len() <= MAX_DUTIES_BYTES
                && text.contains(evidence) =>
        {
            turn.replacement = Some(Update {
                duties: duties.to_owned(),
                evidence: evidence.to_owned(),
                source,
            });
            ToolResult::success("The duties will be saved with your completed reply.".into())
        }
        _ => ToolResult::failed(ToolExecutionError::refused(
            "Duties require one nonempty replacement and an exact quote of the user's explicit \
             instruction from the latest message text.",
        )),
    };
    decision.decide(Decider::plugin(SET_DUTIES), result);
}
