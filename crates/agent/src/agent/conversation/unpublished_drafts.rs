use rig_core::completion::Message;
use rig_harness::prelude::*;

use super::BotAgent;

const MARKER: &str = "[Unsent draft. The user never saw this reply.]\n";

/// Both Rig continuation paths build a fresh request from the live Conversation.
/// Within this still-open Turn, only replies with tool calls can have been
/// published (as Interim Replies). A text answer from an earlier step is a draft.
/// Mark the request copy once, before memory budgeting or tool compaction.
pub(super) fn project(
    built: On<Add<ModelRequest>>,
    mut calls: Query<(&CallOf, &ForAgent, &mut ModelRequest), With<TurnCall>>,
    turns: Query<&Turn>,
    roots: Query<(), With<BotAgent>>,
) {
    let Ok((&CallOf(turn), &ForAgent(agent), mut request)) = calls.get_mut(built.entity) else {
        return;
    };
    if !roots.contains(agent) {
        return;
    }
    let (Ok(turn), Some(history)) = (turns.get(turn), &mut request.history) else {
        return;
    };
    let start = history.start_of(turn.start);
    history.edit_each(Author::plugin("unpublished-drafts"), |entry| {
        let Message::Assistant(reply) = entry.message else {
            return None;
        };
        if entry.index < start || reply.tool_calls().next().is_some() {
            return None;
        }
        let at = reply
            .content
            .iter()
            .position(|part| part.as_text().is_some_and(|text| !text.trim().is_empty()))?;
        // Keep provider-native blocks, including signed reasoning, in their original order.
        let mut draft = reply.clone();
        draft.content.insert(at, AssistantContent::text(MARKER));
        Some(Message::Assistant(draft))
    });
}
