//! Parse placeholder references separately from their one-pass expansion.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::transport::{Destination, destination};
use super::{Failure, RequestArgs, sensitive_header};
use metheus_daemon_core::store::vault::{References, ResolvedCredential};

const PLACEHOLDER: &str = "{{secret:";

pub(super) struct Template {
    pub(super) destination: Destination,
    pub(super) references: References,
}

pub(super) struct Prepared {
    pub(super) destination: Destination,
    pub(super) headers: HeaderMap,
    pub(super) header_summary: Vec<String>,
    pub(super) body: Option<String>,
}

impl Template {
    pub(super) fn parse(args: &RequestArgs) -> Result<Self, Failure> {
        let (before_query, _) = args.url.split_once('?').unwrap_or((&args.url, ""));
        let destination = destination(&args.url)?;
        if before_query.contains(PLACEHOLDER)
            || url::form_urlencoded::parse(before_query.as_bytes())
                .any(|(key, value)| key.contains(PLACEHOLDER) || value.contains(PLACEHOLDER))
        {
            return Err(Failure::PlaceholderLocation);
        }

        let mut references = References::new();
        let mut collect = |_: &str, handle: &str, field: &str| {
            references
                .entry(handle.to_owned())
                .or_default()
                .insert(field.to_owned());
            Ok(())
        };
        for (key, value) in destination.0.query_pairs() {
            if key.contains(PLACEHOLDER) {
                return Err(Failure::PlaceholderLocation);
            }
            visit(&value, &mut collect)?;
        }
        for (key, value) in &args.query {
            if key.contains(PLACEHOLDER) {
                return Err(Failure::PlaceholderLocation);
            }
            visit(value, &mut collect)?;
        }
        for (key, value) in &args.headers {
            let name =
                HeaderName::from_bytes(key.as_bytes()).map_err(|_| Failure::InvalidHeader)?;
            if matches!(
                name.as_str(),
                "host"
                    | "connection"
                    | "content-length"
                    | "transfer-encoding"
                    | "upgrade"
                    | "te"
                    | "trailer"
                    | "expect"
                    | "proxy-connection"
            ) {
                return Err(Failure::InvalidHeader);
            }
            visit(value, &mut collect)?;
        }
        if let Some(body) = &args.body {
            visit(body, &mut collect)?;
        }
        let declared: BTreeSet<_> = args.credentials.iter().map(String::as_str).collect();
        if declared.is_empty()
            || declared.len() != args.credentials.len()
            || declared
                .iter()
                .copied()
                .ne(references.keys().map(String::as_str))
        {
            return Err(Failure::HandleSet);
        }
        Ok(Self {
            destination,
            references,
        })
    }
}

impl Prepared {
    pub(super) fn new(
        destination_before_substitution: Destination,
        args: &RequestArgs,
        resolved: &BTreeMap<String, ResolvedCredential>,
    ) -> Result<Prepared, Failure> {
        let mut headers = HeaderMap::new();
        let mut header_summary = Vec::with_capacity(args.headers.len());
        for (key, value) in &args.headers {
            let name =
                HeaderName::from_bytes(key.as_bytes()).map_err(|_| Failure::InvalidHeader)?;
            let text = substitute(value, resolved, Location::Header)?;
            let mut value =
                HeaderValue::from_bytes(text.as_bytes()).map_err(|_| Failure::InvalidHeader)?;
            let sensitive = sensitive_header(resolved, &name);
            value.set_sensitive(sensitive || matches!(text, Cow::Owned(_)));
            header_summary.push(if sensitive {
                "[redacted]".to_owned()
            } else {
                name.to_string()
            });
            if headers
                .try_insert(name, value)
                .map_err(|_| Failure::InvalidHeader)?
                .is_some()
            {
                return Err(Failure::InvalidHeader);
            }
        }
        let body = args
            .body
            .as_deref()
            .map(|body| substitute(body, resolved, Location::Body).map(Cow::into_owned))
            .transpose()?;
        let mut url = destination_before_substitution.0;
        if url
            .query_pairs()
            .any(|(_, value)| value.contains(PLACEHOLDER))
        {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            for (key, value) in url.query_pairs() {
                query.append_pair(&key, &substitute(&value, resolved, Location::Query)?);
            }
            url.set_query(Some(&query.finish()));
        }
        if !args.query.is_empty() {
            let mut query = url.query_pairs_mut();
            for (key, value) in &args.query {
                query.append_pair(key, &substitute(value, resolved, Location::Query)?);
            }
        }
        Ok(Self {
            destination: destination(url.as_str())?,
            headers,
            header_summary,
            body,
        })
    }
}

#[derive(Clone, Copy)]
enum Location {
    Header,
    Body,
    Query,
}

fn visit<'a>(
    mut text: &'a str,
    mut placeholder: impl FnMut(&'a str, &'a str, &'a str) -> Result<(), Failure>,
) -> Result<&'a str, Failure> {
    while let Some((literal, rest)) = text.split_once(PLACEHOLDER) {
        let (reference, tail) = rest.split_once("}}").ok_or(Failure::InvalidPlaceholder)?;
        let (handle, field) = reference
            .rsplit_once('.')
            .ok_or(Failure::InvalidPlaceholder)?;
        if handle.is_empty()
            || field.is_empty()
            || !field
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
            || handle.contains(['{', '}', '.', '/', '\\'])
        {
            return Err(Failure::InvalidPlaceholder);
        }
        placeholder(literal, handle, field)?;
        text = tail;
    }
    Ok(text)
}

fn substitute<'a>(
    text: &'a str,
    resolved: &BTreeMap<String, ResolvedCredential>,
    location: Location,
) -> Result<Cow<'a, str>, Failure> {
    if !text.contains(PLACEHOLDER) {
        return Ok(Cow::Borrowed(text));
    }
    let mut expanded = String::with_capacity(text.len());
    let tail = visit(text, |literal, handle, field| {
        let credential = resolved.get(handle).ok_or(Failure::Missing)?;
        if matches!(location, Location::Query) && !credential.allow_in_query {
            return Err(Failure::QueryNotAllowed);
        }
        let field = credential.fields.get(field).ok_or(Failure::Missing)?;
        expanded.push_str(literal);
        expanded.push_str(field.value());
        Ok(())
    })?;
    expanded.push_str(tail);
    Ok(Cow::Owned(expanded))
}
