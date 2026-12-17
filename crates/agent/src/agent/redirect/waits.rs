//! End only the caller's `wait` effects. Rig still owns the delegated work and reports.
use rig_basics::subagents::Awaits;
use rig_harness::prelude::*;

use super::Correction;
use crate::agent::conversation::{CardResponseInput, ContinueWork, UserMessageOrigin};

type Steering = (
    With<Incoming>,
    With<Started>,
    Without<Outcome>,
    Without<Settled>,
    Without<SupersededBy>,
    Or<(With<Correction>, With<UserMessageOrigin>)>,
    Without<CardResponseInput>,
    Without<ContinueWork>,
);

type Waits<'w, 's> = Query<
    'w,
    's,
    (Entity, &'static ForAgent, &'static mut Decision),
    (With<Awaits>, Without<Outcome>, Without<Incoming>),
>;

pub(super) fn on_acceptance(
    accepted: On<Add<Started>>,
    messages: Query<(&ForAgent, Has<Correction>), Steering>,
    mut waits: Waits,
    mut commands: Commands,
) {
    let Ok((&ForAgent(agent), correction)) = messages.get(accepted.entity) else {
        return;
    };
    for (call, waiter, mut decision) in &mut waits {
        if waiter.0 == agent {
            detach(call, correction, &mut decision, &mut commands);
        }
    }
}

// Rig queues Awaits after dispatch. Acceptance can precede that command even
// though the call has already started. Only unread input can detach a new wait.
pub(super) fn on_wait(
    added: On<Add<Awaits>>,
    messages: Query<(&ForAgent, Has<Correction>, &Decision), Steering>,
    mut waits: Waits,
    mut commands: Commands,
) {
    let Ok((call, waiter, mut decision)) = waits.get_mut(added.entity) else {
        return;
    };
    if let Some((_, correction, _)) = messages
        .iter()
        .find(|(target, _, input)| target.0 == waiter.0 && !input.is_decided())
    {
        detach(call, correction, &mut decision, &mut commands);
    }
}

fn detach(call: Entity, correction: bool, decision: &mut Decision, commands: &mut Commands) {
    let reason = if correction {
        "a parent correction"
    } else {
        "a new user message"
    };
    let result = ToolResult::success(
        format!("Wait ended because {reason} arrived. The Subagent continues in the background.")
            .into(),
    );
    // Rig's end_waits may have already decided this call with removal still queued.
    if decision.decide(Decider::plugin("wait_detach"), result) {
        commands.entity(call).remove::<Awaits>();
    }
}
