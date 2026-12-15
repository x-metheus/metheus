use rig_harness::prelude::{
    App, AppToolsExt, CallOf, Component, Conversation, Decider, Decision, On, Query, Res,
    SystemPrompt, ToolCalled, ToolExecutionError, ToolOptions, ToolResult,
};
use schemars::JsonSchema;
use serde::Deserialize;

use super::conversation::{ModelUserInput, UserMessageOrigin};
use super::recovery::Journal;
use super::tool_discovery::{Loading, Native};
use metheus_daemon_core::duties::{Change, MAX_DUTIES_BYTES, Update};
use metheus_daemon_core::logging::agent_wait;

pub(super) const SET_DUTIES: &str = "set_bot_duties";
const POLICY: &str = "Follow saved duties. For explicit ongoing changes in the latest user text call set_bot_duties once. \
    Clarify ambiguity. Confirm only on success. Explain if unavailable. \
    Clicks and one-off requests never set duties or UserMemory defaults.";

pub(super) fn system_prompt(duties: Option<&str>) -> SystemPrompt {
    SystemPrompt(match duties {
        // Rig trims the role text. Keep the exact editable passages inside its boundaries.
        Some(duties) => format!("{POLICY}\n\n<bot_duties>\n{duties}\n</bot_duties>"),
        None => POLICY.to_owned(),
    })
}

pub(super) fn register(app: &mut App) {
    Native::root_only(Loading::Deferred, SET_DUTIES, "Set this Bot's duties")
        .aliases(&["ongoing duties", "职责", "长期任务"])
        .register(app);
    app.add_open_tool(
        SET_DUTIES,
        "Add, replace or remove this Bot's ongoing duties in one call. If over 8192 bytes, ask what to remove.",
        ToolOptions::default(),
        stage_update,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DutyArgs {
    /// Append each new duty on its own line. Replace or remove only exact, unique,
    /// non-overlapping passages of the duties as they were before this call.
    changes: Vec<Change>,
    /// Exact quote from the latest user text. Include the instruction for any added or
    /// replaced duties, as it authorizes later work.
    evidence: String,
}

#[derive(Component, Default)]
pub(super) struct DutyTurn {
    pub(super) update: Option<Update>,
}

fn stage_update(
    called: On<ToolCalled<DutyArgs>>,
    mut decisions: Query<&mut Decision>,
    inputs: Query<(&CallOf, &ModelUserInput, &UserMessageOrigin)>,
    conversations: Query<&Conversation>,
    mut turns: Query<&mut DutyTurn>,
    journal: Res<Journal>,
) {
    let Ok(mut decision) = decisions.get_mut(called.call) else {
        return;
    };
    if decision.is_decided() {
        return;
    }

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
            if turn.update.is_none()
                && !evidence.is_empty()
                && evidence.len() <= MAX_DUTIES_BYTES
                && text.contains(evidence) =>
        {
            let update = Update {
                changes: called.args.changes.clone(),
                evidence: evidence.to_owned(),
                source,
            };
            match agent_wait("check_duties", || journal.store.check_duties(&update)) {
                Ok(()) => {
                    turn.update = Some(update);
                    ToolResult::success(
                        "The duties will be saved with your completed reply.".into(),
                    )
                }
                Err(reason) => ToolResult::failed(ToolExecutionError::refused(reason)),
            }
        }
        _ => ToolResult::failed(ToolExecutionError::refused(
            "Duties require one update per turn and an exact quote of the user's explicit \
             instruction from the latest message text.",
        )),
    };
    decision.decide(Decider::plugin(SET_DUTIES), result);
}
