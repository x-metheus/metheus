use std::collections::HashMap;

use anyhow::{Result, ensure};
use rusqlite::params;
use uuid::Uuid;

use super::knowledge::LibraryBotUnavailable;
use super::library::Library;
use super::{Database, Role, Store};
use crate::attachments::{MAX_ATTACHMENTS, MAX_REPLY_FILES};
use crate::embedder::dot_product;
use crate::lexical;
use crate::recall::{
    Attachment, ContextMessage, DIMENSIONS, Hit, LookupScope, RecallScope, passages,
};

// Bump when any artifact, encoding rule, or vector layout changes. The next
// backfill replaces derived rows from the original Message History.
const INDEX_VERSION: &str = "multilingual-e5-small-xenova-int8-v1";
const RESULT_LIMIT: usize = 5;
const SOURCE_RESULT_LIMIT: usize = 3;
const LEXICAL_CANDIDATE_LIMIT: usize = 50;
const VECTOR_CANDIDATE_LIMIT: usize = 50;
// Calibrated for multilingual-e5-small in source_bot mode:
// E5 has an anisotropic same-language baseline (~0.80-0.86 even for unrelated pairs).
// - Hybrid candidates backed by lexical overlap admit down to SOURCE_HYBRID_MIN_SIMILARITY.
// - Pure vector candidates (zero lexical overlap, e.g. cross-lingual paraphrases) require
//   either very high absolute similarity (>= SOURCE_VECTOR_STRONG_SIMILARITY) or both
//   >= SOURCE_VECTOR_MIN_SIMILARITY and a clear margin over the background distribution.
const SOURCE_HYBRID_MIN_SIMILARITY: f32 = 0.74;
const SOURCE_VECTOR_MIN_SIMILARITY: f32 = 0.80;
const SOURCE_VECTOR_STRONG_SIMILARITY: f32 = 0.87;
const SOURCE_VECTOR_MIN_MARGIN: f32 = 0.04;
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

struct LexicalCandidate {
    id: i64,
    created_at: chrono::DateTime<chrono::Utc>,
    role: Role,
    text: String,
    bot_id: Uuid,
    bot_name: Option<String>,
    rank: usize,
}

struct VectorCandidate {
    id: i64,
    created_at: chrono::DateTime<chrono::Utc>,
    role: Role,
    text: String,
    bot_id: Uuid,
    bot_name: Option<String>,
    similarity: f32,
    best_span: (usize, usize),
    best_code_hits: usize,
    best_lexical_overlap: usize,
}

pub(crate) struct PendingMessage {
    pub(crate) id: i64,
    pub(crate) bot: Uuid,
    pub(crate) text: String,
}

impl Database {
    // Resolve only the bounded results of Recall. Never read assets or indexed text.
    fn recall_attachments(
        &mut self,
        owner: Uuid,
        message: i64,
        role: Role,
        lookup: LookupScope,
    ) -> Result<Vec<Attachment>> {
        let limit = match role {
            Role::User => MAX_ATTACHMENTS as usize,
            Role::Assistant => MAX_REPLY_FILES,
        };
        self.library.access(&self.connection, owner, |db, _, _| {
            // SQLite keeps CROSS JOIN order. Start with the message's links even
            // without statistics, avoiding a scan of the Bot's entire Library.
            let mut statement = db.prepare_cached(
                "SELECT d.document_id, d.title, substr(d.kind, 1, 32)
                 FROM document_messages AS link
                 CROSS JOIN documents AS d ON d.document_id = link.document_id
                 WHERE link.message_id = ?1 AND d.bot_id = ?2 AND d.removed_from_library = 0
                 ORDER BY d.id LIMIT ?3",
            )?;
            let rows = statement.query_map(params![message, owner.as_bytes(), limit], |row| {
                let title: String = row.get(1)?;
                Ok(Attachment {
                    id: Uuid::from_bytes(row.get(0)?),
                    title: match lookup {
                        LookupScope::CurrentBot => title.chars().take(255).collect(),
                        LookupScope::SourceBot => super::knowledge::source_title(&title),
                    },
                    kind: row.get(2)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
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
        vector: Option<[f32; DIMENSIONS]>,
    ) -> Result<Vec<Hit>> {
        self.search_recall_with(scope, lookup, query, vector, || {})
            .await
    }

    pub(crate) async fn recall_message_context(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        message_id: i64,
        window: usize,
    ) -> Result<Vec<ContextMessage>> {
        let zone = self.message_time_zone();
        self.run(move |db| {
            let target: Option<(Uuid, Option<String>)> = match lookup {
                LookupScope::CurrentBot => {
                    let mut stmt = db.connection.prepare_cached(
                        "SELECT m.bot_id, NULL FROM conversation_messages AS m
                         WHERE m.id = ?1 AND m.bot_id = ?2 AND m.id <= ?3",
                    )?;
                    stmt.query_row(
                        params![
                            message_id,
                            scope.bot_id.as_bytes().as_slice(),
                            scope.through
                        ],
                        |row| Ok((Uuid::from_bytes(row.get(0)?), row.get(1)?)),
                    )
                    .optional()?
                }
                LookupScope::SourceBot => {
                    if !Library::is_live(&db.connection, scope.bot_id)? {
                        return Ok(Vec::new());
                    }
                    let mut stmt = db.connection.prepare_cached(
                        "SELECT m.bot_id, source.name FROM conversation_messages AS m
                         JOIN bots AS source ON source.id = m.bot_id
                         WHERE m.id = ?1 AND m.bot_id <> ?2 AND m.id <= ?3",
                    )?;
                    stmt.query_row(
                        params![
                            message_id,
                            scope.bot_id.as_bytes().as_slice(),
                            scope.through
                        ],
                        |row| Ok((Uuid::from_bytes(row.get(0)?), row.get(1)?)),
                    )
                    .optional()?
                }
            };
            let Some((owner_bot_id, bot_name)) = target else {
                return Ok(Vec::new());
            };
            let window_i64 = i64::try_from(window).unwrap_or(2);
            let mut before_stmt = db.connection.prepare_cached(
                "SELECT id, role, text, created_at FROM conversation_messages
                 WHERE bot_id = ?1 AND id < ?2 AND id <= ?3
                 ORDER BY id DESC LIMIT ?4",
            )?;
            let mut before: Vec<ContextMessage> = before_stmt
                .query_map(
                    params![
                        owner_bot_id.as_bytes().as_slice(),
                        message_id,
                        scope.through,
                        window_i64,
                    ],
                    |row| {
                        Ok(ContextMessage {
                            bot_id: owner_bot_id,
                            message_id: row.get(0)?,
                            role: row.get(1)?,
                            text: row.get(2)?,
                            created_at: super::local_time(super::message_time(row, 3)?, zone),
                            bot_name: bot_name.clone(),
                            focus: false,
                            attachments: Vec::new(),
                        })
                    },
                )?
                .collect::<rusqlite::Result<_>>()?;
            drop(before_stmt);
            before.reverse();

            let mut after_stmt = db.connection.prepare_cached(
                "SELECT id, role, text, created_at FROM conversation_messages
                 WHERE bot_id = ?1 AND id >= ?2 AND id <= ?3
                 ORDER BY id ASC LIMIT ?4",
            )?;
            let after: Vec<ContextMessage> = after_stmt
                .query_map(
                    params![
                        owner_bot_id.as_bytes().as_slice(),
                        message_id,
                        scope.through,
                        window_i64 + 1,
                    ],
                    |row| {
                        let id: i64 = row.get(0)?;
                        Ok(ContextMessage {
                            bot_id: owner_bot_id,
                            message_id: id,
                            role: row.get(1)?,
                            text: row.get(2)?,
                            created_at: super::local_time(super::message_time(row, 3)?, zone),
                            bot_name: bot_name.clone(),
                            focus: id == message_id,
                            attachments: Vec::new(),
                        })
                    },
                )?
                .collect::<rusqlite::Result<_>>()?;
            drop(after_stmt);
            before.extend(after);
            for message in &mut before {
                message.attachments =
                    db.recall_attachments(owner_bot_id, message.message_id, message.role, lookup)?;
            }
            Ok(before)
        })
        .await
    }

    async fn search_recall_with(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        query: String,
        vector: Option<[f32; DIMENSIONS]>,
        before_ranking: impl FnOnce() + Send + 'static,
    ) -> Result<Vec<Hit>> {
        let limit = match lookup {
            LookupScope::CurrentBot => RESULT_LIMIT,
            LookupScope::SourceBot => SOURCE_RESULT_LIMIT,
        };
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            store.sync_recall_fts(scope, lookup)?;
            let lexical_hits = store.lexical_candidates(scope, lookup, &query)?;
            let vector_sql = match lookup {
                LookupScope::CurrentBot => {
                    "SELECT m.id, m.role, m.text, r.embedding, m.bot_id, NULL, m.created_at
                     FROM conversation_messages AS m JOIN recall_vectors AS r ON r.message_id = m.id
                     WHERE m.bot_id = ?1 AND m.id <= ?2 AND r.revision = ?3 AND m.id > ?4
                     ORDER BY m.id LIMIT ?5"
                }
                LookupScope::SourceBot => {
                    // The loopback daemon serves one owner. Resolve live Bots within this store.
                    "SELECT m.id, m.role, m.text, r.embedding, m.bot_id, source.name, m.created_at
                     FROM conversation_messages AS m JOIN recall_vectors AS r ON r.message_id = m.id
                     JOIN bots AS source ON source.id = m.bot_id
                     JOIN bots AS caller ON caller.id = ?1
                     WHERE m.bot_id <> ?1 AND m.id <= ?2 AND r.revision = ?3 AND m.id > ?4
                     ORDER BY m.id LIMIT ?5"
                }
            };
            let mut first_batch = if vector.is_some() {
                store.recall_candidates(vector_sql, scope, 0)?
            } else {
                Vec::new()
            };
            before_ranking();

            let query_codes: Vec<&str> = lexical::codes(&query).collect();
            let pure_code_query = lexical::is_pure_code_query(&query);
            let q_tokens = lexical::query_tokens(&query);
            let zone = store.message_time_zone();

            let mut vector_ranked: Vec<VectorCandidate> = Vec::new();
            if let Some(vector) = vector {
                let mut candidates = std::mem::take(&mut first_batch);
                while let Some(last) = candidates.last() {
                    let after = last.id;
                    let final_batch = candidates.len() < CANDIDATE_BATCH_SIZE;
                    collect_vector_candidates(
                        candidates,
                        &query_codes,
                        &q_tokens,
                        &vector,
                        &mut vector_ranked,
                    )?;
                    if final_batch {
                        break;
                    }
                    candidates = store.recall_candidates(vector_sql, scope, after)?;
                }
            }

            let hits = fuse_candidates(
                lexical_hits,
                vector_ranked,
                lookup,
                &query_codes,
                pure_code_query,
                &q_tokens,
                vector.is_some(),
                limit,
                zone,
            );
            // Ranking runs outside the lease. Either Bot may have been deleted since
            // candidate selection, so recheck both before releasing any evidence.
            let mut db = store.db.checkout()?;
            if matches!(lookup, LookupScope::SourceBot)
                && !Library::is_live(&db.connection, scope.bot_id)?
            {
                return Ok(Vec::new());
            }
            let mut live = Vec::with_capacity(hits.len());
            for mut hit in hits {
                match db.recall_attachments(hit.bot_id, hit.message_id, hit.role, lookup) {
                    Ok(attachments) => hit.attachments = attachments,
                    Err(error) if error.is::<LibraryBotUnavailable>() => continue,
                    Err(error) => return Err(error),
                }
                live.push(hit);
            }
            Ok(live)
        })
        .await?
    }

    fn sync_recall_fts(&self, scope: RecallScope, lookup: LookupScope) -> Result<()> {
        let same_bot = matches!(lookup, LookupScope::CurrentBot);
        let db = self.db.checkout()?;
        let mut pending_stmt = db.connection.prepare_cached(
            "SELECT m.id, m.text FROM conversation_messages AS m
             WHERE m.id <= ?1 AND (m.bot_id = ?2) = ?3
               AND NOT EXISTS (SELECT 1 FROM recall_fts WHERE rowid = m.id)
             ORDER BY m.id",
        )?;
        let pending: Vec<(i64, String)> = pending_stmt
            .query_map(
                params![scope.through, scope.bot_id.as_bytes().as_slice(), same_bot],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        drop(pending_stmt);
        if pending.is_empty() {
            return Ok(());
        }
        let tokenized: Vec<(i64, String)> = pending
            .into_iter()
            .map(|(id, text)| (id, lexical::tokenize_for_fts(&text)))
            .collect();
        let tx = db.connection.unchecked_transaction()?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT OR REPLACE INTO recall_fts (rowid, tokens) VALUES (?1, ?2)",
            )?;
            for (id, tokens) in tokenized {
                insert.execute(params![id, tokens])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn lexical_candidates(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        query: &str,
    ) -> Result<Vec<LexicalCandidate>> {
        let Some(fts_query) = lexical::build_fts_query(query) else {
            return Ok(Vec::new());
        };
        let sql = match lookup {
            LookupScope::CurrentBot => {
                "SELECT m.id, m.role, m.text, m.bot_id, NULL, m.created_at
                 FROM recall_fts AS f
                 JOIN conversation_messages AS m ON m.id = f.rowid
                 WHERE f.tokens MATCH ?1 AND m.bot_id = ?2 AND m.id <= ?3
                 ORDER BY bm25(recall_fts) ASC, m.id DESC
                 LIMIT ?4"
            }
            LookupScope::SourceBot => {
                "SELECT m.id, m.role, m.text, m.bot_id, source.name, m.created_at
                 FROM recall_fts AS f
                 JOIN conversation_messages AS m ON m.id = f.rowid
                 JOIN bots AS source ON source.id = m.bot_id
                 JOIN bots AS caller ON caller.id = ?2
                 WHERE f.tokens MATCH ?1 AND m.bot_id <> ?2 AND m.id <= ?3
                 ORDER BY bm25(recall_fts) ASC, m.id DESC
                 LIMIT ?4"
            }
        };
        let db = self.db.checkout()?;
        let mut statement = db.connection.prepare_cached(sql)?;
        let rows = statement
            .query_map(
                params![
                    fts_query,
                    scope.bot_id.as_bytes().as_slice(),
                    scope.through,
                    i64::try_from(LEXICAL_CANDIDATE_LIMIT).unwrap_or(50),
                ],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Role>(1)?,
                        row.get::<_, String>(2)?,
                        Uuid::from_bytes(row.get(3)?),
                        row.get::<_, Option<String>>(4)?,
                        super::message_time(row, 5)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .enumerate()
            .map(
                |(rank, (id, role, text, bot_id, bot_name, created_at))| LexicalCandidate {
                    id,
                    created_at,
                    role,
                    text,
                    bot_id,
                    bot_name,
                    rank,
                },
            )
            .collect())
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

use rusqlite::OptionalExtension;

fn collect_vector_candidates(
    candidates: Vec<RecallCandidate>,
    query_codes: &[&str],
    q_tokens: &[String],
    vector: &[f32; DIMENSIONS],
    ranked: &mut Vec<VectorCandidate>,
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
                let code_hits = count_code_hits(query_codes, span);
                let lex_overlap = lexical::passage_lexical_overlap(q_tokens, span);
                let similarity = dot_product(bytes, vector);
                (code_hits, lex_overlap, similarity, start, end)
            })
            .max_by(|left, right| {
                left.0
                    .cmp(&right.0)
                    .then_with(|| left.1.cmp(&right.1))
                    .then_with(|| left.2.total_cmp(&right.2))
            });
        let Some((best_code_hits, best_lexical_overlap, similarity, start, end)) = best else {
            continue;
        };
        let index = ranked.partition_point(|prev| {
            prev.similarity
                .total_cmp(&similarity)
                .then_with(|| prev.id.cmp(&id))
                .is_gt()
        });
        if index == VECTOR_CANDIDATE_LIMIT {
            continue;
        }
        if ranked.len() == VECTOR_CANDIDATE_LIMIT {
            ranked.pop();
        }
        ranked.insert(
            index,
            VectorCandidate {
                id,
                created_at,
                role,
                text,
                bot_id,
                bot_name,
                similarity,
                best_span: (start, end),
                best_code_hits,
                best_lexical_overlap,
            },
        );
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal fusion step keeping every scoring input explicit without extra wrapper structs"
)]
fn fuse_candidates(
    lexical_hits: Vec<LexicalCandidate>,
    vector_hits: Vec<VectorCandidate>,
    lookup: LookupScope,
    query_codes: &[&str],
    pure_code_query: bool,
    q_tokens: &[String],
    has_vector: bool,
    limit: usize,
    zone: Option<chrono_tz::Tz>,
) -> Vec<Hit> {
    struct Merged {
        id: i64,
        created_at: chrono::DateTime<chrono::Utc>,
        role: Role,
        text: String,
        bot_id: Uuid,
        bot_name: Option<String>,
        lexical_rank: Option<usize>,
        vector_rank: Option<usize>,
        similarity: Option<f32>,
        best_span: (usize, usize),
        code_hits: usize,
        lexical_overlap: usize,
    }

    let background_sim = if vector_hits.len() >= 4 {
        let tail = &vector_hits[3..vector_hits.len().min(10)];
        tail.iter().map(|c| c.similarity).sum::<f32>() / tail.len() as f32
    } else {
        0.0
    };

    let mut by_id: HashMap<i64, Merged> = HashMap::new();
    for (v_rank, candidate) in vector_hits.into_iter().enumerate() {
        by_id.insert(
            candidate.id,
            Merged {
                id: candidate.id,
                created_at: candidate.created_at,
                role: candidate.role,
                text: candidate.text,
                bot_id: candidate.bot_id,
                bot_name: candidate.bot_name,
                lexical_rank: None,
                vector_rank: Some(v_rank),
                similarity: Some(candidate.similarity),
                best_span: candidate.best_span,
                code_hits: candidate.best_code_hits,
                lexical_overlap: candidate.best_lexical_overlap,
            },
        );
    }
    for candidate in lexical_hits {
        if let Some(existing) = by_id.get_mut(&candidate.id) {
            existing.lexical_rank = Some(candidate.rank);
        } else {
            let (code_hits, lexical_overlap, span) =
                best_lexical_span(&candidate.text, query_codes, q_tokens);
            by_id.insert(
                candidate.id,
                Merged {
                    id: candidate.id,
                    created_at: candidate.created_at,
                    role: candidate.role,
                    text: candidate.text,
                    bot_id: candidate.bot_id,
                    bot_name: candidate.bot_name,
                    lexical_rank: Some(candidate.rank),
                    vector_rank: None,
                    similarity: None,
                    best_span: span,
                    code_hits,
                    lexical_overlap,
                },
            );
        }
    }

    let mut scored: Vec<(f32, i64, Hit)> = Vec::new();
    for item in by_id.into_values() {
        if matches!(lookup, LookupScope::SourceBot) {
            if pure_code_query && item.code_hits == 0 {
                continue;
            }
            if !pure_code_query && item.code_hits == 0 {
                if has_vector {
                    let sim = item.similarity.unwrap_or(0.0);
                    let hybrid_pass = item.lexical_rank.is_some()
                        && (sim >= SOURCE_HYBRID_MIN_SIMILARITY || item.lexical_overlap >= 2);
                    let vector_pass = sim >= SOURCE_VECTOR_STRONG_SIMILARITY
                        || (sim >= SOURCE_VECTOR_MIN_SIMILARITY
                            && background_sim > 0.0
                            && (sim - background_sim) >= SOURCE_VECTOR_MIN_MARGIN);
                    if !(hybrid_pass || vector_pass) {
                        continue;
                    }
                } else if item.lexical_rank.is_none() {
                    continue;
                }
            }
        }
        // In hybrid mode, combine RRF with a small tie-breaking boost from dense similarity
        // so high-confidence cross-lingual semantic hits are not displaced by weak single-term
        // lexical matches, while genuine lexical/code hits still break E5 language-cluster ties.
        let base_rrf = lexical::rrf_score(item.lexical_rank, item.vector_rank, item.code_hits);
        let semantic_tie = if has_vector {
            item.similarity.unwrap_or(0.0) * 0.025
        } else {
            0.0
        };
        let score = base_rrf + semantic_tie;
        let (start, end) = item.best_span;
        let truncated = start > 0 || end < item.text.len();
        scored.push((
            score,
            item.id,
            Hit {
                bot_id: item.bot_id,
                message_id: item.id,
                created_at: super::local_time(item.created_at, zone),
                bot_name: item.bot_name,
                role: item.role,
                text: item.text[start..end].to_owned(),
                start_byte: start,
                end_byte: end,
                truncated,
                attachments: Vec::new(),
            },
        ));
    }

    scored.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| right.1.cmp(&left.1))
    });
    scored.truncate(limit);
    scored.into_iter().map(|(_, _, hit)| hit).collect()
}

fn best_lexical_span(
    text: &str,
    query_codes: &[&str],
    q_tokens: &[String],
) -> (usize, usize, (usize, usize)) {
    passages(text)
        .map(|(start, end)| {
            let span = &text[start..end];
            let code_hits = count_code_hits(query_codes, span);
            let lex_overlap = lexical::passage_lexical_overlap(q_tokens, span);
            (code_hits, lex_overlap, (start, end))
        })
        .max_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)))
        .unwrap_or((0, 0, (0, 0)))
}

fn count_code_hits(query_codes: &[&str], span: &str) -> usize {
    query_codes
        .iter()
        .filter(|query_code| lexical::codes(span).any(|code| code.eq_ignore_ascii_case(query_code)))
        .count()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::{sync::oneshot, time::timeout};
    use uuid::Uuid;

    use super::{DIMENSIONS, LookupScope, RecallScope, Store, VECTOR_BYTES};
    use crate::store::knowledge::KnowledgeIndex;

    async fn link_image(store: &Store, owner: Uuid, messages: &[i64]) -> anyhow::Result<Uuid> {
        let document = Uuid::new_v4();
        let messages = messages.to_vec();
        store
            .with_library(owner, move |db, _, _| {
                let asset = Uuid::new_v4();
                db.execute(
                    "INSERT INTO library_assets(asset_id, bot_id, filename, media_type, byte_size, content_hash, created_at)
                     VALUES (?1, ?2, 'lamp.png', 'image/png', 42, X'ff', 1000)",
                    [asset.as_bytes(), owner.as_bytes()],
                )?;
                db.execute(
                    "INSERT INTO documents(document_id, bot_id, origin, storage_mode, asset_id,
                                           title, kind, caption, created_at, updated_at)
                     VALUES (?1, ?2, 'chat_upload', 'private_asset', ?3,
                             'Lamp', 'image', 'private caption', 1000, 1000)",
                    [document.as_bytes(), owner.as_bytes(), asset.as_bytes()],
                )?;
                for message in messages {
                    db.execute(
                        "INSERT INTO document_messages VALUES (?1, ?2, 1000)",
                        rusqlite::params![document.as_bytes(), message],
                    )?;
                }
                Ok(())
            })
            .await?;
        Ok(document)
    }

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
        let document = link_image(&store, bot_id, &[1, 2]).await?;
        // A stale link from another Library must never follow a reused message ID.
        link_image(&store, other, &[1]).await?;
        let attachments = serde_json::json!([{"id": document, "title": "Lamp", "kind": "image"}]);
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
                    Some([0.0; DIMENSIONS]),
                )
                .await?;
            let messages = serde_json::to_value(hits)?;
            assert_eq!(messages[0]["message_id"], 2);
            assert_eq!(messages[0]["created_at"], "2024-01-01T07:00:00-05:00");
            assert_eq!(messages[1]["message_id"], 1);
            assert_eq!(messages[1]["created_at"], "2024-07-01T08:00:00-04:00");
            assert_eq!(messages[0]["attachments"], attachments);
            assert_eq!(messages[1]["attachments"], attachments);

            let scope = RecallScope {
                bot_id: caller,
                through: 1,
            };
            let hits = store
                .search_recall(scope, lookup, "A17".into(), None)
                .await?;
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].message_id, 1);
            assert_eq!(serde_json::to_value(hits)?[0]["attachments"], attachments);
            let first = store.recall_message_context(scope, lookup, 1, 2).await?;
            assert_eq!(first.len(), 1);
            let first = serde_json::to_value(&first[0])?;
            assert_eq!(first["attachments"], attachments);
            assert_eq!(first["created_at"], messages[1]["created_at"]);
            assert!(
                store
                    .recall_message_context(scope, lookup, 2, 2)
                    .await?
                    .is_empty()
            );

            let scope = RecallScope {
                through: 2,
                ..scope
            };
            let both = store.recall_message_context(scope, lookup, 2, 1).await?;
            assert_eq!(both.len(), 2);
            let both = serde_json::to_value(both)?;
            assert_eq!(both[0]["attachments"], attachments);
            assert_eq!(both[1]["attachments"], attachments);
            assert_eq!(both[1]["created_at"], messages[0]["created_at"]);
        }
        Ok(())
    }

    #[tokio::test]
    async fn lexical_recall_matches_cjk_adjacent_codes_and_short_chinese_words_without_model()
    -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot_a = store.create_bot("Orders".into()).await?.id;
        let bot_b = store.create_bot("Assistant".into()).await?.id;
        let (_, m1) = store
            .commit_reply(
                bot_a,
                Uuid::new_v4(),
                "订单LP-832-A已发货，预计周五送达。".into(),
                None,
                Default::default(),
            )
            .await?;
        let (_, m2) = store
            .commit_reply(
                bot_a,
                Uuid::new_v4(),
                "订单LP-832-B还在备货中。".into(),
                None,
                Default::default(),
            )
            .await?;
        let (_, m3) = store
            .commit_reply(
                bot_a,
                Uuid::new_v4(),
                "备用钥匙放在玄关柜的第二个抽屉里。".into(),
                None,
                Default::default(),
            )
            .await?;
        let (_, m4) = store
            .commit_reply(
                bot_a,
                Uuid::new_v4(),
                "上周讨论了3个迁移方案，最终选了SQLite方案。".into(),
                None,
                Default::default(),
            )
            .await?;
        let through = m4;
        let removed = link_image(&store, bot_a, &[m1, m2]).await?;
        assert!(
            store
                .knowledge_index(bot_a)
                .remove(removed)
                .await?
                .is_some()
        );

        // CJK-adjacent order code lookup without spaces
        let hits = store
            .search_recall(
                RecallScope {
                    bot_id: bot_a,
                    through,
                },
                LookupScope::CurrentBot,
                "查一下订单LP-832-A的进度".into(),
                None,
            )
            .await?;
        assert_eq!(hits[0].message_id, m1);
        assert!(serde_json::to_value(&hits[0])?.get("attachments").is_none());

        // Short 2-char Chinese word lookup without model
        let key_hits = store
            .search_recall(
                RecallScope {
                    bot_id: bot_a,
                    through,
                },
                LookupScope::CurrentBot,
                "钥匙".into(),
                None,
            )
            .await?;
        assert_eq!(key_hits[0].message_id, m3);

        // source_bot query with plain Chinese number ("上周3个方案") must NOT be rejected
        let plan_hits = store
            .search_recall(
                RecallScope {
                    bot_id: bot_b,
                    through,
                },
                LookupScope::SourceBot,
                "上周3个方案".into(),
                None,
            )
            .await?;
        assert_eq!(plan_hits[0].message_id, m4);
        assert_eq!(plan_hits[0].bot_name.as_deref(), Some("Orders"));

        // Pure absent code in source_bot returns empty
        let absent = store
            .search_recall(
                RecallScope {
                    bot_id: bot_b,
                    through,
                },
                LookupScope::SourceBot,
                "LP-832-Z".into(),
                None,
            )
            .await?;
        assert!(absent.is_empty(), "{absent:?}");

        // Context expansion returns surrounding messages within scope.through
        let context = store
            .recall_message_context(
                RecallScope {
                    bot_id: bot_a,
                    through: m3,
                },
                LookupScope::CurrentBot,
                m2,
                1,
            )
            .await?;
        assert_eq!(context.len(), 3);
        assert_eq!(context[0].message_id, m1);
        assert!(!context[0].focus);
        assert_eq!(context[1].message_id, m2);
        assert!(context[1].focus);
        assert!(
            serde_json::to_value(&context[1])?
                .get("attachments")
                .is_none()
        );
        assert_eq!(context[2].message_id, m3);
        assert!(!context[2].focus);
        Ok(())
    }

    #[tokio::test]
    async fn recall_bounds_links_and_renamed_titles_without_splitting_characters()
    -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot_id = store.create_bot("Gallery".into()).await?.id;
        let request = store
            .with_connection(move |db| {
                Ok(crate::store::insert_message(
                    db,
                    bot_id,
                    crate::store::Role::User,
                    "Share the drawings.",
                )?)
            })
            .await?;
        let (_, through) = store
            .commit_reply(
                bot_id,
                Uuid::new_v4(),
                "Sketches".into(),
                None,
                Default::default(),
            )
            .await?;
        let first = link_image(&store, bot_id, &[request, through]).await?;
        store
            .knowledge_index(bot_id)
            .update_metadata(first, "画".repeat(300), None, None)
            .await?;
        // Excess links exercise the per-role metadata bounds independently of submission.
        for _ in 0..20 {
            link_image(&store, bot_id, &[request, through]).await?;
        }
        let scope = RecallScope { bot_id, through };
        let messages = store
            .recall_message_context(scope, LookupScope::CurrentBot, through, 1)
            .await?;
        let messages = serde_json::to_value(messages)?;
        for (message, limit) in [(&messages[0], 8), (&messages[1], 20)] {
            let links = message["attachments"].as_array().unwrap();
            assert_eq!(links.len(), limit);
            assert_eq!(links[0]["id"], first.to_string());
            assert_eq!(links[0]["title"], "画".repeat(255));
        }
        let hits = store
            .search_recall(scope, LookupScope::CurrentBot, "Sketches".into(), None)
            .await?;
        assert_eq!(hits[0].attachments.len(), 20);
        Ok(())
    }

    #[tokio::test]
    async fn source_library_only_exposes_visible_titles_and_recallable_links() -> anyhow::Result<()>
    {
        use metheus_protocol::library::LibraryFilter::{All, Files, Media};
        let evidence = crate::store::knowledge::LibraryEvidence::default();
        use serde_json::json;

        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let owner = store.create_bot("Studio".into()).await?.id;
        let caller = store.create_bot("Reader".into()).await?.id;
        let other = store.create_bot("Gallery".into()).await?.id;
        let mut ids = Vec::new();
        for bot in [owner, other, owner, owner] {
            let (_, id) = store
                .commit_reply(
                    bot,
                    Uuid::new_v4(),
                    "Sketch".into(),
                    None,
                    Default::default(),
                )
                .await?;
            ids.push(id);
        }
        let doc = link_image(&store, owner, &ids).await?;
        // A stale foreign link, a future-only upload and the caller's own copy.
        link_image(&store, other, &[ids[0]]).await?;
        link_image(&store, owner, &[ids[3]]).await?;
        link_image(&store, caller, &[ids[0]]).await?;
        let library = store.knowledge_index(owner);
        library
            .update_metadata(
                doc,
                "/private/Hidden/Lamp.png".into(),
                Some("confidential".into()),
                Some("https://example.org/signed".into()),
            )
            .await?;
        let scope = RecallScope {
            bot_id: caller,
            through: ids[2],
        };
        for (query, kind) in [
            ("Hidden", All),
            ("confidential", All),
            ("signed", All),
            ("Lamp", Files),
        ] {
            assert_eq!(
                store
                    .search_library_provenance(scope, query, kind, &evidence)
                    .await?,
                json!({"hits": []})
            );
        }
        let page = store
            .search_library_provenance(scope, "lamp", Media, &evidence)
            .await?;
        let hits = page["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        assert_eq!(hit["document_id"], json!(doc));
        assert_eq!(hit["source_message_ids"], json!([ids[2], ids[0]]));
        for (i, id) in [ids[2], ids[0]].into_iter().enumerate() {
            let message = store
                .recall_message_context(scope, LookupScope::SourceBot, id, 0)
                .await?;
            let message = serde_json::to_value(message)?;
            assert_eq!(
                hit["source_message_created_at"][i],
                message[0]["created_at"]
            );
            assert_ne!(hit["created_at"], message[0]["created_at"]);
            assert_eq!(message[0]["attachments"][0]["title"], "Lamp.png");
        }
        assert_eq!(hit["title"], "Lamp.png");
        library.remove(doc).await?;
        assert_eq!(
            store
                .search_library_provenance(scope, "Lamp", All, &evidence)
                .await?,
            json!({"hits": []})
        );
        assert!(store.delete_bot(caller).await?);
        assert_eq!(
            store
                .search_library_provenance(scope, "Lamp", All, &evidence)
                .await?,
            json!({"hits": []})
        );
        Ok(())
    }

    #[tokio::test]
    async fn source_recall_rechecks_both_bots_after_ranking() -> anyhow::Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let owner = store.create_bot("Studio".into()).await?.id;
        let (_, through) = store
            .commit_reply(
                owner,
                Uuid::new_v4(),
                "Pickup A17".into(),
                None,
                Default::default(),
            )
            .await?;
        for remove_caller in [true, false] {
            let caller = store.create_bot("Caller".into()).await?.id;
            let scope = RecallScope {
                bot_id: caller,
                through,
            };
            let deleting = store.clone();
            let bot = if remove_caller { caller } else { owner };
            let hits = store
                .search_recall_with(
                    scope,
                    LookupScope::SourceBot,
                    "A17".into(),
                    None,
                    move || {
                        assert!(
                            tokio::runtime::Handle::current()
                                .block_on(deleting.delete_bot(bot))
                                .unwrap()
                        );
                    },
                )
                .await?;
            assert!(hits.is_empty());
            assert!(
                store
                    .recall_message_context(scope, LookupScope::SourceBot, through, 1)
                    .await?
                    .is_empty()
            );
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
                    Some([0.0; DIMENSIONS]),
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
