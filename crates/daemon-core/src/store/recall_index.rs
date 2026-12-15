use anyhow::{Result, ensure};
use rusqlite::params;
use uuid::Uuid;

use super::{Role, Store};
use crate::recall::{DIMENSIONS, Hit, LookupScope, RecallScope, identifiers, passages};

// Bump when any artifact, encoding rule, or vector layout changes. The next
// backfill replaces derived rows from the original Message History.
const INDEX_VERSION: &str = "multilingual-e5-small-xenova-int8-v1";
const RESULT_LIMIT: usize = 5;
const SOURCE_RESULT_LIMIT: usize = 3;
// shortcut: E5 cosine cutoff for source discovery, recalibrate when the model changes
const SOURCE_MIN_SIMILARITY: f32 = 0.8;
const VECTOR_BYTES: usize = DIMENSIONS * size_of::<f32>();
// Bound the number of embeddings copied during one lock hold.
const CANDIDATE_BATCH_SIZE: usize = 32;

struct RecallCandidate {
    id: i64,
    created_at: chrono::DateTime<chrono::Utc>,
    role: Role,
    text: String,
    embedding: Vec<u8>,
    bot_id: Uuid,
    bot_name: Option<String>,
}

pub(crate) struct PendingMessage {
    pub(crate) id: i64,
    pub(crate) bot: Uuid,
    pub(crate) text: String,
}

impl Store {
    pub(crate) async fn unindexed_messages(
        &self,
        after: i64,
        scope: Option<(RecallScope, LookupScope)>,
    ) -> Result<Vec<PendingMessage>> {
        self.run(move |db| {
            let mut statement = db.connection.prepare_cached(
                "SELECT m.id, m.bot_id, m.text FROM conversation_messages AS m
                 LEFT JOIN recall_vectors AS r ON r.message_id = m.id
                 WHERE m.id > ?1 AND (r.revision IS NULL OR r.revision <> ?2)
                 AND (?3 IS NULL OR (m.id <= ?4 AND (m.bot_id = ?3) = ?5))
                 ORDER BY m.id LIMIT 8",
            )?;
            let bot = scope
                .as_ref()
                .map(|(scope, _)| scope.bot_id.as_bytes().as_slice());
            let through = scope.map(|(scope, _)| scope.through);
            let same_bot = scope.map(|(_, lookup)| matches!(lookup, LookupScope::CurrentBot));
            let messages = statement
                .query_map(
                    params![after, INDEX_VERSION, bot, through, same_bot],
                    |row| {
                        Ok(PendingMessage {
                            id: row.get(0)?,
                            bot: Uuid::from_bytes(row.get(1)?),
                            text: row.get(2)?,
                        })
                    },
                )?
                .collect::<rusqlite::Result<_>>()?;
            Ok(messages)
        })
        .await
    }

    pub(crate) async fn save_recall_vectors(&self, rows: Vec<(i64, Uuid, Vec<u8>)>) -> Result<()> {
        self.run(move |db| {
            let transaction = db.connection.transaction()?;
            {
                let mut write = transaction.prepare_cached(
                    "INSERT INTO recall_vectors (message_id, revision, embedding)
                     SELECT id, ?3, ?4 FROM conversation_messages WHERE id = ?1 AND bot_id = ?2
                     ON CONFLICT(message_id) DO UPDATE SET
                         revision = excluded.revision, embedding = excluded.embedding",
                )?;
                for (id, bot, bytes) in rows {
                    // The source may disappear while inference runs. A reused id from
                    // another Bot must never take the old embedding.
                    write.execute(params![id, bot.as_bytes().as_slice(), INDEX_VERSION, bytes])?;
                }
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn search_recall(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        query: String,
        vector: [f32; DIMENSIONS],
    ) -> Result<Vec<Hit>> {
        self.search_recall_with(scope, lookup, query, vector, || {})
            .await
    }

    async fn search_recall_with(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        query: String,
        vector: [f32; DIMENSIONS],
        before_ranking: impl FnOnce() + Send + 'static,
    ) -> Result<Vec<Hit>> {
        let (sql, limit) = match lookup {
            LookupScope::CurrentBot => (
                "SELECT m.id, m.role, m.text, r.embedding, m.bot_id, NULL, m.created_at
                 FROM conversation_messages AS m JOIN recall_vectors AS r ON r.message_id = m.id
                 WHERE m.bot_id = ?1 AND m.id <= ?2 AND r.revision = ?3 AND m.id > ?4
                 ORDER BY m.id LIMIT ?5",
                RESULT_LIMIT,
            ),
            LookupScope::SourceBot => (
                // The loopback daemon serves one owner. Resolve live Bots within this store.
                "SELECT m.id, m.role, m.text, r.embedding, m.bot_id, source.name, m.created_at
                 FROM conversation_messages AS m JOIN recall_vectors AS r ON r.message_id = m.id
                 JOIN bots AS source ON source.id = m.bot_id
                 JOIN bots AS caller ON caller.id = ?1
                 WHERE m.bot_id <> ?1 AND m.id <= ?2 AND r.revision = ?3 AND m.id > ?4
                 ORDER BY m.id LIMIT ?5",
                SOURCE_RESULT_LIMIT,
            ),
        };
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut candidates = store.recall_candidates(sql, scope, 0)?;
            before_ranking();
            let query_ids: Vec<_> = identifiers(&query).collect();
            let zone = store.message_time_zone();
            let mut ranked = Vec::with_capacity(limit);
            while let Some(last) = candidates.last() {
                let after = last.id;
                let final_batch = candidates.len() < CANDIDATE_BATCH_SIZE;
                rank_candidates(
                    candidates,
                    lookup,
                    &query_ids,
                    &vector,
                    limit,
                    zone,
                    &mut ranked,
                )?;
                if final_batch {
                    break;
                }
                candidates = store.recall_candidates(sql, scope, after)?;
            }
            Ok(ranked.into_iter().map(|(_, _, _, hit)| hit).collect())
        })
        .await?
    }

    fn recall_candidates(
        &self,
        sql: &str,
        scope: RecallScope,
        after: i64,
    ) -> Result<Vec<RecallCandidate>> {
        let db = self.db.checkout()?;
        let mut statement = db.connection.prepare_cached(sql)?;
        let candidates = statement
            .query_map(
                params![
                    scope.bot_id.as_bytes().as_slice(),
                    scope.through,
                    INDEX_VERSION,
                    after,
                    CANDIDATE_BATCH_SIZE,
                ],
                |row| {
                    Ok(RecallCandidate {
                        id: row.get(0)?,
                        role: row.get(1)?,
                        text: row.get(2)?,
                        embedding: row.get(3)?,
                        bot_id: Uuid::from_bytes(row.get(4)?),
                        bot_name: row.get(5)?,
                        created_at: super::message_time(row, 6)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(candidates)
    }
}

fn rank_candidates(
    candidates: Vec<RecallCandidate>,
    lookup: LookupScope,
    query_ids: &[&str],
    vector: &[f32; DIMENSIONS],
    limit: usize,
    zone: Option<chrono_tz::Tz>,
    ranked: &mut Vec<(usize, f32, i64, Hit)>,
) -> Result<()> {
    for RecallCandidate {
        id,
        created_at,
        role,
        text,
        embedding,
        bot_id,
        bot_name,
    } in candidates
    {
        let chunks = embedding.chunks_exact(VECTOR_BYTES);
        let spans = passages(&text);
        ensure!(
            chunks.remainder().is_empty() && chunks.len() == spans.clone().count(),
            "invalid Recall vector layout for message {id}"
        );
        let best = spans
            .zip(chunks)
            .map(|((start, end), bytes)| {
                let span = &text[start..end];
                let exact = query_ids
                    .iter()
                    .filter(|query_id| {
                        identifiers(span).any(|id| id.eq_ignore_ascii_case(query_id))
                    })
                    .count();
                let similarity = bytes
                    .chunks_exact(size_of::<f32>())
                    .zip(vector.iter())
                    .map(|(bytes, query)| {
                        f32::from_le_bytes(bytes.try_into().expect("four bytes per vector value"))
                            * query
                    })
                    .sum::<f32>();
                (exact, similarity, start, end)
            })
            .max_by(|left, right| {
                left.0
                    .cmp(&right.0)
                    .then_with(|| left.1.total_cmp(&right.1))
            });
        let Some((exact, similarity, start, end)) = best else {
            continue;
        };
        if matches!(lookup, LookupScope::SourceBot)
            && !(exact > 0 || query_ids.is_empty() && similarity >= SOURCE_MIN_SIMILARITY)
        {
            continue;
        }
        let index = ranked.partition_point(|previous| {
            previous
                .0
                .cmp(&exact)
                .then_with(|| previous.1.total_cmp(&similarity))
                .then_with(|| previous.2.cmp(&id))
                .is_gt()
        });
        if index == limit {
            continue;
        }
        if ranked.len() == limit {
            ranked.pop();
        }
        ranked.insert(
            index,
            (
                exact,
                similarity,
                id,
                Hit {
                    bot_id,
                    message_id: id,
                    created_at: super::local_time(created_at, zone),
                    bot_name,
                    role,
                    text: text[start..end].to_owned(),
                    start_byte: start,
                    end_byte: end,
                },
            ),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::{sync::oneshot, time::timeout};
    use uuid::Uuid;

    use super::{DIMENSIONS, LookupScope, RecallScope, Store, VECTOR_BYTES};

    #[tokio::test]
    async fn recall_shows_each_messages_local_time_without_reordering_tied_hits()
    -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot_id = store.create_bot("Recall Bot".into()).await?.id;
        let other = store.create_bot("Other Bot".into()).await?.id;
        drop(store);
        {
            let db = rusqlite::Connection::open(file.path())?;
            // July precedes January in ID order. New York observes different offsets.
            db.execute(
                "INSERT INTO messages (id, bot_id, role, text, created_at) VALUES
                 (1, ?1, 0, 'A17 summer', 1719835200000), (2, ?1, 1, 'A17 winter', 1704110400000)",
                [bot_id.as_bytes()],
            )?;
            db.execute(
                "INSERT INTO user_memory (key, value, source_bot_id, source_message_id, source_order, evidence_start, evidence_end)
                 VALUES ('profile.time_zone', 'America/New_York', ?1, 1, 1, 0, 10)",
                [bot_id.as_bytes()],
            )?;
        }
        let store = Store::open(file.path())?;
        store
            .save_recall_vectors(vec![
                (1, bot_id, vec![0; VECTOR_BYTES]),
                (2, bot_id, vec![0; VECTOR_BYTES]),
            ])
            .await?;
        for (caller, lookup) in [
            (bot_id, LookupScope::CurrentBot),
            (other, LookupScope::SourceBot),
        ] {
            let hits = store
                .search_recall(
                    RecallScope {
                        bot_id: caller,
                        through: 2,
                    },
                    lookup,
                    "A17".into(),
                    [0.0; DIMENSIONS],
                )
                .await?;
            let messages = serde_json::to_value(hits)?;
            assert_eq!(messages[0]["message_id"], 2);
            assert_eq!(messages[0]["created_at"], "2024-01-01T07:00:00-05:00");
            assert_eq!(messages[1]["message_id"], 1);
            assert_eq!(messages[1]["created_at"], "2024-07-01T08:00:00-04:00");
        }
        Ok(())
    }

    #[tokio::test]
    async fn message_commit_completes_while_recall_ranking_is_paused() {
        let file = tempfile::NamedTempFile::new().expect("create a test database");
        let store = Store::open(file.path()).expect("open the test Store");
        let bot_id = store
            .create_bot("Recall Bot".into())
            .await
            .expect("create a Bot")
            .id;
        let (_, through) = store
            .commit_reply(
                bot_id,
                Uuid::new_v4(),
                "The order is ready.".into(),
                None,
                Default::default(),
            )
            .await
            .expect("commit the candidate message");
        store
            .save_recall_vectors(vec![(through, bot_id, vec![0; VECTOR_BYTES])])
            .await
            .expect("index the candidate message");

        let (ranking_started, started) = oneshot::channel();
        let (resume, resume_ranking) = oneshot::channel();
        let search_store = store.clone();
        let search = tokio::spawn(async move {
            search_store
                .search_recall_with(
                    RecallScope { bot_id, through },
                    LookupScope::CurrentBot,
                    "order".into(),
                    [0.0; DIMENSIONS],
                    move || {
                        ranking_started
                            .send(())
                            .expect("notify the test that ranking started");
                        let _ = resume_ranking.blocking_recv();
                    },
                )
                .await
        });
        let deadline = Duration::from_secs(5);
        timeout(deadline, started)
            .await
            .expect("ranking reached the barrier before the deadline")
            .expect("ranking reached the barrier");
        let committed = timeout(
            deadline,
            store.commit_reply(
                bot_id,
                Uuid::new_v4(),
                "Another message.".into(),
                None,
                Default::default(),
            ),
        )
        .await;
        resume.send(()).expect("release the ranking barrier");
        let (_, message_id) = committed
            .expect("message commit completed while ranking was paused")
            .expect("commit the concurrent message");
        assert!(message_id > through);

        let hits = search
            .await
            .expect("join the Recall search")
            .expect("rank the candidate");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, through);
    }
}
