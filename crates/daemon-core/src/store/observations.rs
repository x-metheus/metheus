use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Role, Store};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    pub after: i64,
    pub through: i64,
    pub text: String,
    pub active: bool,
}

#[derive(Clone)]
pub struct HistoricalMessage {
    pub id: i64,
    pub created_at: String,
    pub previous_id: i64,
    pub role: Role,
    pub text: String,
    pub settled: bool,
    pub eligible: bool,
}

pub struct StagedReflection {
    sources: Vec<Observation>,
    replacement: Observation,
}

pub enum MemoryActivation {
    ObservationsThrough(i64),
    Reflection,
}

pub struct MemorySnapshot {
    pub observations: Vec<Observation>,
    pub messages: Vec<HistoricalMessage>,
    pub correction_revision: i64,
    pub reflection: Option<StagedReflection>,
}

fn reflection_sources(
    current: &[Observation],
    sources: &[Observation],
) -> Option<std::ops::Range<usize>> {
    let first = sources.first()?;
    let start = current.partition_point(|item| item.through < first.through);
    let range = start..start + sources.len();
    (current.get(range.clone())? == sources
        && sources.iter().all(|item| item.active)
        && sources
            .windows(2)
            .all(|pair| pair[0].through == pair[1].after))
    .then_some(range)
}

fn correction_revision(connection: &Connection, bot: Uuid) -> rusqlite::Result<i64> {
    connection.query_row(
        "SELECT count(*) FROM memory_superseded_reports r
         JOIN messages m ON m.id = r.message_id WHERE m.bot_id = ?1",
        [bot.as_bytes().as_slice()],
        |row| row.get(0),
    )
}

fn observations(connection: &Connection, bot: Uuid) -> Result<Vec<Observation>> {
    let mut query = connection.prepare_cached(
        "SELECT after_id, through_id, text, active FROM memory_observations
         WHERE bot_id = ?1 ORDER BY through_id",
    )?;
    let rows = query.query_map([bot.as_bytes().as_slice()], |row| {
        Ok(Observation {
            after: row.get(0)?,
            through: row.get(1)?,
            text: row.get(2)?,
            active: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn insert_report(
    tx: &Transaction<'_>,
    bot: Uuid,
    report: super::work::Report,
    title: &str,
    text: &str,
) -> Result<i64> {
    // The live delegation row goes away at settlement. Keep its provenance with the report.
    #[derive(Serialize)]
    struct Provenance {
        subagent: super::work::SubagentId,
        delegation: super::work::DelegationId,
        source_message: Option<i64>,
    }
    let provenance = Provenance {
        subagent: report.agent,
        delegation: report.request,
        source_message: super::work::source_message(tx, bot, &report)?,
    };
    let id = super::insert_message(tx, bot, Role::Assistant, text)?;
    tx.execute(
        "INSERT INTO memory_reports (message_id, sender, request) VALUES (?1, ?2, ?3)",
        params![id, title, serde_json::to_string(&provenance)?],
    )?;
    Ok(id)
}

impl Store {
    // The blocking worker holds one lock over observation activation and the
    // history it represents.
    pub fn memory_snapshot(
        &self,
        bot: Uuid,
        superseded: &HashSet<i64>,
        retry_inputs: &[i64],
        mut activation: impl FnMut(&MemorySnapshot) -> Option<MemoryActivation>,
    ) -> Result<MemorySnapshot> {
        if let Some(before) = &self.before_memory_snapshot {
            before(bot);
        }
        let mut db = self.db.checkout()?;
        let tx = db.connection.transaction()?;
        let key = bot.as_bytes().as_slice();
        for id in superseded {
            let changed = tx.execute(
                "INSERT OR IGNORE INTO memory_superseded_reports (message_id)
                 SELECT id FROM messages WHERE bot_id = ?1 AND id = ?2",
                params![key, id],
            )?;
            if changed > 0 {
                tx.execute(
                    "DELETE FROM memory_observations
                     WHERE bot_id = ?1 AND after_id < ?2 AND through_id >= ?2",
                    params![key, id],
                )?;
            }
        }
        let observations = observations(&tx, bot)?;
        let reflection = staged_reflection(&tx, bot, &observations)?;
        let messages = {
            let zone = self.message_time_zone();
            let mut query = tx.prepare_cached(
                // The model receives a question answer as user input with its structured provenance.
                "SELECT m.id, CASE WHEN m.role = ?3 THEN ?4 ELSE m.role END,
                    CASE WHEN r.message_id IS NOT NULL THEN 'Result superseded by the user''s correction.'
                         WHEN report.message_id IS NOT NULL THEN 'Subagent report from ' || report.sender || ': ' || m.text
                         ELSE coalesce(card.response, m.text) END,
                    w.status IS NULL OR w.status NOT IN ('queued', 'running', 'waiting', 'interrupted'),
                    w.status IS NULL OR w.status NOT IN ('queued', 'interrupted'),
                    coalesce((SELECT max(p.id) FROM messages p WHERE p.bot_id = m.bot_id AND p.id < m.id), 0),
                    CASE WHEN r.message_id IS NULL AND report.message_id IS NULL THEN parts.cards END,
                    m.created_at
                 FROM messages m
                 LEFT JOIN conversation_work w ON w.message_id = m.id
                 LEFT JOIN memory_superseded_reports r ON r.message_id = m.id
                 LEFT JOIN memory_reports report ON report.message_id = m.id
                 LEFT JOIN card_responses card ON card.message_id = m.id
                 LEFT JOIN message_cards parts ON parts.message_id = m.id
                 WHERE m.bot_id = ?1 AND (m.id IN (SELECT value FROM json_each(?2)) OR NOT EXISTS (
                     SELECT 1 FROM memory_observations o WHERE o.bot_id = m.bot_id
                       AND o.active = 1 AND m.id > o.after_id AND m.id <= o.through_id
                 ))
                 ORDER BY m.id",
            )?;
            let rows = query.query_map(
                params![
                    key,
                    serde_json::to_string(retry_inputs)?,
                    super::QUESTION_INPUT,
                    Role::User as i64
                ],
                |row| {
                    let id = row.get(0)?;
                    let mut text: String = row.get(2)?;
                    if let Some(cards) = super::card_responses::read_cards(row, 6, id)? {
                        let context: Vec<_> = cards
                            .iter()
                            .map(crate::cards::CardPart::model_context)
                            .collect();
                        if !text.is_empty() {
                            text.push_str("\n\n");
                        }
                        text.push_str("Reply cards: ");
                        text.push_str(&serde_json::Value::Array(context).to_string());
                    }
                    Ok(HistoricalMessage {
                        id,
                        created_at: super::local_time(super::message_time(row, 7)?, zone),
                        role: row.get(1)?,
                        text,
                        settled: row.get(3)?,
                        eligible: row.get(4)?,
                        previous_id: row.get(5)?,
                    })
                },
            )?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut snapshot = MemorySnapshot {
            observations,
            messages,
            correction_revision: correction_revision(&tx, bot)?,
            reflection,
        };
        while let Some(change) = activation(&snapshot) {
            match change {
                MemoryActivation::ObservationsThrough(through) => {
                    let changed = tx.execute(
                        "UPDATE memory_observations SET active = 1
                         WHERE bot_id = ?1 AND active = 0 AND through_id <= ?2",
                        params![key, through],
                    )?;
                    if changed == 0 {
                        break;
                    }
                    for item in snapshot
                        .observations
                        .iter_mut()
                        .take_while(|item| item.through <= through)
                    {
                        item.active = true;
                    }
                }
                MemoryActivation::Reflection => {
                    let Some(staged) = snapshot.reflection.take() else {
                        break;
                    };
                    discard_reflection(&tx, bot)?;
                    if let Some(range) = reflection_sources(&snapshot.observations, &staged.sources)
                    {
                        let item = staged.replacement;
                        tx.execute(
                            "DELETE FROM memory_observations
                             WHERE bot_id = ?1 AND through_id > ?2 AND through_id <= ?3",
                            params![key, item.after, item.through],
                        )?;
                        tx.execute(
                            "INSERT INTO memory_observations (bot_id, after_id, through_id, text, active)
                             VALUES (?1, ?2, ?3, ?4, 1)",
                            params![key, item.after, item.through, item.text],
                        )?;
                        snapshot.observations.splice(range, [item]);
                    }
                }
            }
        }
        tx.commit()?;
        Ok(snapshot)
    }

    pub async fn prepare_observation(
        &self,
        bot: Uuid,
        item: Observation,
        revision: i64,
    ) -> Result<bool> {
        self.run(move |db| {
            if correction_revision(&db.connection, bot)? != revision {
                return Ok(false);
            }
            let changed = db.connection.execute(
                "INSERT INTO memory_observations (bot_id, after_id, through_id, text, active)
                 SELECT ?1, ?2, ?3, ?4, 0
                 WHERE EXISTS (SELECT 1 FROM messages WHERE id = ?3 AND bot_id = ?1)
                   AND NOT EXISTS (
                     SELECT 1 FROM memory_observations WHERE bot_id = ?1 AND after_id < ?3 AND through_id > ?2
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM conversation_work w JOIN messages m ON m.id = w.message_id
                       WHERE m.bot_id = ?1 AND m.id > ?2 AND m.id <= ?3
                         AND w.status IN ('queued', 'running', 'waiting', 'interrupted')
                   )",
                params![bot.as_bytes().as_slice(), item.after, item.through, item.text],
            )?;
            Ok(changed > 0)
        }).await
    }

    pub async fn prepare_reflection(
        &self,
        bot: Uuid,
        sources: Vec<Observation>,
        text: String,
        revision: i64,
    ) -> Result<bool> {
        self.run(move |db| {
            let tx = db.connection.transaction()?;
            // A correction can replace an observation while inference runs,
            // even if the subsequently regenerated row has the same text.
            if correction_revision(&tx, bot)? != revision {
                return Ok(false);
            }
            let current = observations(&tx, bot)?;
            let Some(range) = reflection_sources(&current, &sources) else {
                return Ok(false);
            };
            let through = current[range.end - 1].through;
            let changed = tx.execute(
                "INSERT INTO memory_staged_reflections (bot_id, through_id, sources, text)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT(bot_id) DO NOTHING",
                params![
                    bot.as_bytes().as_slice(),
                    through,
                    serde_json::to_string(&sources)?,
                    text
                ],
            )?;
            tx.commit()?;
            Ok(changed > 0)
        })
        .await
    }
}

fn staged_reflection(
    tx: &Transaction<'_>,
    bot: Uuid,
    current: &[Observation],
) -> Result<Option<StagedReflection>> {
    let staged: Option<(i64, String, String)> = tx
        .query_row(
            "SELECT through_id, sources, text FROM memory_staged_reflections WHERE bot_id = ?1",
            [bot.as_bytes().as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((through, encoded, text)) = staged else {
        return Ok(None);
    };
    if let Ok(sources) = serde_json::from_str::<Vec<Observation>>(&encoded)
        && let Some(range) = reflection_sources(current, &sources)
        && current[range.end - 1].through == through
        && !text.trim().is_empty()
    {
        return Ok(Some(StagedReflection {
            replacement: Observation {
                after: current[range.start].after,
                through,
                text,
                active: true,
            },
            sources,
        }));
    }
    discard_reflection(tx, bot)?;
    Ok(None)
}

fn discard_reflection(tx: &Transaction<'_>, bot: Uuid) -> Result<()> {
    tx.execute(
        "DELETE FROM memory_staged_reflections WHERE bot_id = ?1",
        [bot.as_bytes().as_slice()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn correction_invalidates_staged_and_in_flight_reflection_of_that_range() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Notebook".to_owned()).await.unwrap().id;
        let original = "Obsolete report";
        let first = store
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let mut after = 0;
                let mut first = 0;
                for (source, summary) in [
                    (original, "Old observation"),
                    ("Another report", "Another observation"),
                    ("Latest report", "Latest observation"),
                ] {
                    let (_, through) = super::super::settle_reply(
                        &tx,
                        &mut db.library,
                        bot,
                        &source.into(),
                        super::super::ReplyOrigin::Chat(Uuid::new_v4()),
                    )?
                    .expect("fixture reply has text");
                    tx.execute(
                        "INSERT INTO memory_observations (bot_id, after_id, through_id, text, active)
                         VALUES (?1, ?2, ?3, ?4, 1)",
                        params![bot.as_bytes().as_slice(), after, through, summary],
                    )?;
                    if after == 0 {
                        first = through;
                    }
                    after = through;
                }
                tx.commit()?;
                Ok(first)
            })
            .await
            .unwrap();

        let snapshot = store
            .memory_snapshot(bot, &HashSet::new(), &[], |_| None)
            .unwrap();
        let prefix = snapshot.observations[..2].to_vec();
        assert!(
            store
                .prepare_reflection(
                    bot,
                    prefix.clone(),
                    "Stale candidate".to_owned(),
                    snapshot.correction_revision
                )
                .await
                .unwrap()
        );

        let corrected = store
            .memory_snapshot(bot, &HashSet::from([first]), &[], |snapshot| {
                snapshot
                    .reflection
                    .as_ref()
                    .map(|_| MemoryActivation::Reflection)
            })
            .unwrap();
        assert!(corrected.reflection.is_none());
        assert_eq!(corrected.observations, snapshot.observations[1..]);
        assert_eq!(corrected.messages[0].id, first);
        assert_eq!(
            corrected.messages[0].text,
            "Result superseded by the user's correction."
        );
        assert!(
            !store
                .prepare_reflection(
                    bot,
                    prefix,
                    "Late worker result".to_owned(),
                    snapshot.correction_revision
                )
                .await
                .unwrap()
        );
        assert_eq!(
            store.conversation(bot).await.unwrap().unwrap().messages[0].text,
            original
        );

        assert!(
            store
                .prepare_reflection(
                    bot,
                    corrected.observations,
                    "Current candidate".to_owned(),
                    corrected.correction_revision
                )
                .await
                .unwrap()
        );
        assert!(store.delete_bot(bot).await.unwrap());
        let rows = store
            .run(|db| {
                Ok(db.connection.query_row(
                    "SELECT count(*) FROM memory_staged_reflections",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }
}
