use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{CurrentMemory, MemoryWrite, source_text, subject_matches_key};
use crate::store::Role;
use crate::store::work::UserMessageSource;

pub(crate) fn forget(
    db: &mut Connection,
    current: &CurrentMemory,
    source: UserMessageSource,
    key: &str,
    evidence: &str,
) -> Result<MemoryWrite> {
    let tx = db.transaction()?;
    if !source_text(&tx, source)?.is_some_and(|text| verifies_forget(&text, key, evidence)) {
        return Ok(MemoryWrite::Unverified);
    }
    let changed = tx.execute(
        "INSERT INTO user_memory_forgotten (key, source_order)
         SELECT ?1, ?2 WHERE NOT EXISTS (
             SELECT 1 FROM user_memory WHERE key = ?1 AND source_order >= ?2
         )
         ON CONFLICT(key) DO UPDATE SET source_order = excluded.source_order
         WHERE excluded.source_order > user_memory_forgotten.source_order",
        params![key, source.message_id],
    )?;
    if changed == 0 {
        return Ok(MemoryWrite::Stale);
    }
    tx.execute("DELETE FROM user_memory WHERE key = ?1", [key])?;
    let mut snapshot = current.0.write().expect("UserMemory write lock poisoned");
    tx.commit()?;
    snapshot.values.remove(key);
    snapshot.forgotten.insert(key.to_owned(), source.message_id);
    Ok(MemoryWrite::Applied)
}

fn verifies_forget(text: &str, key: &str, evidence: &str) -> bool {
    if evidence.len() > 512 || text.trim() != evidence {
        return false;
    }
    let command = evidence
        .trim_end_matches(['.', '!', '?', '。'])
        .to_ascii_lowercase();
    let command = ["can you ", "could you ", "would you "]
        .into_iter()
        .find_map(|prefix| command.strip_prefix(prefix))
        .unwrap_or(&command);
    let command = command.strip_prefix("please ").unwrap_or(command);
    command
        .strip_prefix("forget my ")
        .is_some_and(|subject| subject_matches_key(key, subject))
}

pub(crate) fn inspect(db: &Connection, key: Option<&str>) -> Result<Value> {
    let mut query = db.prepare_cached(
        "SELECT um.key, um.value, b.id, b.name, m.id, m.text, um.evidence_start, um.evidence_end
         FROM user_memory AS um
         LEFT JOIN messages AS m ON m.id = um.source_message_id
             AND m.bot_id = um.source_bot_id AND m.role = ?2
         LEFT JOIN bots AS b ON b.id = m.bot_id
         WHERE ?1 IS NULL OR um.key = ?1
         ORDER BY um.key",
    )?;
    let entries = query
        .query_map(params![key, Role::User as i64], |row| {
            let key: String = row.get(0)?;
            let value: String = row.get(1)?;
            let bot_id = row.get_ref(2)?.as_blob().ok().and_then(|id| Uuid::from_slice(id).ok());
            let bot_name = row.get_ref(3)?.as_str().ok();
            let message_id: Option<i64> = row.get(4)?;
            let text = row.get_ref(5)?.as_str().ok();
            let range = row.get::<_, usize>(6)?..row.get::<_, usize>(7)?;
            let evidence = text.and_then(|text| text.get(range));
            let source = match (bot_id, bot_name, message_id, evidence) {
                (Some(bot_id), Some(bot_name), Some(message_id), Some(evidence)) => {
                    Some(json!({"bot_id": bot_id, "bot_name": bot_name, "message_id": message_id, "evidence": evidence}))
                }
                _ => None,
            };
            Ok(json!({"key": key, "value": value, "source": source}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Value::Array(entries))
}
