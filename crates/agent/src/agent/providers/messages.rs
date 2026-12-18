//! Rig 0.47.1 decodes announced Messages inputs into Value before emitting
//! Arguments. Check them on Rig's framed reply while duplicate keys still exist.

use std::collections::HashMap;

use futures::TryStreamExt;
use rig_core::{
    driver::{Exchange, Opening, Transport},
    http_client::DynHttpClient,
    providers::anthropic::Messages,
    wire::{Encoded, WireFrame},
};
use serde_json::{Value, value::RawValue};

use super::super::collaboration::{AskArguments, NAME};

#[derive(Clone)]
pub(super) struct CheckedInputs(pub DynHttpClient);

impl Transport<Messages> for CheckedInputs {
    fn send(&self, payload: Encoded, exchange: Exchange) -> Opening<WireFrame> {
        let opening = Transport::<Messages>::send(&self.0, payload, exchange);
        Opening::new(async move {
            Ok(opening.await?.map_frames(|frames| {
                frames.map_ok(|frame| checked_frame(&frame.as_str()).unwrap_or(frame))
            }))
        })
    }
}

// Match Rig's last-key semantics for the envelope, retaining each input token.
type Fields<'a> = HashMap<String, &'a RawValue>;

fn checked_frame(text: &str) -> Option<WireFrame> {
    let fields: Fields<'_> = serde_json::from_str(text).ok()?;
    if !fields.contains_key("content_block") && !fields.contains_key("content") {
        return None;
    }
    // MessagesDecoder::whole also opens blocks, even on a streaming reply.
    let mut event: Value = serde_json::from_str(text).ok()?;
    let changed = match event["type"].as_str()? {
        "content_block_start" => {
            clear_invalid(&mut event["content_block"], fields.get("content_block")?)
        }
        "message" => {
            let originals: Vec<&RawValue> =
                serde_json::from_str(fields.get("content")?.get()).ok()?;
            let mut changed = false;
            for (block, original) in event["content"].as_array_mut()?.iter_mut().zip(originals) {
                changed |= clear_invalid(block, original);
            }
            changed
        }
        _ => false,
    };
    changed.then(|| WireFrame::Text(event.to_string()))
}

fn clear_invalid(block: &mut Value, original: &RawValue) -> bool {
    if block["type"] != "tool_use"
        || block["name"] != NAME
        || block["input"].as_object().is_some_and(|map| map.is_empty())
    {
        return false;
    }
    if let Ok(fields) = serde_json::from_str::<Fields<'_>>(original.get())
        && let Some(input) = fields.get("input")
        && AskArguments::valid(input.get())
    {
        return false;
    }
    // With no deltas the empty input fails the ordinary Ask grammar. Rig
    // still owns delta precedence, call identity, and tool refusal.
    block["input"] = serde_json::json!({});
    true
}
