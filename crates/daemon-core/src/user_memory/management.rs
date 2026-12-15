use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{CurrentMemory, MemoryWrite, quote};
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
    if quote(&tx, source, key, evidence)?.is_none() {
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
    current.commit(tx)
}

pub(crate) fn inspect(db: &Connection, key: Option<&str>) -> Result<Value> {
    let mut query = db.prepare_cached(
        "SELECT um.key, um.value, b.id, b.name, m.id, m.text, um.evidence_start, um.evidence_end
         FROM user_memory AS um
         LEFT JOIN messages AS m ON m.id = um.source_message_id
             AND m.bot_id = um.source_bot_id AND m.role = ?2
         LEFT JOIN bots AS b ON b.id = m.bot_id
         WHERE um.value IS NOT NULL AND (?1 IS NULL OR um.key = ?1)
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
