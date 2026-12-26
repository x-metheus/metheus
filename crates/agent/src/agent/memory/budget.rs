use std::sync::Arc;

use rig_core::catalog::ModelSpec;
use rig_core::completion::{AssistantContent, Message};
use rig_core::message::{ToolResultContent, UserContent};
use rig_harness::rig_memory::request_tokens;

const ALIAS_INPUT_TOKENS: u64 = 65_536;

pub(super) fn input_limit(spec: &ModelSpec, reserve: u64) -> u64 {
    let limit = spec.input_limit().map_or(ALIAS_INPUT_TOKENS, u64::from);
    let window = spec.context_window.map_or(limit, u64::from);
    limit
        .min(window.saturating_sub(reserve))
        .saturating_sub((limit / 8).min(8_192))
}

pub(super) fn output_reserve(spec: &ModelSpec, requested: Option<u64>) -> u64 {
    let window = spec.context_window.map_or(ALIAS_INPUT_TOKENS, u64::from);
    requested.unwrap_or_else(|| {
        let fallback = if spec.context_window.is_some() {
            4_096
        } else {
            1_024
        };
        spec.output_limit()
            .map_or(fallback, u64::from)
            .min(window / 4)
    })
}

pub(super) fn text_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(2)
}

pub(super) fn history_tokens(messages: &[Arc<Message>]) -> u64 {
    messages.iter().map(message_tokens).sum()
}

pub(super) fn message_tokens(message: &Arc<Message>) -> u64 {
    let plain: usize = match &**message {
        Message::User { content } => content
            .iter()
            .filter_map(UserContent::as_text)
            .map(str::len)
            .sum(),
        Message::Assistant(reply) => reply
            .content
            .iter()
            .filter_map(AssistantContent::as_text)
            .map(str::len)
            .sum(),
        Message::System { content } => content.len(),
    };
    let estimate = request_tokens((None, None), std::slice::from_ref(message), None);
    let tool_text = match &**message {
        Message::User { content } => content
            .iter()
            .filter_map(UserContent::as_tool_result)
            .map(|result| {
                let body = result
                    .content
                    .iter()
                    .map(|part| match part {
                        ToolResultContent::Text(text) => tool_result_headroom(&text.text),
                        ToolResultContent::Json { value } => {
                            tool_result_headroom(&value.to_string())
                        }
                        ToolResultContent::Image(_) => 0,
                    })
                    .sum::<u64>();
                body + text_tokens(&result.call.to_string())
                    + text_tokens(result.name.as_str())
                    + 12
            })
            .sum(),
        Message::Assistant(reply) => {
            // Rig's estimate covers canonical text and call arguments. Account
            // for replay-only payloads too, especially signed/encrypted reasoning.
            let native = reply
                .content
                .iter()
                .filter_map(|part| match part {
                    AssistantContent::Opaque(opaque) if opaque.replay => Some(&opaque.item),
                    AssistantContent::Reasoning(_) => part.native_item(),
                    _ => None,
                })
                .map(|item| {
                    let serialized = item.to_string();
                    text_tokens(&serialized) + tool_result_headroom(&serialized)
                })
                .sum::<u64>();
            native
                + reply
                    .tool_calls()
                    .map(|call| {
                        text_tokens(&call.id.to_string())
                            + tool_result_headroom(
                                &serde_json::to_string(&call.function.arguments)
                                    .expect("serialize tool arguments"),
                            )
                            + 12
                    })
                    .sum::<u64>()
        }
        Message::System { .. } => 0,
    };
    estimate
        .max((plain as u64).div_ceil(2))
        .saturating_add(tool_text)
        + 12
}

fn tool_result_headroom(text: &str) -> u64 {
    // Rig already counts the result using its UTF-16 text estimate. Add
    // headroom up to one token per byte for dense Unicode and long spans.
    let (unicode_bytes, unicode_units) = text
        .chars()
        .filter(|character| !character.is_ascii())
        .fold((0u64, 0u64), |(bytes, units), character| {
            (
                bytes + character.len_utf8() as u64,
                units + character.len_utf16() as u64,
            )
        });
    let encoded = text
        .as_bytes()
        .split(|byte| !byte.is_ascii_alphanumeric() && !b"+/=_-".contains(byte))
        .filter(|span| span.len() > 128)
        .map(|span| span.len() as u64)
        .sum::<u64>();
    let baseline = (unicode_units + encoded) * 2 / 7;
    (unicode_bytes + encoded).saturating_sub(baseline)
}
