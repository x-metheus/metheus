//! The Precheck expression evaluator operates on bounded, already-loaded values.

use std::collections::BTreeMap;
use std::io::Cursor;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) const MAX_INPUTS: usize = 4;
pub(super) const MAX_INPUT_BYTES: u64 = 64 * 1024;
const MAX_EXPRESSION_BYTES: usize = 4 * 1024;
const MAX_DEPTH: usize = 16;
const MAX_NODES: usize = 64;
const MAX_OBSERVATION_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Input {
    /// A slash-separated path to a regular Agent Workspace file.
    pub(super) path: String,
    /// A JSON document or a UTF-8 text string.
    format: Format,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize, JsonSchema)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
enum Format {
    Json,
    Text,
}

impl Input {
    pub(super) fn decode(&self, bytes: Vec<u8>) -> Result<Value, &'static str> {
        match self.format {
            Format::Json => {
                serde_json::from_slice(&bytes).map_err(|_| "A Precheck input is not valid JSON.")
            }
            Format::Text => String::from_utf8(bytes)
                .map(Value::String)
                .map_err(|_| "A Precheck input is not valid UTF-8 text."),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Expression {
    Input {
        source: usize,
        pointer: Option<String>,
    },
    Literal {
        value: Value,
    },
    Trim {
        value: Box<Self>,
    },
    Contains {
        value: Box<Self>,
        needle: String,
    },
    Eq {
        left: Box<Self>,
        right: Box<Self>,
    },
    If {
        condition: Box<Self>,
        then: Box<Self>,
        otherwise: Box<Self>,
    },
    Object {
        fields: BTreeMap<String, Self>,
    },
}

impl Expression {
    pub(super) fn compile(source: &str, inputs: &[Input]) -> Result<Self, &'static str> {
        if source.len() > MAX_EXPRESSION_BYTES {
            return Err("The Precheck expression exceeds the 4 KiB limit.");
        }
        let expression: Self = serde_json::from_str(source).map_err(
            |_| "Use a valid JSON Precheck expression with supported operations and fields.",
        )?;
        let mut remaining = MAX_NODES;
        expression.validate(inputs, 1, &mut remaining)?;
        Ok(expression)
    }

    fn validate(
        &self,
        inputs: &[Input],
        depth: usize,
        remaining: &mut usize,
    ) -> Result<(), &'static str> {
        if depth > MAX_DEPTH || *remaining == 0 {
            return Err("The Precheck expression exceeds 16 levels or 64 operations.");
        }
        *remaining -= 1;
        let mut visit = |child: &Self| child.validate(inputs, depth + 1, remaining);
        match self {
            Self::Input { source, pointer } => {
                let input = inputs
                    .get(*source)
                    .ok_or("The Precheck expression references an undeclared input.")?;
                if let Some(pointer) = pointer
                    && (input.format != Format::Json || !valid_pointer(pointer))
                {
                    return Err("Precheck pointers must be JSON Pointers on JSON inputs.");
                }
            }
            Self::Literal { .. } => {}
            Self::Trim { value } | Self::Contains { value, .. } => visit(value)?,
            Self::Eq { left, right } => {
                visit(left)?;
                visit(right)?;
            }
            Self::If {
                condition,
                then,
                otherwise,
            } => {
                visit(condition)?;
                visit(then)?;
                visit(otherwise)?;
            }
            Self::Object { fields } => {
                for child in fields.values() {
                    visit(child)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn observe(&self, inputs: &[Value]) -> Result<String, &'static str> {
        observation(self.evaluate(inputs)?)
    }

    fn evaluate(&self, inputs: &[Value]) -> Result<Value, &'static str> {
        const TEXT_REQUIRED: &str = "The Precheck expression expected a text value.";
        Ok(match self {
            Self::Input { source, pointer } => {
                let input = inputs
                    .get(*source)
                    .ok_or("The Precheck input is unavailable.")?;
                match pointer {
                    Some(pointer) => input.pointer(pointer).cloned().unwrap_or(Value::Null),
                    None => input.clone(),
                }
            }
            Self::Literal { value } => value.clone(),
            Self::Trim { value } => {
                let value = value.evaluate(inputs)?;
                Value::String(value.as_str().ok_or(TEXT_REQUIRED)?.trim().to_owned())
            }
            Self::Contains { value, needle } => {
                let value = value.evaluate(inputs)?;
                Value::Bool(value.as_str().ok_or(TEXT_REQUIRED)?.contains(needle))
            }
            Self::Eq { left, right } => {
                Value::Bool(left.evaluate(inputs)? == right.evaluate(inputs)?)
            }
            Self::If {
                condition,
                then,
                otherwise,
            } => match condition.evaluate(inputs)?.as_bool() {
                Some(true) => then.evaluate(inputs)?,
                Some(false) => otherwise.evaluate(inputs)?,
                None => return Err("The Precheck expression expected a boolean condition."),
            },
            Self::Object { fields } => Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| Ok((key.clone(), value.evaluate(inputs)?)))
                    .collect::<Result<_, &'static str>>()?,
            ),
        })
    }
}

fn valid_pointer(pointer: &str) -> bool {
    pointer.is_empty()
        || (pointer.starts_with('/')
            && pointer
                .split('~')
                .skip(1)
                .all(|part| part.starts_with(['0', '1'])))
}

pub(super) fn baseline(value: &str) -> Result<String, &'static str> {
    if value.len() > MAX_OBSERVATION_BYTES {
        return Err("The Precheck expectedJson exceeds the 8 KiB limit.");
    }
    let value =
        serde_json::from_str(value).map_err(|_| "Precheck expectedJson must be valid JSON.")?;
    observation(value)
}

fn observation(mut value: Value) -> Result<String, &'static str> {
    value.sort_all_objects();
    let mut buffer = [0; MAX_OBSERVATION_BYTES];
    let mut output = Cursor::new(buffer.as_mut_slice());
    serde_json::to_writer(&mut output, &value)
        .map_err(|_| "The Precheck observation exceeds the 8 KiB limit.")?;
    let size = output.position() as usize;
    let bytes = &buffer[..size];
    // A selected JSON value can be nested inside a result object. Check the combined depth
    // before saving the observation so the same JSON parser can read it back during Action.
    serde_json::from_slice::<Value>(bytes)
        .map_err(|_| "The Precheck observation is nested too deeply.")?;
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|_| "The Precheck observation is not valid UTF-8.")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn inputs() -> Vec<Input> {
        serde_json::from_value(json!([
            {"path": "release.json", "format": "json"},
            {"path": "status.txt", "format": "text"},
        ]))
        .unwrap()
    }

    #[test]
    fn expressions_can_test_text_and_missing_json_keys() {
        let expression = Expression::compile(
            r#"{"op":"if","condition":{"op":"contains","value":{"op":"input","source":1},"needle":"ready"},"then":{"op":"input","source":0,"pointer":"/releases/0/id~1tag"},"otherwise":{"op":"literal","value":null}}"#,
            &inputs(),
        )
        .unwrap();
        let source = json!({"releases": [{"id/tag": "v1"}]});
        assert_eq!(
            expression
                .observe(&[source.clone(), json!("ready")])
                .unwrap(),
            r#""v1""#
        );
        assert_eq!(
            expression.observe(&[source, json!("pending")]).unwrap(),
            "null"
        );
        assert_eq!(
            expression.observe(&[json!({}), json!("ready")]).unwrap(),
            "null"
        );
    }

    #[test]
    fn expressions_reject_undeclared_inputs_and_operations() {
        for expression in [
            r#"{"op":"input","source":2}"#,
            r#"{"op":"input","source":0,"pointer":"/bad~2key"}"#,
            r#"{"op":"input","source":1,"pointer":"/version"}"#,
            r#"{"op":"input","source":0,"path":"elsewhere.json"}"#,
            r#"{"op":"fetch","url":"https://example.com"}"#,
            r#"{"op":"exec","value":"some command"}"#,
        ] {
            assert!(
                Expression::compile(expression, &inputs()).is_err(),
                "{expression}"
            );
        }
    }

    #[test]
    fn expression_and_observation_limits_are_enforced() {
        let literal = json!({"op":"literal", "value":"sample"});
        let too_large = " ".repeat(MAX_EXPRESSION_BYTES + 1);
        let too_deep = (0..MAX_DEPTH).fold(
            literal.clone(),
            |value, _| json!({"op":"trim", "value": value}),
        );
        let fields: BTreeMap<_, _> = (0..MAX_NODES)
            .map(|i| (i.to_string(), literal.clone()))
            .collect();
        let too_many = json!({"op":"object", "fields": fields});
        assert!(Expression::compile(&too_large, &inputs()).is_err());
        for expression in [too_deep, too_many] {
            assert_eq!(
                Expression::compile(&expression.to_string(), &inputs()).err(),
                Some("The Precheck expression exceeds 16 levels or 64 operations."),
            );
        }

        let input = Expression::compile(r#"{"op":"input","source":1}"#, &inputs()).unwrap();
        assert_eq!(
            input
                .observe(&[Value::Null, json!("x".repeat(MAX_OBSERVATION_BYTES - 2))])
                .unwrap()
                .len(),
            MAX_OBSERVATION_BYTES
        );
        assert_eq!(
            input.observe(&[Value::Null, json!("x".repeat(MAX_OBSERVATION_BYTES - 1))]),
            Err("The Precheck observation exceeds the 8 KiB limit.")
        );
        assert!(baseline("invalid JSON").is_err());
        assert!(baseline(&too_large.repeat(2)).is_err());
    }
}
