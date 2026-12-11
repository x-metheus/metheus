//! Named JSON payloads passed to the daemon's stream transport.

use serde::Serialize;

#[derive(Clone)]
pub struct StreamEvent {
    pub id: Option<i64>,
    pub name: std::borrow::Cow<'static, str>,
    pub data: String,
}

impl StreamEvent {
    pub(crate) fn json(name: &'static str, value: impl Serialize) -> Self {
        Self {
            id: None,
            name: name.into(),
            data: serde_json::to_string(&value).expect("stream event serializes"),
        }
    }
}
