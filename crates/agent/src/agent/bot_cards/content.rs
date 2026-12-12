use metheus_daemon_core::cards::graph::DataScope;
use pulldown_cmark::{Event, Parser, Tag};
use serde_json::Value;
use svgtypes::PathParser;

use super::{CATALOG, ComponentInput};

/// Validate literals when staging each batch, then bound content against the
/// final data in each rendered instance. User edits never enter this check.
pub(super) fn validate(input: &ComponentInput, scope: Option<DataScope<'_>>) -> Result<(), String> {
    match input.component.as_str() {
        "Text" => markdown(&input.properties["text"], scope),
        "Icon" => icon(&input.properties["name"], scope),
        _ => Ok(()),
    }
}

fn markdown(value: &Value, scope: Option<DataScope<'_>>) -> Result<(), String> {
    let text = if let Some(path) = value.get("@path").and_then(Value::as_str) {
        scope
            .and_then(|scope| scope.pointer(path))
            .and_then(Value::as_str)
    } else if value.get("@call").and_then(Value::as_str) == Some("formatString") {
        return markdown(&value["args"]["value"], scope);
    } else {
        value.as_str()
    };
    if let Some(text) = text
        && text.contains(['<', '['])
        && Parser::new(text).any(|event| match event {
            Event::Html(_) | Event::InlineHtml(_) => true,
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                !dest_url.split_once("://").is_some_and(|(scheme, _)| {
                    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
                })
            }
            _ => false,
        })
    {
        return Err(
            "Use Markdown without raw HTML and only HTTP or HTTPS links. Put code samples in backticks or fenced blocks.".into(),
        );
    }
    Ok(())
}

fn icon(name: &Value, scope: Option<DataScope<'_>>) -> Result<(), String> {
    let invalid = "Use valid SVG path data for svgPath, without an SVG document or markup.";
    let name = if let Some(path) = name.get("@path").and_then(Value::as_str) {
        let Some(scope) = scope else { return Ok(()) };
        scope.pointer(path).ok_or(invalid)?
    } else {
        name
    };
    if name.is_string() {
        let choices = &CATALOG.components["Icon"]["properties"]["name"]["oneOf"];
        if choices.as_array().is_some_and(|options| {
            options.iter().any(|option| {
                option["enum"]
                    .as_array()
                    .is_some_and(|names| names.contains(name))
            })
        }) {
            return Ok(());
        }
        return Err("Use a registered icon name or a validated svgPath.".into());
    }
    if name.as_object().is_none_or(|fields| fields.len() != 1) {
        return Err(invalid.into());
    }
    let path = &name["svgPath"];
    let path = if let Some(pointer) = path.get("@path").and_then(Value::as_str) {
        let Some(scope) = scope else { return Ok(()) };
        scope.pointer(pointer).ok_or(invalid)?
    } else {
        path
    };
    let path = path.as_str().ok_or(invalid)?;
    if path.trim().is_empty() || PathParser::from(path).any(|segment| segment.is_err()) {
        return Err(invalid.into());
    }
    Ok(())
}
