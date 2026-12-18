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
                frames.map_ok(|frame| checked_start(&frame.as_str()).unwrap_or(frame))
            }))
        })
    }
}

fn checked_start(text: &str) -> Option<WireFrame> {
    // Match Rig's last-key semantics for the envelope, but borrow the whole
    // input token. Never infer whether a fragment was synthesized from its text.
    type Fields<'a> = HashMap<String, &'a RawValue>;
    let fields: Fields<'_> = serde_json::from_str(text).ok()?;
    let block: Fields<'_> = serde_json::from_str(fields.get("content_block")?.get()).ok()?;
    let input = block.get("input")?.get();
    let mut event: Value = serde_json::from_str(text).ok()?;
    if event["type"] != "content_block_start"
        || event["content_block"]["type"] != "tool_use"
        || event["content_block"]["name"] != NAME
        || event["content_block"]["input"]
            .as_object()
            .is_some_and(|map| map.is_empty())
        || AskArguments::valid(input)
    {
        return None;
    }
    // Remove the invalid announcement only. With no deltas the empty input
    // fails the ordinary Ask grammar. Rig still owns delta precedence and IDs.
    event["content_block"]["input"] = serde_json::json!({});
    Some(WireFrame::Text(event.to_string()))
}
