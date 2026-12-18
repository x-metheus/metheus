mod management;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use anyhow::{Result, ensure};
use rusqlite::{Connection, Transaction, params};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::store::user_message_text;
use crate::store::work::UserMessageSource;

pub(crate) use management::{forget, inspect};

const REPLY_LANGUAGE: &str = "preferences.reply_language";
const TIME_ZONE: &str = "profile.time_zone";
const PREFERRED_NAME: &str = "profile.preferred_name";
const UNITS: &str = "preferences.units";
const FORMAT: &str = "preferences.format";
const DATA_LIMIT: usize = 8192;

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// profile.preferred_name, profile.time_zone, preferences.reply_language,
    /// preferences.units, preferences.format, or facts.<snake_case topic>.
    key: String,
    /// Exact value in the quote, except for an IANA time zone or units (metric or imperial).
    value: String,
    /// Exact quote from a current user message stating this lasting fact or preference.
    evidence: String,
}

impl Proposal {
    pub fn evidence(&self) -> &str {
        &self.evidence
    }
}

#[derive(Clone, Debug)]
pub enum MemoryWrite {
    Applied,
    Dropped(Vec<String>),
    Stale,
    Unverified,
}

#[derive(Clone, Debug, Default)]
pub struct CurrentMemory(Arc<RwLock<Snapshot>>);

#[derive(Debug, Default)]
struct Snapshot {
    time_zone: Option<String>,
    data: PromptData,
}

/// The exact JSON lines measured against the shared prompt budget.
#[derive(Clone, Debug, Default)]
pub struct PromptData {
    pub values: String,
    pub forgotten: String,
}

impl CurrentMemory {
    pub(crate) fn load(db: &Connection) -> Result<Self> {
        let values = load_values(db)?;
        let snapshot = Snapshot::new(db, &values, encode(&values)?)?;
        Ok(Self(Arc::new(RwLock::new(snapshot))))
    }

    pub(crate) fn time_zone(&self) -> Option<String> {
        self.0
            .read()
            .expect("UserMemory read lock poisoned")
            .time_zone
            .clone()
    }

    pub fn prompt_data(&self) -> Option<PromptData> {
        let snapshot = self.0.read().expect("UserMemory read lock poisoned");
        let data = &snapshot.data;
        (!data.values.is_empty() || !data.forgotten.is_empty()).then(|| data.clone())
    }

    fn commit(&self, tx: Transaction<'_>) -> Result<MemoryWrite> {
        let mut values = load_values(&tx)?;
        let mut encoded = encode(&values)?;
        let mut dropped = Vec::new();
        if encoded.len() > DATA_LIMIT {
            // Include the pending write in source order, even if its tool completed last.
            let mut query = tx.prepare(
                "SELECT key FROM user_memory WHERE value IS NOT NULL AND key GLOB 'facts.*'
                 ORDER BY source_order, key",
            )?;
            for key in query.query_map([], |row| row.get::<_, String>(0))? {
                let key = key?;
                values.remove(&key);
                dropped.push(key);
                encoded = encode(&values)?;
                if encoded.len() <= DATA_LIMIT {
                    break;
                }
            }
        }
        for key in &dropped {
            tx.execute("UPDATE user_memory SET value = NULL WHERE key = ?1", [key])?;
        }
        let next = Snapshot::new(&tx, &values, encoded)?;
        let mut current = self.0.write().expect("UserMemory write lock poisoned");
        tx.commit()?;
        *current = next;
        Ok(if dropped.is_empty() {
            MemoryWrite::Applied
        } else {
            MemoryWrite::Dropped(dropped)
        })
    }
}

fn load_values(db: &Connection) -> rusqlite::Result<BTreeMap<String, String>> {
    db.prepare("SELECT key, value FROM user_memory WHERE value IS NOT NULL")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

fn encode(values: &BTreeMap<String, String>) -> serde_json::Result<String> {
    if values.is_empty() {
        return Ok(String::new());
    }
    Ok(serde_json::to_string(values)?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e"))
}

impl Snapshot {
    fn new(db: &Connection, values: &BTreeMap<String, String>, encoded: String) -> Result<Self> {
        ensure!(
            encoded.len() <= DATA_LIMIT,
            "UserMemory exceeds the prompt budget"
        );
        // A restatement hides an earlier forget even after eviction.
        // Only clip the prompt copy of the remaining forgotten keys.
        let mut query = db.prepare(
            "SELECT key, source_order FROM user_memory_forgotten
             WHERE key NOT IN (SELECT key FROM user_memory) ORDER BY source_order DESC, key",
        )?;
        let mut forgotten = String::new();
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let order: i64 = row.get(1)?;
            let entry = format!("{}:{order}", serde_json::to_string(&key)?);
            // Each entry needs an opening brace or comma, plus the final brace.
            if encoded.len() + forgotten.len() + entry.len() + 2 > DATA_LIMIT {
                break;
            }
            forgotten.push(if forgotten.is_empty() { '{' } else { ',' });
            forgotten.push_str(&entry);
        }
        if !forgotten.is_empty() {
            forgotten.push('}');
        }
        Ok(Self {
            time_zone: values.get(TIME_ZONE).cloned(),
            data: PromptData {
                values: encoded,
                forgotten,
            },
        })
    }
}

pub(crate) fn remember(
    db: &mut Connection,
    current: &CurrentMemory,
    source: UserMessageSource,
    proposal: Proposal,
) -> Result<MemoryWrite> {
    let tx = db.transaction()?;
    let Some((start, end)) = quote(&tx, source, &proposal.key, &proposal.evidence)? else {
        return Ok(MemoryWrite::Unverified);
    };
    let value = proposal.value.as_str();
    if value.is_empty()
        || value.trim() != value
        || value.len() > 256
        || value.contains(char::is_control)
        || !match proposal.key.as_str() {
            TIME_ZONE => value.parse::<chrono_tz::Tz>().is_ok(),
            UNITS => matches!(value, "metric" | "imperial"),
            _ => proposal.evidence.contains(value),
        }
    {
        return Ok(MemoryWrite::Unverified);
    }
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
    current.commit(tx)
}

fn quote(
    db: &Connection,
    source: UserMessageSource,
    key: &str,
    evidence: &str,
) -> rusqlite::Result<Option<(usize, usize)>> {
    if !valid_key(key) || evidence.is_empty() || evidence.trim() != evidence || evidence.len() > 512
    {
        return Ok(None);
    }
    Ok(user_message_text(db, source)?.and_then(|text| {
        let start = text.find(evidence)?;
        Some((start, start + evidence.len()))
    }))
}

fn valid_key(key: &str) -> bool {
    matches!(
        key,
        PREFERRED_NAME | TIME_ZONE | REPLY_LANGUAGE | UNITS | FORMAT
    ) || key.strip_prefix("facts.").is_some_and(|topic| {
        topic.len() <= 64
            && topic.split('_').all(|word| {
                !word.is_empty()
                    && word
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
    })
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
