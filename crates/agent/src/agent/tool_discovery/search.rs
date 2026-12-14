//! Selection uses the entire eligible set. Ordering and truncation affect presentation only.

use std::cmp::Reverse;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::History;

const MAX_RESULTS: usize = 5;
const SUMMARY_BYTES: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    Builtin,
    Mcp,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Intent {
    Discover,
    Load,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    query: String,
    pub(super) source: Option<Source>,
    pub(super) target: Option<String>,
    pub(super) intent: Option<Intent>,
    pub(super) account: Option<String>,
    #[serde(default)]
    summaries_only: bool,
}

/// The adapter supplies a stable target within its source, independent of display name.
#[derive(Clone, Copy)]
pub(super) struct Candidate<'a> {
    pub source: Source,
    pub target: &'a str,
    pub name: &'a str,
    pub summary: &'a str,
    pub aliases: &'a [&'a str],
    pub mcp: Option<&'a super::mcp::Entry<'a>>,
}

pub(super) enum Selection<'a> {
    NoMatch,
    Load(Candidate<'a>),
    Reply(Value),
    McpSummaries(Value),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    Name,
    Capability,
    Mention(Reverse<usize>),
    Partial,
}

// Chinese phrases and app names can be adjacent without separators. Preserve
// English word boundaries so that, for example, `task` does not match `tasks`.
fn mention_length(query: &str, phrase: &str) -> Option<usize> {
    if phrase.is_empty() {
        return None;
    }
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    query
        .match_indices(phrase)
        .any(|(start, _)| {
            !(phrase.starts_with(word) && query[..start].ends_with(word)
                || phrase.ends_with(word) && query[start + phrase.len()..].starts_with(word))
        })
        .then(|| phrase.chars().count())
}

impl Candidate<'_> {
    fn matches(self, query: &str) -> Option<Match> {
        if query.is_empty() {
            return Some(Match::Partial);
        }
        let registered = self.name.to_lowercase();
        let name = registered.replace('_', " ");
        if registered == query || name == query {
            return Some(Match::Name);
        }
        if self
            .aliases
            .iter()
            .any(|alias| alias.eq_ignore_ascii_case(query))
        {
            return Some(Match::Capability);
        }
        let longest = self
            .aliases
            .iter()
            .filter_map(|alias| mention_length(query, &alias.to_lowercase()))
            .chain(mention_length(query, &registered))
            .chain(mention_length(query, &name))
            .max();
        if let Some(length) = longest {
            return Some(Match::Mention(Reverse(length)));
        }
        let text = format!("{name} {} {}", self.summary, self.aliases.join(" ")).to_lowercase();
        if query.len() >= 4
            && text
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word == query)
        {
            return Some(Match::Capability);
        }
        query
            .split_whitespace()
            .all(|word| text.contains(word))
            .then_some(Match::Partial)
    }

    fn summary(self) -> Value {
        let summary = &self.summary[..self.summary.floor_char_boundary(SUMMARY_BYTES)];
        let name = &self.name[..self.name.floor_char_boundary(128)];
        let mut result =
            json!({"source":self.source, "target":self.target, "name":name, "summary":summary});
        if let Some(entry) = self.mcp {
            entry.describe(&mut result);
        }
        result
    }
}

impl Search {
    // A model can explicitly discover or load a built-in. Only MCP selectors
    // require connection resolution and restrict results to that peer's tools.
    pub(super) fn targets_mcp(&self) -> bool {
        !self.summaries_only
            && self.intent.is_some()
            && match self.source {
                Some(Source::Builtin) => false,
                Some(Source::Mcp) => true,
                None => {
                    self.account.is_some()
                        || self
                            .target
                            .as_deref()
                            .and_then(super::mcp::selector_owner)
                            .is_some()
                }
            }
    }

    pub(super) fn select<'a>(
        &self,
        eligible: impl Iterator<Item = Candidate<'a>>,
        history: &History,
    ) -> Selection<'a> {
        let query = self.query.trim().to_lowercase();
        let targets_mcp = self.targets_mcp();
        let discover = matches!(self.intent, Some(Intent::Discover));
        let mut matches: Vec<_> = eligible
            .filter(|c| self.source.is_none_or(|s| s == c.source))
            .filter(|c| !targets_mcp || c.mcp.is_some_and(super::mcp::Entry::is_tool))
            .filter(|c| {
                self.target
                    .as_deref()
                    .is_none_or(|t| t == c.target || c.mcp.is_some_and(|entry| entry.in_app(t)))
            })
            .filter_map(|c| Some((c.matches(&query)?, c)))
            .collect();
        if matches.is_empty() {
            return Selection::NoMatch;
        }
        // An exact name is an explicit selector. Keep every collision, even when
        // different accounts or sources would have ranked outside the shortlist.
        if matches.iter().any(|(kind, _)| *kind == Match::Name) {
            matches.retain(|(kind, _)| *kind == Match::Name);
        }
        if !self.summaries_only
            && !discover
            && let [(kind, candidate)] = matches.as_slice()
            && (candidate.source == Source::Builtin || targets_mcp)
            && (matches!(kind, Match::Name | Match::Capability)
                || self.target.as_deref() == Some(candidate.target))
        {
            return Selection::Load(*candidate);
        }
        let status = if self.summaries_only || discover || query.is_empty() || matches.len() == 1 {
            "summaries"
        } else {
            "ambiguous"
        };
        matches.sort_unstable_by_key(|(kind, c)| {
            (*kind, history.rank(c.source, c.target), c.source, c.target)
        });
        let shown = &matches[..matches.len().min(MAX_RESULTS)];
        let candidates: Vec<_> = shown.iter().map(|(_, c)| c.summary()).collect();
        let reply = json!({"status": status, "candidates": candidates, "more":matches.len() > MAX_RESULTS,
            "hint":"Refine the query or specify source and target."});
        if shown.iter().any(|(_, c)| c.mcp.is_some()) {
            Selection::McpSummaries(reply)
        } else {
            Selection::Reply(reply)
        }
    }
}
