//! Selection uses the entire eligible set. Ordering and truncation affect presentation only.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MAX_RESULTS: usize = 5;
const SUMMARY_BYTES: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    Builtin,
    Mcp,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    query: String,
    source: Option<Source>,
    target: Option<String>,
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
}

pub(super) enum Selection<'a> {
    Load(Candidate<'a>),
    Reply(Value),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    Name,
    Capability,
    Partial,
}

impl Candidate<'_> {
    fn matches(self, query: &str) -> Option<Match> {
        let name = self.name.to_lowercase().replace('_', " ");
        if self.name.eq_ignore_ascii_case(query) || name == query {
            return Some(Match::Name);
        }
        if self
            .aliases
            .iter()
            .any(|alias| alias.eq_ignore_ascii_case(query))
        {
            return Some(Match::Capability);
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
        json!({"source":self.source, "target":self.target, "name":self.name, "summary":summary})
    }
}

impl Search {
    pub(super) fn select<'a>(
        &self,
        eligible: impl Iterator<Item = Candidate<'a>>,
    ) -> Selection<'a> {
        let query = self.query.trim().to_lowercase();
        let mut matches: Vec<_> = eligible
            .filter(|c| self.source.is_none_or(|s| s == c.source))
            .filter(|c| self.target.as_deref().is_none_or(|t| t == c.target))
            .filter_map(|c| Some((c.matches(&query)?, c)))
            .collect();
        if matches.is_empty() {
            return Selection::Reply(
                json!({"status":"no_match", "hint":"Try another name or remove a selector."}),
            );
        }
        // An exact name is an explicit selector. Keep every collision, even when
        // different accounts or sources would have ranked outside the shortlist.
        if matches.iter().any(|(kind, _)| *kind == Match::Name) {
            matches.retain(|(kind, _)| *kind == Match::Name);
        }
        if !self.summaries_only
            && let [(kind, candidate)] = matches.as_slice()
            && (*kind != Match::Partial || self.target.is_some())
        {
            return Selection::Load(*candidate);
        }
        let status = if self.summaries_only || query.is_empty() || matches.len() == 1 {
            "summaries"
        } else {
            "ambiguous"
        };
        matches.sort_unstable_by_key(|(kind, c)| (*kind, c.source, c.target));
        let candidates: Vec<_> = matches
            .iter()
            .take(MAX_RESULTS)
            .map(|(_, c)| c.summary())
            .collect();
        Selection::Reply(
            json!({"status": status, "candidates": candidates, "more":matches.len() > MAX_RESULTS,
            "hint":"Refine the query or specify source and target."}),
        )
    }
}
