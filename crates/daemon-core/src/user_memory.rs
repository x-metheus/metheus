mod management;

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::Result;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::store::Role;
use crate::store::work::UserMessageSource;

pub(crate) use management::{forget, inspect};

const REPLY_LANGUAGE: &str = "preferences.reply_language";
const TIME_ZONE: &str = "profile.time_zone";
const PREFERRED_NAME: &str = "profile.preferred_name";
const UNITS: &str = "preferences.units";
const FORMAT: &str = "preferences.format";
const RELEVANT_LIMIT: usize = 6;

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// profile.preferred_name, profile.time_zone, preferences.reply_language,
    /// preferences.units, preferences.format, or facts.<snake_case topic>.
    key: String,
    /// Exact user-stated value.
    value: String,
    /// Whole verbatim sentence from current user text explicitly stating this fact or default.
    evidence: String,
}

#[derive(Clone, Copy, Debug)]
pub enum MemoryWrite {
    Applied,
    Stale,
    Unverified,
}

#[derive(Clone, Debug, Default)]
pub struct CurrentMemory(Arc<RwLock<Snapshot>>);

#[derive(Debug, Default)]
struct Snapshot {
    values: BTreeMap<String, String>,
    forgotten: BTreeMap<String, i64>,
}

pub struct RelevantMemory {
    pub values: BTreeMap<String, String>,
    pub forgotten: BTreeMap<String, i64>,
}

impl CurrentMemory {
    pub(crate) fn load(db: &Connection) -> Result<Self> {
        let mut query = db.prepare("SELECT key, value FROM user_memory")?;
        let values = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut query = db.prepare("SELECT key, source_order FROM user_memory_forgotten")?;
        let forgotten = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self(Arc::new(RwLock::new(Snapshot { values, forgotten }))))
    }

    pub(crate) fn time_zone(&self) -> Option<String> {
        self.0
            .read()
            .expect("UserMemory read lock poisoned")
            .values
            .get(TIME_ZONE)
            .cloned()
    }

    pub fn relevant_to(&self, prompt: &str) -> Option<RelevantMemory> {
        let memory = self.0.read().expect("UserMemory read lock poisoned");
        if memory.values.is_empty() && memory.forgotten.is_empty() {
            return None;
        }
        let words: Vec<_> = words(prompt).map(str::to_lowercase).collect();
        let values = select(&memory.values, &words);
        if values.is_empty() && memory.forgotten.is_empty() {
            return None;
        }
        Some(RelevantMemory {
            values,
            forgotten: select(&memory.forgotten, &words),
        })
    }
}

fn select<V: Clone>(entries: &BTreeMap<String, V>, words: &[String]) -> BTreeMap<String, V> {
    // A reply format applies even when the request never names a presentation.
    let defaults = [REPLY_LANGUAGE, FORMAT, TIME_ZONE, PREFERRED_NAME];
    let relevant = entries
        .iter()
        .filter(|(key, _)| !defaults.contains(&key.as_str()) && relevant(key, words))
        .take(RELEVANT_LIMIT);
    defaults
        .into_iter()
        .filter_map(|key| entries.get_key_value(key))
        .chain(relevant)
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

pub(crate) fn remember(
    db: &mut Connection,
    current: &CurrentMemory,
    source: UserMessageSource,
    mut proposal: Proposal,
) -> Result<MemoryWrite> {
    let tx = db.transaction()?;
    let text = source_text(&tx, source)?;
    let Some((start, end)) = text
        .as_deref()
        .and_then(|text| verify_proposal(text, &mut proposal))
    else {
        return Ok(MemoryWrite::Unverified);
    };
    let changed = tx.execute(
        "INSERT INTO user_memory
             (key, value, source_bot_id, source_message_id, source_order, evidence_start, evidence_end)
         SELECT ?1, ?2, ?3, ?4, ?4, ?5, ?6
         WHERE NOT EXISTS (
             SELECT 1 FROM user_memory_forgotten WHERE key = ?1 AND source_order >= ?4
         )
         ON CONFLICT(key) DO UPDATE SET value = excluded.value,
             source_bot_id = excluded.source_bot_id, source_message_id = excluded.source_message_id,
             source_order = excluded.source_order, evidence_start = excluded.evidence_start,
             evidence_end = excluded.evidence_end
         WHERE excluded.source_order > user_memory.source_order",
        params![proposal.key, proposal.value, source.bot.as_bytes(), source.message_id, start, end],
    )?;
    if changed == 0 {
        return Ok(MemoryWrite::Stale);
    }
    tx.execute(
        "DELETE FROM user_memory_forgotten WHERE key = ?1",
        [&proposal.key],
    )?;
    let mut snapshot = current.0.write().expect("UserMemory write lock poisoned");
    tx.commit()?;
    snapshot.forgotten.remove(&proposal.key);
    snapshot.values.insert(proposal.key, proposal.value);
    Ok(MemoryWrite::Applied)
}

fn source_text(db: &Connection, source: UserMessageSource) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT text FROM messages WHERE id = ?1 AND bot_id = ?2 AND role = ?3",
        params![source.message_id, source.bot.as_bytes(), Role::User as i64],
        |row| row.get(0),
    )
    .optional()
}

fn verify_proposal(text: &str, proposal: &mut Proposal) -> Option<(usize, usize)> {
    let (key, value, claim) = (&*proposal.key, &*proposal.value, &*proposal.evidence);
    if value.is_empty()
        || value.trim() != value
        || value.len() > 256
        || value.contains(char::is_control)
        || claim.is_empty()
        || claim.trim() != claim
        || claim.len() > 512
    {
        return None;
    }
    let (start, _) = text.match_indices(claim).find(|&(start, span)| {
        let before = text[..start].trim_end();
        let after = &text[start + span.len()..];
        (before.is_empty() || before.ends_with(['.', '!', '?', '。']))
            && (after.trim().is_empty()
                || (span.ends_with(['.', '!', '。']) && after.starts_with(char::is_whitespace)))
    })?;
    let claim = claim.trim_end_matches(['.', '!', '。']);
    let (prefix, suffix) = claim.rsplit_once(value)?;
    let prefix = prefix.to_ascii_lowercase();
    let prefix = prefix.strip_prefix("please ").unwrap_or(&prefix);
    let prefix = prefix.strip_prefix("actually, ").unwrap_or(prefix);
    let correction = ["change my ", "set my ", "update my "]
        .into_iter()
        .find_map(|verb| prefix.strip_prefix(verb)?.strip_suffix(" to "))
        .is_some_and(|subject| subject_matches_key(key, subject));
    let value_lower = value.to_lowercase();
    let value_words = format!(" {value_lower} ");
    if [
        " today ",
        " tonight ",
        " tomorrow ",
        " this time ",
        " this once ",
        " this turn ",
        " for now ",
        " for this ",
        " only this ",
    ]
    .iter()
    .any(|qualifier| value_words.contains(qualifier))
    {
        return None;
    }
    let mut value_len = value.len();
    let clear = match key {
        PREFERRED_NAME => {
            suffix.is_empty()
                && (correction
                    || matches!(prefix, "call me " | "my preferred name is " | "my name is "))
        }
        TIME_ZONE => {
            suffix.is_empty()
                && (correction || matches!(prefix, "my time zone is " | "my timezone is "))
                && value.split('/').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
                })
                && (value.contains('/') || matches!(value, "UTC" | "GMT"))
        }
        REPLY_LANGUAGE => {
            // “Only” may be part of the proposed value or follow it in the quote.
            // Normalize once before checking scope, keeping the full evidence span.
            let suffix = suffix.to_ascii_lowercase();
            let (language, suffix, exclusive) =
                if let Some(language) = value_lower.strip_suffix(" only") {
                    value_len -= " only".len();
                    (language, suffix.as_str(), true)
                } else if let Some(rest) = suffix.strip_prefix(" only") {
                    (value_lower.as_str(), rest, true)
                } else {
                    (value_lower.as_str(), suffix.as_str(), false)
                };
            let declaration = correction
                || matches!(
                    prefix,
                    "always reply in "
                        | "always respond in "
                        | "my default reply language is "
                        | "my preferred language is "
                        | "from now on, reply in "
                );
            if suffix.is_empty() && declaration {
                !language.ends_with(char::is_whitespace)
                    && !scoped_language(language)
                    && !(exclusive && limited_purpose(language))
            } else {
                reply_language_directive(prefix, suffix) && directive_language(language)
            }
        }
        UNITS => {
            (correction
                || matches!(
                    prefix,
                    "always use " | "i prefer " | "from now on, use " | "my preferred units are "
                ))
                && matches!(suffix, "" | " units")
                && (value.eq_ignore_ascii_case("metric") || value.eq_ignore_ascii_case("imperial"))
        }
        FORMAT => {
            ((correction || prefix == "my preferred format is ") && suffix.is_empty())
                || (matches!(prefix, "always use " | "i prefer ")
                    && matches!(suffix, " formatting" | " format"))
        }
        _ => {
            suffix.is_empty()
                && (correction
                    || prefix
                        .strip_prefix("remember that ")
                        .unwrap_or(prefix)
                        .strip_prefix("my ")
                        .and_then(|subject| subject.strip_suffix(" is "))
                        .is_some_and(|subject| subject_matches_key(key, subject)))
        }
    };
    if !clear {
        return None;
    }
    proposal.value.truncate(value_len);
    Some((start, start + proposal.evidence.len()))
}

// Existing declarations allow free-form names. Look for evidence of scope
// throughout the label, since a tool may include a condition in its value.
// Prepositions alone are ambiguous (e.g. “Serbian in Latin script”).
fn scoped_language(lower: &str) -> bool {
    static SCOPE: LazyLock<Regex> = LazyLock::new(|| {
        // Short dates overlap ISO language codes and names such as Biao Mon.
        // Require a date, list, range or temporal modifier around them.
        let short_date = "mon|tues?|wed|thu|thurs?|fri|sat|sun|jan|feb|mar|apr|may|jun|jul|aug|sept?|oct|nov|dec";
        Regex::new(&format!(r"(?x)\b(?:
            (?:{short_date})\.?\s*(?:[-–—,/&]|\b(?:to|and|through)\b)\s*(?:{short_date})|
            (?:{short_date})\.?\s+[0-9]+|[0-9]+\s+(?:{short_date})|
            (?:on|in|from|by|through)\s+(?:{short_date})|
            (?:after|before|during|except|if|unless|until|when|whenever|while)\s+|
            (?:at|in|on|for)\s+(?:(?:my|the|a)\s+)?(?:work|school|meetings?|chats?|bots?|calls?|sessions?)|
            here|just|only|this|each|every|next|once|occasionally|sometimes|temporar(?:y|ily)|
            today|tonight|tomorrow|daily|nightly|weekly|monthly|yearly|spring|summer|autumn|fall|winter|
            january|february|march|april|june|july|august|september|october|november|december|
            (?:mon|tues|wednes|thurs|fri|satur|sun)days?|
            [0-9]+\s*(?:s|m|h|d|w|mins?|hrs?|days?|weeks?)|
            (?:a|one)\s+day|days|(?:morning|afternoon|evening|night|minute|hour|weekday|weekend|week|month|year)s?
        )\b")).expect("valid preference scope pattern")
    });
    lower
        .split_once([' ', '(', '['])
        .is_some_and(|(_, tail)| SCOPE.is_match(tail))
}

// A parenthesized purpose starts with “for”. Script annotations can use
// the same word inside a description without limiting the preference.
fn limited_purpose(language: &str) -> bool {
    language.split(['(', ')']).enumerate().any(|(index, part)| {
        if index % 2 == 0 {
            part.contains(" for ")
        } else {
            part.trim_start().starts_with("for ")
        }
    })
}

// A tool can absorb a whole clause into its proposal. In a directive accept
// one language token with optional script or region, or a regional tag.
// Arbitrary parenthesized text could be a schedule, even when capitalized.
fn directive_language(lower: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        let tag = r"[a-z]{2,3}(?:-[a-z]{4})?-(?:[a-z]{2}|[0-9]{3})";
        let modifier =
            "traditional|simplified|brazilian|british|american|canadian|australian|new zealand";
        let word = r"\p{L}[\p{L}\p{M}’']*";
        let region = r"[a-z]{2}|(?:[a-z]\.){2,3}|united states|united kingdom|latin america";
        Regex::new(&format!(
            r"\A(?:{tag}|(?:(?:{modifier}) )?{word}(?: \((?:{region})\))?)\z"
        ))
        .expect("valid directive language pattern")
    });
    NAME.is_match(lower)
}

fn reply_language_directive(prefix: &str, suffix: &str) -> bool {
    let from_now = prefix.strip_prefix("from now on, ");
    let command = from_now.unwrap_or(prefix);
    let command = command.strip_prefix("remember to ").unwrap_or(command);
    let always = command.strip_prefix("always ");
    if !matches!(always.unwrap_or(command), "reply in " | "respond in ") {
        return false;
    }

    let by_default = suffix.strip_prefix(" by default");
    (from_now.is_some() || always.is_some() || by_default.is_some())
        && matches!(
            by_default.unwrap_or(suffix),
            "" | " across all my bots" | " across all bots" | " for all my bots" | " for all bots"
        )
}

fn subject_matches_key(key: &str, subject: &str) -> bool {
    let aliases: &[&str] = match key {
        PREFERRED_NAME => &[
            "preferred name",
            "name",
            "preferred form of address",
            "form of address",
        ],
        TIME_ZONE => &["time zone", "timezone"],
        REPLY_LANGUAGE => &[
            "default reply language",
            "reply language",
            "preferred language",
        ],
        UNITS => &[
            "preferred units",
            "units",
            "units preference",
            "unit preference",
            "measurement units",
        ],
        FORMAT => &[
            "preferred format",
            "format",
            "format preference",
            "formatting preference",
        ],
        _ => {
            return key.strip_prefix("facts.").is_some_and(|topic| {
                !topic.is_empty()
                    && topic.len() <= 64
                    && topic.split('_').all(|word| {
                        !word.is_empty()
                            && word
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                    })
                    && subject.split_whitespace().eq(topic.split('_'))
            });
        }
    };
    aliases.contains(&subject)
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn relevant(key: &str, prompt: &[String]) -> bool {
    let Some((_, topic)) = key.split_once('.') else {
        return false;
    };
    let aliases: &[&str] = match key {
        UNITS => &[
            "distance",
            "length",
            "measurement",
            "temperature",
            "weight",
            "weather",
        ],
        _ => &[],
    };
    words(topic)
        .chain(aliases.iter().copied())
        .filter(|term| !matches!(*term, "favorite" | "preferred" | "default"))
        .any(|term| prompt.iter().any(|word| word == term))
}

#[cfg(test)]
mod tests {
    use super::*;

    use uuid::Uuid;

    #[test]
    fn retrying_the_same_committed_inputs_after_reopening_keeps_the_key_forgotten() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let bot = Uuid::new_v4();
        let old = "Always use metric units.";
        let clear = "Forget my units preference.";
        let proposed = UserMessageSource { bot, message_id: 1 };
        let forgotten = UserMessageSource { bot, message_id: 2 };
        {
            let mut db = crate::store::schema::open(file.path()).unwrap();
            db.execute(
                "INSERT INTO bots (id, name) VALUES (?1, 'Lumen')",
                [bot.as_bytes()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO messages (id, bot_id, role, text, created_at) VALUES (1, ?1, 0, ?2, 1719835200000), (2, ?1, 0, ?3, 1704110400000)",
                params![bot.as_bytes(), old, clear],
            ).unwrap();
            let memory = CurrentMemory::load(&db).unwrap();
            assert!(matches!(
                forget(&mut db, &memory, forgotten, UNITS, clear).unwrap(),
                MemoryWrite::Applied
            ));
        }

        let mut db = crate::store::schema::open(file.path()).unwrap();
        let memory = CurrentMemory::load(&db).unwrap();
        let proposal = Proposal {
            key: UNITS.into(),
            value: "metric".into(),
            evidence: old.into(),
        };
        assert!(matches!(
            remember(&mut db, &memory, proposed, proposal).unwrap(),
            MemoryWrite::Stale
        ));
        assert!(matches!(
            forget(&mut db, &memory, forgotten, UNITS, clear).unwrap(),
            MemoryWrite::Stale
        ));
        assert_eq!(inspect(&db, Some(UNITS)).unwrap(), serde_json::json!([]));
    }
}
