//! Normalize the A2UI formatString grammar to the same path and call objects
//! as structured expressions for validation, decision scope and label evidence.

use super::graph::MAX_COMPONENT_DEPTH;
use serde_json::{Map, Value, json};
use unicode_ident::is_xid_continue;

/// Parse literal segments and expressions without executing renderer functions.
pub fn parse(template: &str, depth: usize) -> Result<Vec<Value>, &'static str> {
    if template.encode_utf16().take(10_001).count() > 10_000 {
        return Err("formatString templates may contain at most 10000 UTF-16 code units.");
    }
    let mut rest = template;
    let mut parts = Vec::new();
    while let Some((prefix, expression)) = rest.split_once("${") {
        let literal = prefix.strip_suffix('\\').unwrap_or(prefix);
        if !literal.is_empty() {
            parts.push(json!(literal));
        }
        if parts.len() >= 1_000 {
            return Err("formatString has too many interpolation parts.");
        }
        if prefix.ends_with('\\') {
            parts.push(json!("${"));
            rest = expression;
            continue;
        }
        let mut parser = Parser(expression);
        let value = parser.value(depth + 1)?;
        if !parser.consume("}") {
            return Err("formatString interpolation is missing a closing '}'.");
        }
        parts.push(value);
        rest = parser.0;
    }
    if !rest.is_empty() {
        if parts.len() == 1_000 {
            return Err("formatString has too many interpolation parts.");
        }
        parts.push(json!(rest));
    }
    Ok(parts)
}

struct Parser<'a>(&'a str);

impl<'a> Parser<'a> {
    fn consume(&mut self, token: &str) -> bool {
        if let Some(rest) = self.0.trim_start().strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn token(&mut self) -> &'a str {
        let text = self.0.trim_start();
        self.0 = text.trim_start_matches(|ch: char| {
            is_xid_continue(ch) || matches!(ch, '@' | '/' | '.' | '-' | '+')
        });
        &text[..text.len() - self.0.len()]
    }

    fn value(&mut self, depth: usize) -> Result<Value, &'static str> {
        if depth > MAX_COMPONENT_DEPTH {
            return Err("Too many nested formatString expressions.");
        }
        self.0 = self.0.trim_start();
        if self.consume("${") {
            let value = self.value(depth + 1)?;
            return self
                .consume("}")
                .then_some(value)
                .ok_or("Unclosed interpolation.");
        }
        if let Some(quote @ ('\'' | '"')) = self.0.chars().next() {
            return self.string(quote);
        }
        let token = self.token();
        if self.consume("(") {
            if token == "formatString" {
                return Err("Nested formatString calls are not supported.");
            }
            let mut args = Map::new();
            while !self.consume(")") {
                let key = self.token();
                if key.is_empty() || !self.consume(":") {
                    return Err("Expected a named formatString argument.");
                }
                args.insert(key.to_owned(), self.value(depth + 1)?);
                self.consume(",");
            }
            return Ok(json!({"@call": token, "args": args}));
        }
        match token {
            "true" => Ok(json!(true)),
            "false" => Ok(json!(false)),
            "null" | "" => Ok(json!("")),
            _ if token.starts_with('@') => Err("Expected a system function call."),
            _ if let Ok(number) = token.parse::<i64>() => Ok(json!(number)),
            _ if let Ok(number) = token.parse::<f64>()
                && number.is_finite() =>
            {
                Ok(json!(number))
            }
            _ => Ok(json!({"@path": token})),
        }
    }

    fn string(&mut self, quote: char) -> Result<Value, &'static str> {
        let mut chars = self.0[1..].chars();
        let mut result = String::new();
        while let Some(ch) = chars.next() {
            if ch == quote {
                self.0 = chars.as_str();
                return Ok(Value::String(result));
            }
            result.push(if ch == '\\' {
                match chars.next().ok_or("Incomplete formatString escape.")? {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    escaped => escaped,
                }
            } else {
                ch
            });
        }
        Err("Unclosed formatString literal.")
    }
}
