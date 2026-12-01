use std::sync::Arc;

use rig_core::catalog::ModelSpec;
use rig_core::completion::{AssistantContent, Message};
use rig_core::message::UserContent;
use rig_harness::rig_memory::request_tokens;

const ALIAS_INPUT_TOKENS: u64 = 8_192;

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
    estimate.max((plain as u64).div_ceil(2)) + 12
}
