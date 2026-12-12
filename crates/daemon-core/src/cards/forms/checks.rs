use std::collections::BTreeSet;
use std::sync::LazyLock;

use metheus_protocol::bot_card::BotCardComponent;
use regex::{Regex, RegexBuilder};
use serde_json::Value;

use crate::cards::graph::DataScope;

const EMAIL_PATTERN: &str = r"^[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}$";
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(EMAIL_PATTERN).expect("valid email pattern"));

fn conditions(component: &BotCardComponent) -> impl Iterator<Item = &Value> {
    component
        .property("@checks")
        .as_array()
        .into_iter()
        .flatten()
}

pub(super) fn validate_definitions(component: &BotCardComponent) -> Result<(), &'static str> {
    if component.component == "Button"
        && component.properties.contains_key("@checks")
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

// Tokenize escapes before inspecting syntax, so e.g. `\\A` can match a literal backslash.
// Keep in sync with portableRegexTokens in botCardActions.ts.
const PORTABLE_REGEX_TOKENS: &str = r"(?:\\(?:[dDwWsSbBfnrtv^$\\.*+?()\[\]{}|/-]|x[0-9A-Fa-f]{2}|u(?:[0-9A-Ca-cE-Fe-f][0-9A-Fa-f]|[Dd][0-7])[0-9A-Fa-f]{2})|\(\?:|[^\\])";
static REGEX_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"\A{PORTABLE_REGEX_TOKENS}")).expect("valid regex token pattern")
});
static REGEX_REPEAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A\{([0-9]+)(?:,([0-9]*))?\}").expect("valid regex repetition pattern")
});
const MAX_REGEX_SIZE: usize = 256;

fn compile_pattern(pattern: &str) -> Option<Regex> {
    if pattern.chars().take(MAX_REGEX_SIZE + 1).count() > MAX_REGEX_SIZE {
        return None;
    }
    RegexBuilder::new(&portable_pattern(pattern)?)
        .size_limit(1024 * 1024)
        .build()
        .ok()
}

fn class_escape(token: &str) -> bool {
    matches!(token, r"\d" | r"\D" | r"\w" | r"\W" | r"\s" | r"\S")
}

fn portable_pattern(mut rest: &str) -> Option<String> {
    let mut pattern = String::with_capacity(rest.len());
    let mut groups = vec![0usize];
    let mut class_size = 0;
    let mut previous_class_atom = None;
    let mut range_end = false;
    let mut atom_size: usize = 0;
    let mut can_be_lazy = false;
    while !rest.is_empty() {
        let token = REGEX_TOKEN.find(rest)?.as_str();
        let in_class = class_size != 0;
        let mut emitted = token;
        let (size, repeatable, quantifier) = if in_class {
            match token {
                "]" => {
                    let size = std::mem::take(&mut class_size);
                    previous_class_atom = None;
                    (size, true, false)
                }
                "[" | "(?:" | r"\b" | r"\B" => return None,
                _ if ["&&", "--", "~~"].iter().any(|op| rest.starts_with(op)) => return None,
                _ => {
                    // A shorthand class can be a class member but cannot be a range endpoint.
                    if range_end {
                        range_end = false;
                        previous_class_atom = None;
                    } else if token == "-"
                        && let Some(previous) = previous_class_atom
                        && let Some(next) = REGEX_TOKEN.find(&rest[1..]).map(|token| token.as_str())
                        && next != "]"
                    {
                        if class_escape(previous) || class_escape(next) {
                            return None;
                        }
                        range_end = true;
                    } else if token != "^" || class_size > 1 {
                        previous_class_atom = Some(token);
                    }
                    class_size += 1;
                    (0, false, false)
                }
            }
        } else {
            match token {
                "[" if rest.starts_with("[]") || rest.starts_with("[^]") => return None,
                "[" => {
                    class_size = 1;
                    (0, false, false)
                }
                "(" if rest.starts_with("(?") => return None,
                "(" | "(?:" => {
                    groups.push(1);
                    (0, false, false)
                }
                ")" if groups.len() > 1 => (groups.pop()?, true, false),
                ")" | "]" | "}" | r"\-" => return None,
                "^" | "$" | "|" | r"\b" | r"\B" => (1, false, false),
                "?" if can_be_lazy => (0, false, false),
                "*" | "+" | "?" if atom_size > 0 => (0, false, true),
                "{" if atom_size > 0 => {
                    let repeat = REGEX_REPEAT.captures(rest)?;
                    emitted = repeat.get(0)?.as_str();
                    let bound = repeat
                        .get(2)
                        .filter(|bound| !bound.is_empty())
                        .unwrap_or(repeat.get(1)?);
                    let count = bound.as_str().parse::<usize>().ok()?;
                    (atom_size.checked_mul(count.saturating_sub(1))?, false, true)
                }
                "*" | "+" | "?" | "{" => return None,
                _ => (1, true, false),
            }
        };
        // Count expansions before compiling to share a bound with the desktop.
        let group = groups.last_mut()?;
        *group = group.checked_add(size)?;
        if *group > MAX_REGEX_SIZE {
            return None;
        }
        atom_size = if repeatable { size } else { 0 };
        can_be_lazy = quantifier;
        rest = &rest[emitted.len()..];
        pattern.push_str(match emitted {
            r"\d" => "[0-9]",
            r"\D" => "[^0-9]",
            r"\w" => "[A-Za-z0-9_]",
            r"\W" => "[^A-Za-z0-9_]",
            r"\s" => r"[\t-\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]",
            r"\S" => r"[^\t-\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]",
            r"\b" => r"(?-u:\b)",
            r"\B" => r"(?-u:\B)",
            "." if !in_class => r"[^\r\n\u{2028}\u{2029}]",
            _ => emitted,
        });
    }
    (class_size == 0 && groups.len() == 1).then_some(pattern)
}

pub(super) fn failed_response_check(
    component: &BotCardComponent,
    data: DataScope<'_>,
) -> Option<(usize, Option<String>)> {
    let (index, expression) = conditions(component)
        .map(|rule| &rule["condition"])
        .enumerate()
        .find(|(_, expression)| !condition(expression, data))?;
    let mut bindings = BTreeSet::new();
    let binding =
        if collect_bindings(expression, data, &mut bindings).is_ok() && bindings.len() == 1 {
            bindings.pop_first()
        } else {
            None
        };
    Some((index + 1, binding))
}

pub(in crate::cards) fn collect_bindings(
    expression: &Value,
    data: DataScope<'_>,
    paths: &mut BTreeSet<String>,
) -> Result<(), &'static str> {
    if let Some(path) = expression["@path"].as_str() {
        paths.insert(path.to_owned());
    } else if let Some(fields) = expression.as_object() {
        if expression["@call"] == "formatString" {
            // Only a declared formatString template is parsed, never its resolved arguments.
            let template = resolve(&expression["args"]["value"], data)
                .as_str()
                .ok_or("Missing formatString template.")?;
            for part in crate::cards::interpolation::parse(template, 0)? {
                collect_bindings(&part, data, paths)?;
            }
        }
        for value in fields.values() {
            collect_bindings(value, data, paths)?;
        }
    } else if let Some(items) = expression.as_array() {
        for value in items {
            collect_bindings(value, data, paths)?;
        }
    }
    Ok(())
}

fn resolve<'a>(value: &'a Value, data: DataScope<'a>) -> &'a Value {
    match value["@path"].as_str() {
        Some(path) => data.pointer(path).unwrap_or(&Value::Null),
        None => value,
    }
}

fn condition(expression: &Value, data: DataScope<'_>) -> bool {
    // Interpret directives only in card-authored expressions, never inside resolved values.
    let Some(call) = expression["@call"].as_str() else {
        let value = resolve(expression, data);
        return value
            .as_bool()
            .or_else(|| value["valid"].as_bool())
            .unwrap_or(false);
    };
    let args = &expression["args"];
    let value = resolve(&args["value"], data);
    match call {
        "required" => {
            !value.is_null()
                && value.as_str() != Some("")
                && !value.as_array().is_some_and(Vec::is_empty)
        }
        "regex" => value.as_str().is_some_and(|text| {
            text.chars().take(4097).count() <= 4096
                && args["pattern"]
                    .as_str()
                    .and_then(compile_pattern)
                    .is_some_and(|regex| regex.is_match(text))
        }),
        "length" => value
            .as_str()
            .map(|text| text.encode_utf16().count())
            .or_else(|| value.as_array().map(Vec::len))
            .is_some_and(|length| {
                length >= args["min"].as_u64().unwrap_or(0) as usize
                    && length <= args["max"].as_u64().unwrap_or(u64::MAX) as usize
            }),
        "numeric" => number(value).is_some_and(|number| {
            number >= args["min"].as_f64().unwrap_or(f64::NEG_INFINITY)
                && number <= args["max"].as_f64().unwrap_or(f64::INFINITY)
        }),
        "email" => value.as_str().is_some_and(|text| EMAIL.is_match(text)),
        "and" => args["values"]
            .as_array()
            .is_some_and(|operands| operands.iter().all(|operand| condition(operand, data))),
        "or" => args["values"]
            .as_array()
            .is_some_and(|operands| operands.iter().any(|operand| condition(operand, data))),
        "not" => !condition(&args["value"], data),
        _ => false,
    }
}

pub(super) fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|number| number.is_finite())
}
