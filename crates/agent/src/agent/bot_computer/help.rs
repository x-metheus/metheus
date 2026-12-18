use super::{AbortOnDrop, Computer, HelpReason, Loading, Native, Observation, Origin, UNAVAILABLE};
use bevy_tasks::AsyncComputeTaskPool;
use metheus_daemon_core::store::timeline::HelpStatus;
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;

pub(super) const NAME: &str = "bot_computer_request_help";

pub(super) fn register(app: &mut App) {
    Native::shared(
        Loading::Deferred,
        NAME,
        "Ask for human Takeover on this Bot Screen for verification or a visual step",
    )
    .aliases(&["Takeover", "verification", "human help", "接管", "人工验证"])
    .register(app);
    app.add_open_tool(NAME,
        "Pause this step and offer Takeover or cancellation in the Conversation. Explain what the user must do in the active window in their language. Use for sign-in, verification and visual prompts you cannot interpret. Never ask for secrets in chat or submit the blocked action alongside this call.",
        ToolOptions { footprint: Some(Touches::Independent) }, called);
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Help {
    reason: String,
}

#[derive(Component)]
pub(in crate::agent) struct Cancelled;

fn called(
    called: On<ToolCalled<crate::agent::activity_status::WithPurpose<Help>>>,
    computer: Res<Computer>,
    origin: Origin,
    roots: crate::agent::approvals::RootCalls,
    (runtime, wake): (Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    let mut call = commands.entity(called.call);
    let Ok((access, _)) = origin.resolve(called.call, called.agent, NAME) else {
        call.insert(Outcome::refused(UNAVAILABLE));
        return;
    };
    let reason = called.args.operation.reason.trim();
    if reason.is_empty() || reason.chars().count() > 1000 {
        call.insert(Outcome::refused(
            "Explain why help is needed in 1 to 1000 characters.",
        ));
        return;
    }
    let reason = HelpReason::Request {
        text: reason.to_owned(),
    };
    let computer = computer.0.clone();
    let job = runtime.0.spawn(roots.scope(called.call, async move {
        computer
            .request_help(access.bot, access.control, access.revision, reason)
            .await
    }));
    let abort = AbortOnDrop(job.abort_handle());
    call.insert(Running::spawn(
        AsyncComputeTaskPool::get(),
        &wake,
        async move {
            let _abort = abort;
            Observation::Help(job.await.unwrap_or(HelpStatus::Stale))
        },
    ));
}

pub(super) fn answered(
    status: HelpStatus,
    agent: Entity,
    turn: Entity,
    call: Entity,
    commands: &mut Commands,
) {
    if status == HelpStatus::Cancelled {
        // A refusal would call the model again. Stop just this turn, leaving
        // other work (including child agents) untouched.
        commands.entity(turn).insert(Cancelled);
        commands.trigger(StopTurn::plugin_alone(
            agent,
            NAME,
            "User cancelled the blocked work. Do not retry.",
        ));
    } else {
        let outcome = if status == HelpStatus::HandedBack {
            Outcome::from(super::ToolResult::success(serde_json::json!({
                "status": "handback",
                "instruction": "Inspect the current screen, account, permissions and completed steps before continuing. Do not assume verification succeeded. Never repeat an uncertain submission without confirmation."
            }).into()))
        } else {
            Outcome::refused(UNAVAILABLE)
        };
        commands.entity(call).insert(outcome);
    }
}
