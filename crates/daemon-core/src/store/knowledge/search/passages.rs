//! Bounded passage selection for one observed Library revision.
use super::{BotLibrary, Corpus, PASSAGES, Ranking, Results, chunk_reader, read_chunk};
use crate::store::knowledge::{ParseStatus, ReadPage, read::readable_document};
use anyhow::Result;
use rusqlite::{Connection, params};
use uuid::Uuid;

impl BotLibrary {
    /// Rank only body hits. Metadata cannot distinguish passages within a document.
    pub(in crate::store) async fn ranked_passages(
        &self,
        id: Uuid,
        revision: i64,
        query: &str,
        summary: bool,
    ) -> Result<Option<ReadPage>> {
        let bot = self.bot;
        let query = self
            .prepare_query(query, Corpus::Document { id, revision })
            .await?;
        self.store
            .with_verified_library(bot, Some(id), move |db, _, _, _| {
                let Some(document) = readable_document(db, bot, id, Some(revision))? else {
                    return Ok(None);
                };
                let count: usize = db.query_row(
                    "SELECT count(*) FROM document_chunks WHERE document_id = ?1",
                    [id.as_bytes()],
                    |row| row.get(0),
                )?;
                if count == 0 {
                    return Ok(None);
                }
                let mut ranking = Ranking::default();
                if count > PASSAGES {
                    ranking.body(db, query)?;
                }
                let mut keys: Vec<_> = ranking
                    .keys(&Results::Chunks)
                    .into_iter()
                    .filter_map(|(_, key, _)| key)
                    .take(if summary { 1 } else { PASSAGES })
                    .collect();
                let overview = summary || keys.is_empty();
                if overview {
                    sample(db, id, count, &mut keys)?;
                }
                let mut statement = chunk_reader(db)?;
                let mut chunks = keys
                    .into_iter()
                    .map(|key| {
                        statement
                            .query_row(params![key, id.as_bytes()], |row| read_chunk(row, id, 0.0))
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                if overview {
                    chunks.sort_unstable_by_key(|chunk| chunk.chunk_index);
                }
                let more = count > chunks.len() || document.parse_status != ParseStatus::Ready;
                Ok(Some(ReadPage {
                    document,
                    more,
                    chunks,
                }))
            })
            .await
    }
}

/// Keep the strongest topic hit and fill the remaining slots across the source.
/// Offsets in document order also work with gaps after a page is reprocessed.
fn sample(db: &Connection, id: Uuid, count: usize, keys: &mut Vec<i64>) -> Result<()> {
    let mut statement = db.prepare_cached(
        "SELECT chunk_id FROM document_chunks WHERE document_id = ?1 ORDER BY chunk_index LIMIT 1 OFFSET ?2",
    )?;
    for offset in [0, count - 1, count / 2] {
        if keys.len() == count.min(PASSAGES) {
            break;
        }
        let key = statement.query_row(params![id.as_bytes(), offset], |row| row.get(0))?;
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(())
}
