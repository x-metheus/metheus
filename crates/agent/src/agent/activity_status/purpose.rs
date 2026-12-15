//! Decode display metadata at the Rig boundary. Only `operation` crosses into
//! execution, approval and receipt construction. Rig keeps the original call.

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, de::Error};

pub(in crate::agent) const PURPOSE: &str = "One short phrase in the Conversation's language saying what this call is for, shown to the user while it runs. No tool names or secrets.";

/// Serde's `flatten` would hand `T` only the fields it knows, silently
/// dropping misspelled arguments even when `T` denies unknown fields. Remove
/// `purpose` and decode the remaining object strictly as `T` instead.
#[derive(Clone, JsonSchema)]
pub(in crate::agent) struct WithPurpose<T> {
    #[serde(default, rename = "purpose")]
    #[schemars(description = PURPOSE)]
    _purpose: Option<String>,
    #[serde(flatten)]
    pub(in crate::agent) operation: T,
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for WithPurpose<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = serde_json::Value::deserialize(deserializer)?;
        let purpose = match value
            .as_object_mut()
            .and_then(|object| object.remove("purpose"))
        {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(purpose)) => Some(purpose),
            Some(_) => return Err(D::Error::custom("`purpose` must be a string")),
        };
        Ok(Self {
            _purpose: purpose,
            operation: T::deserialize(value).map_err(D::Error::custom)?,
        })
    }
}
