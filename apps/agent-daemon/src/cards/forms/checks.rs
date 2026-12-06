use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use serde_json::Value;

const EMAIL_PATTERN: &str = r"^[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}$";
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(EMAIL_PATTERN).expect("valid email pattern"));

fn conditions(component: &Value) -> impl Iterator<Item = &Value> {
    component["@checks"].as_array().into_iter().flatten()
}

pub(super) fn validate_definitions(component: &Value) -> Result<(), &'static str> {
    if component["component"] == "Button"
        && component.get("@checks").is_some()
        && !super::super::actions::is_response_button(component)
    {
        return Err("Only a response button can have checks.");
    }
    conditions(component).try_for_each(|rule| validate_condition(&rule["condition"]))
}

fn validate_condition(value: &Value) -> Result<(), &'static str> {
    if let Some(name) = value["@call"].as_str() {
        match name {
            "required" | "length" | "numeric" | "email" | "and" | "or" | "not" => {}
            "regex" => {
                let pattern = value["args"]["pattern"]
                    .as_str()
                    .ok_or("A regex check needs a literal pattern.")?;
                if compile_pattern(pattern).is_none() {
                    return Err("Use a supported regex check pattern of at most 256 characters.");
                }
            }
            _ => return Err("Checks support validation and logical functions only."),
        }
        validate_condition(&value["args"])?;
    } else if let Some(fields) = value.as_object() {
        fields.values().try_for_each(validate_condition)?;
    } else if let Some(items) = value.as_array() {
        items.iter().try_for_each(validate_condition)?;
    }
    Ok(())
}

fn compile_pattern(pattern: &str) -> Option<Regex> {
    if pattern.chars().count() > 256 {
        return None;
    }
    RegexBuilder::new(pattern)
        .size_limit(128 * 1024)
        .build()
        .ok()
}

pub(super) fn validate_response(component: &Value, data: &Value) -> Result<(), String> {
    for rule in conditions(component) {
        if condition(&rule["condition"], data) != Some(true) {
            let id = component["id"].as_str().unwrap_or_default();
            let message = rule["message"]
                .as_str()
                .unwrap_or("The value failed a form check.");
            return Err(format!("{id}: {message}"));
        }
    }
    Ok(())
}

fn resolve<'a>(value: &'a Value, data: &'a Value) -> &'a Value {
    match value["@path"].as_str() {
        Some(path) => data.pointer(path).unwrap_or(&Value::Null),
        None => value,
    }
}

fn condition(expression: &Value, data: &Value) -> Option<bool> {
    // Interpret directives only in card-authored expressions, never inside resolved values.
    let Some(call) = expression["@call"].as_str() else {
        let value = resolve(expression, data);
        return value.as_bool().or_else(|| value["valid"].as_bool());
    };
    let args = &expression["args"];
    let value = resolve(&args["value"], data);
    Some(match call {
        "required" => {
            !value.is_null()
                && value.as_str() != Some("")
                && !value.as_array().is_some_and(Vec::is_empty)
        }
        "regex" => {
            let text = value.as_str()?;
            text.chars().take(4097).count() <= 4096
                && compile_pattern(args["pattern"].as_str()?)?.is_match(text)
        }
        "length" => {
            let length = value
                .as_str()
                .map(|text| text.encode_utf16().count())
                .or_else(|| value.as_array().map(Vec::len))?;
            length >= args["min"].as_u64().unwrap_or(0) as usize
                && length <= args["max"].as_u64().unwrap_or(u64::MAX) as usize
        }
        "numeric" => {
            let number = number(value)?;
            number >= args["min"].as_f64().unwrap_or(f64::NEG_INFINITY)
                && number <= args["max"].as_f64().unwrap_or(f64::INFINITY)
        }
        "email" => EMAIL.is_match(value.as_str()?),
        "and" | "or" => {
            let mut all = true;
            let mut any = false;
            for operand in args["values"].as_array()? {
                let valid = condition(operand, data)?;
                all &= valid;
                any |= valid;
            }
            if call == "and" { all } else { any }
        }
        "not" => !condition(&args["value"], data)?,
        _ => return None,
    })
}

pub(super) fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|number| number.is_finite())
}
