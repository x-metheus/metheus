//! Compact the outbound copy of a turn once Rig has collected its tool results.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use rig_core::conversation::{Author, Conversation, MessageId};
use rig_core::message::{CallId, Message, ToolResultContent, UserContent};

use super::budget::message_tokens;
use crate::agent::conversation::interim_text;

// Keep a small excerpt when the request is under pressure. Each result gets a
// single marker, including a result containing many blocks or an image.
const RESULT_BYTES: usize = 1024;
const OMITTED: &str = "[Tool result truncated to fit the model context]";
const OMITTED_ERROR: &str = "[Tool error details truncated to fit the model context]";

pub(super) fn has_results(messages: &[Arc<Message>]) -> bool {
    messages.iter().any(|message| {
        matches!(&**message, Message::User { content }
            if content.iter().any(|part| part.as_tool_result().is_some()))
    })
}

/// Fit the current turn into `budget`, after the caller sets aside its fixed context.
/// Rig's `history` is a request view, so these edits never change the conversation.
pub(super) fn compact(
    history: &mut Conversation,
    start: usize,
    budget: u64,
    protected: &[CallId],
    committed: impl Fn(MessageId) -> bool,
) -> bool {
    let cost = |history: &Conversation| {
        history.messages()[start..]
            .iter()
            .map(message_tokens)
            .sum::<u64>()
    };
    if cost(history) <= budget {
        return true;
    }

    truncate_results(history, start, RESULT_BYTES, protected);
    if cost(history) > budget {
        // Give up excerpts before removing a whole exchange.
        truncate_results(history, start, OMITTED_ERROR.len(), protected);
    }
    while cost(history) > budget {
        let Some(group) = oldest_group(history.messages(), start, protected) else {
            return false;
        };
        // The durable copy is excluded while its live entry is in this request.
        // Keep exactly the text shown to the user when dropping its tool exchange.
        let interim = group
            .clone()
            .filter_map(|index| {
                let mut entry = history.entry(index)?;
                if !committed(entry.id?) {
                    return None;
                }
                let Message::Assistant(reply) = &*entry.message else {
                    return None;
                };
                entry.message = Arc::new(Message::assistant(interim_text(reply)?));
                Some(entry)
            })
            .collect::<Vec<_>>();
        history.splice(group, interim, Author::plugin("tool-context"));
    }
    true
}

fn truncate_results(history: &mut Conversation, start: usize, bytes: usize, protected: &[CallId]) {
    for index in start..history.messages().len() {
        if !has_results(&history.messages()[index..index + 1]) {
            continue;
        }
        let mut entry = history
            .entry(index)
            .expect("tool result belongs to request history");
        let Message::User { content } = Arc::make_mut(&mut entry.message) else {
            unreachable!("tool results are user messages")
        };
        for part in content {
            if let UserContent::ToolResult(result) = part
                && !protected.contains(&result.call)
            {
                // Chat Completions and Responses have no tool-output error flag.
                let marker = if result.is_error {
                    OMITTED_ERROR
                } else {
                    OMITTED
                };
                truncate(&mut result.content, bytes, marker);
            }
        }
        if entry.message != history.messages()[index] {
            history.splice(index..index + 1, [entry], Author::plugin("tool-context"));
        }
    }
}

fn truncate(content: &mut Vec<ToolResultContent>, bytes: usize, marker: &str) {
    let total = content
        .iter()
        .map(|part| match part {
            ToolResultContent::Text(text) => text.text.len(),
            ToolResultContent::Json { value } => value.to_string().len(),
            ToolResultContent::Image(_) => RESULT_BYTES + 1,
        })
        .sum::<usize>();
    if total.saturating_add(content.len().saturating_sub(1) * 12) <= bytes {
        return;
    }
    // When a result has native blocks, leave them intact and let the group
    // removal phase handle pressure from those blocks.
    if content.iter().any(|part| match part {
        ToolResultContent::Text(text) => text.native.is_some(),
        ToolResultContent::Image(image) => image.native.is_some(),
        ToolResultContent::Json { .. } => false,
    }) {
        return;
    }
    let mut excerpt = String::new();
    let limit = bytes.saturating_sub(marker.len() + 1);
    for part in content.iter() {
        if excerpt.len() == limit {
            break;
        }
        let text = part.to_text("");
        let end = text.floor_char_boundary(limit - excerpt.len());
        excerpt.push_str(&text[..end]);
        if end < text.len() {
            break;
        }
    }
    if !excerpt.is_empty() {
        excerpt.push('\n');
    }
    excerpt.push_str(marker);
    *content = vec![ToolResultContent::text(excerpt)];
}

fn oldest_group(
    messages: &[Arc<Message>],
    start: usize,
    protected: &[CallId],
) -> Option<Range<usize>> {
    for index in start..messages.len() {
        let Message::Assistant(reply) = &*messages[index] else {
            continue;
        };
        let mut calls: HashSet<_> = reply.tool_calls().map(|call| &call.id).collect();
        if calls.is_empty() || protected.iter().any(|id| calls.contains(id)) {
            continue;
        }
        for (result_index, message) in messages.iter().enumerate().skip(index + 1) {
            let Message::User { content } = &**message else {
                break;
            };
            if content.is_empty()
                || !content.iter().all(|part| {
                    part.as_tool_result()
                        .is_some_and(|result| calls.remove(&result.call))
                })
            {
                break;
            }
            if calls.is_empty() {
                // Responses also permits reasoning in a preceding assistant
                // message. Within the calling message it leaves with the call.
                let mut first = index;
                if let Some(origin) = reply
                    .origin
                    .as_ref()
                    .filter(|origin| origin.api.as_str() == "openai.responses")
                {
                    while first > start
                        && matches!(&*messages[first - 1], Message::Assistant(previous)
                            if previous.origin.as_ref().is_some_and(|previous| {
                                previous.same_model(&origin.api, &origin.provider, &origin.model)
                            }) && !previous.content.is_empty()
                                && previous.content.iter().all(|part| part.native_item()
                                    .is_some_and(|item| item["type"] == "reasoning")))
                    {
                        first -= 1;
                    }
                }
                return Some(first..result_index + 1);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
