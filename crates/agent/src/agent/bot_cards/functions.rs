//! Validate expressions without executing client code or interpreting bound data as directives.

use super::{CATALOG, DataScope, DirectiveValidation, check_schema};
use metheus_daemon_core::cards::interpolation;
use serde_json::{Value, json};

pub(super) fn validate(
    call: &Value,
    validation: &mut DirectiveValidation<'_, '_>,
    depth: usize,
) -> Result<(), String> {
    let data = validation.data;
    check_schema(&CATALOG.definitions["FunctionCall"], call)?;
    let name = call["@call"].as_str().ok_or("Invalid function name.")?;
    let args = &call["args"];
    if name == "@index" {
        if !validation.relative || call.get("catalogId").is_some() {
            return Err("@index requires a List template and no catalogId.".into());
        }
        if call.get("args").is_none() {
            return Ok(());
        }
        let offset = &args["offset"];
        if args
            .as_object()
            .is_none_or(|fields| fields.keys().any(|key| key != "offset"))
            || (args.get("offset").is_some()
                && !argument(offset, data).is_number()
                && !(data.is_none() && offset.get("@path").is_some()))
        {
            return Err(
                "Invalid arguments for '@index': expected an optional numeric offset.".into(),
            );
        }
        return Ok(());
    }
    let schema = CATALOG.functions.get(name).ok_or_else(|| {
        format!("Unsupported function '{name}'. Use card_components for supported functions.")
    })?;
    let invalid = |reason: String| format!("Invalid arguments for '{name}': {reason}");
    check_schema(schema, args).map_err(invalid)?;
    // Dynamic slots admit call objects on the wire. Check that the declared
    // result of each call also fits the receiving slot once evaluated.
    let resolved = args
        .as_object()
        .expect("validated function arguments")
        .iter()
        .map(|(key, value)| (key.clone(), argument(value, data)))
        .collect::<serde_json::Map<_, _>>();
    check_schema(schema, &Value::Object(resolved)).map_err(invalid)?;
    if name == "formatString" {
        let template = &args["value"];
        if data.is_none() && template.get("@path").is_some() {
            return Ok(());
        }
        let template = template.as_str()
            .or_else(|| data?.pointer(template["@path"].as_str()?)?.as_str())
            .ok_or("formatString requires a literal template or a binding to a string in the initial data model.")?;
        for part in interpolation::parse(template, depth)? {
            validation.check(&part, depth + 1)?;
        }
    }
    Ok(())
}

fn argument(value: &Value, data: Option<DataScope<'_>>) -> Value {
    if let Some(items) = value.as_array() {
        return Value::Array(items.iter().map(|item| argument(item, data)).collect());
    }
    if let Some(path) = value["@path"].as_str()
        && let Some(bound) = data.and_then(|scope| scope.pointer(path))
    {
        return match bound {
            Value::Object(_) => json!({}),
            Value::Array(_) => json!([]),
            _ => bound.clone(),
        };
    }
    let Some(name) = value["@call"].as_str() else {
        return value.clone();
    };
    if name == "@index" {
        return json!(0);
    }
    match CATALOG
        .functions
        .get(name)
        .and_then(|schema| schema["returnType"].as_str())
    {
        Some("string") => json!(""),
        Some("number") => json!(0),
        // The renderer coerces a validation result to its valid flag.
        Some("boolean" | "validationResult") => json!(false),
        _ => value.clone(), // The recursive directive walk reports unsupported names.
    }
}
