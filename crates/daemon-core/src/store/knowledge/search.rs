//! Rank keys first. Read the page and its revision in the same admitted Store operation.

use std::collections::{HashMap, HashSet};

use super::read::{CHUNK_COLUMNS, READABLE, read_chunk};
use anyhow::Result;
use metheus_protocol::{SearchMode, library::LibraryFilter};
use rusqlite::{Connection, Rows, Statement, params};
use uuid::Uuid;

use super::embeddings::MISSING;
use super::{
    BotLibrary, ChunkHit, Document, SELECT_DOCUMENT, VISIBLE_DOCUMENTS, read_document, revision,
};
use crate::embedder::{Availability, dot_product};
use crate::lexical;

mod passages;

pub(super) const PASSAGES: usize = 3;

pub struct SearchHits {
    pub library_revision: i64,
    pub mode: SearchMode,
    pub model_id: Option<String>,
    pub note: Option<&'static str>,
    pub hits: Vec<LibraryHit>,
}

pub struct LibraryHit {
    pub document: Document,
    /// A metadata-only match has no body evidence.
    pub chunk: Option<ChunkHit>,
}

#[derive(PartialEq)]
pub(super) enum Results {
    Documents,
    Chunks,
    Hits,
}

impl BotLibrary {
    /// Search current-Bot metadata and ranked body evidence together.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn search_hits(&self, query: &str, limit: u32) -> Result<SearchHits> {
        self.search_filtered_hits(query, LibraryFilter::All, limit)
            .await
    }

    /// Apply the same kind filter as Library browsing before RRF and limiting.
    pub async fn search_filtered_hits(
        &self,
        query: &str,
        filter: LibraryFilter,
        limit: u32,
    ) -> Result<SearchHits> {
        self.ranked(query, super::media_filter(filter), Results::Hits, limit, 0)
            .await
    }

    /// Body-only view of the same ranking, excluding metadata-only results before limiting.
    pub async fn search_chunks(&self, query: &str, limit: u32) -> Result<Vec<ChunkHit>> {
        let page = self.ranked(query, None, Results::Chunks, limit, 0).await?;
        Ok(page.hits.into_iter().filter_map(|hit| hit.chunk).collect())
    }

    pub(super) async fn ranked(
        &self,
        query: &str,
        media: Option<bool>,
        results: Results,
        limit: u32,
        offset: u32,
    ) -> Result<SearchHits> {
        let bot = self.bot;
        let query = self.prepare_query(query, Corpus::Library(media)).await?;
        self.store
            .with_verified_library(bot, None, move |db, _, _, _| {
                let mut ranking = Ranking::default();
                if let Some(fts) = &query.fts {
                    ranking.metadata(db, bot, media, fts, &results)?;
                }
                let model_id = ranking.body(db, query)?;
                let hybrid = model_id.is_some();
                Ok(SearchHits {
                    library_revision: revision(db, bot)?,
                    model_id,
                    mode: if hybrid {
                        SearchMode::Hybrid
                    } else {
                        SearchMode::LexicalOnly
                    },
                    note: (!hybrid)
                        .then_some("Semantic search is unavailable. Results use keywords only."),
                    hits: ranking.page(db, results, limit, offset)?,
                })
            })
            .await
    }

    async fn prepare_query(&self, text: &str, corpus: Corpus) -> Result<Query> {
        let fts = lexical::build_fts_query(text);
        let vector = if fts.is_some() {
            self.query_vector(text, corpus).await?
        } else {
            None
        };
        Ok(Query {
            bot: self.bot,
            corpus,
            fts,
            vector,
        })
    }

    async fn query_vector(&self, text: &str, corpus: Corpus) -> Result<Option<(String, Vec<f32>)>> {
        let Some(provider) = &self.store.library_provider else {
            return Ok(None);
        };
        if provider.availability() != Availability::Ready || provider.dimensions() == 0 {
            return Ok(None);
        }
        // Don't queue behind inference during backfill. The final read checks
        // coverage again in case a parser published while we encoded the query.
        let bot = self.bot;
        let model = provider.model_id().to_owned();
        let width = provider.dimensions();
        let version = self.chunk_budget().version();
        let ready: bool = self
            .store
            .with_library(bot, move |db, _, _| {
                let chunks = format!(
                    "FROM documents d JOIN document_chunks c ON c.document_id = d.document_id
                WHERE d.bot_id = ?1 AND d.removed_from_library = 0 {READABLE}"
                );
                let missing = format!("d.chunker_version IS NOT ?4 OR {MISSING}");
                Ok(match corpus {
                    Corpus::Library(_) => db.query_row(
                        &format!("SELECT NOT EXISTS (SELECT 1 {chunks} AND ({missing}))"),
                        params![bot.as_bytes(), model, width * 4, version],
                        |row| row.get(0),
                    )?,
                    Corpus::Document { id, revision } => db.query_row(
                        &format!(
                            "SELECT count(*) > ?7 AND count(*) FILTER (WHERE {missing}) = 0
                        {chunks} AND d.document_id = ?5 AND d.document_revision = ?6"
                        ),
                        params![
                            bot.as_bytes(),
                            model,
                            width * 4,
                            version,
                            id.as_bytes(),
                            revision,
                            PASSAGES
                        ],
                        |row| row.get(0),
                    )?,
                })
            })
            .await?;
        if !ready {
            return Ok(None);
        }
        Ok(provider
            .embed_query(text.to_owned())
            .await
            .ok()
            .filter(|v| v.len() == width && v.iter().all(|x| x.is_finite()))
            .map(|v| (provider.model_id().to_owned(), v)))
    }
}

const VISIBLE: &str = "FROM documents d LEFT JOIN library_assets a
    ON a.bot_id = d.bot_id AND a.asset_id = d.asset_id";

// Carry the same scope from vector coverage through both ranking passes.
struct Query {
    bot: Uuid,
    corpus: Corpus,
    fts: Option<String>,
    vector: Option<(String, Vec<f32>)>,
}

#[derive(Clone, Copy)]
enum Corpus {
    Library(Option<bool>),
    Document { id: Uuid, revision: i64 },
}

impl Corpus {
    fn predicate(self) -> &'static str {
        match self {
            Self::Library(_) => VISIBLE_DOCUMENTS,
            Self::Document { .. } => {
                "WHERE d.bot_id = ?1 AND d.removed_from_library = 0
                AND d.document_id = ?2 AND d.document_revision = ?4"
            }
        }
    }

    fn query<'stmt>(
        self,
        stmt: &'stmt mut Statement<'_>,
        bot: Uuid,
        term: &str,
    ) -> rusqlite::Result<Rows<'stmt>> {
        match self {
            Self::Library(media) => stmt.query(params![bot.as_bytes(), media, term]),
            Self::Document { id, revision } => {
                stmt.query(params![bot.as_bytes(), id.as_bytes(), term, revision])
            }
        }
    }
}

fn chunk_reader(db: &Connection) -> rusqlite::Result<rusqlite::CachedStatement<'_>> {
    db.prepare_cached(&format!(
        "SELECT {CHUNK_COLUMNS} FROM document_chunks c WHERE c.chunk_id = ?1 AND c.document_id = ?2"
    ))
}

#[derive(Default)]
struct Ranking {
    metadata: HashMap<i64, usize>,
    chunks: HashMap<(i64, i64), f32>,
}

impl Ranking {
    fn body(&mut self, db: &Connection, query: Query) -> Result<Option<String>> {
        if let Some(fts) = query.fts {
            self.lexical(db, query.bot, query.corpus, &fts)?;
        }
        match query.vector {
            Some((model, vector))
                if self.dense(db, query.bot, query.corpus, &model, &vector)? =>
            {
                Ok(Some(model))
            }
            _ => Ok(None),
        }
    }

    fn metadata(
        &mut self,
        db: &Connection,
        bot: Uuid,
        media: Option<bool>,
        fts: &str,
        results: &Results,
    ) -> Result<()> {
        // The drawer can show disconnected metadata. Agent tools cannot.
        let access = if *results == Results::Hits {
            READABLE
        } else {
            ""
        };
        let mut metadata = db.prepare_cached(&format!(
            "SELECT d.id {VISIBLE} JOIN documents_fts ON documents_fts.rowid = d.id
             {VISIBLE_DOCUMENTS} {access} AND documents_fts MATCH ?3 ORDER BY rank, d.created_at DESC, d.id DESC"
        ))?;
        for (rank, id) in metadata
            .query_map(params![bot.as_bytes(), media, fts], |row| row.get(0))?
            .enumerate()
        {
            self.metadata.insert(id?, rank);
        }
        Ok(())
    }

    fn lexical(&mut self, db: &Connection, bot: Uuid, corpus: Corpus, fts: &str) -> Result<()> {
        let scope = corpus.predicate();
        let mut chunks = db.prepare_cached(&format!(
            "SELECT d.id, c.chunk_id {VISIBLE}
             JOIN document_chunks c ON c.document_id = d.document_id
             JOIN document_chunks_fts ON document_chunks_fts.rowid = c.chunk_id
             {scope} {READABLE} AND document_chunks_fts MATCH ?3 ORDER BY rank, c.chunk_id"
        ))?;
        let rows = corpus
            .query(&mut chunks, bot, fts)?
            .mapped(|row| Ok((row.get(0)?, row.get(1)?)));
        for (rank, key) in rows.enumerate() {
            self.chunks
                .insert(key?, lexical::rrf_score(Some(rank), None, 0));
        }
        Ok(())
    }

    fn dense(
        &mut self,
        db: &Connection,
        bot: Uuid,
        corpus: Corpus,
        model: &str,
        query: &[f32],
    ) -> Result<bool> {
        let scope = corpus.predicate();
        let mut stmt = db.prepare_cached(&format!(
            "SELECT d.id, c.chunk_id, e.embedding {VISIBLE}
             JOIN document_chunks c ON c.document_id = d.document_id
             LEFT JOIN chunk_embeddings e ON e.chunk_id = c.chunk_id AND e.model_id = ?3
             {scope} {READABLE}"
        ))?;
        let mut rows = corpus.query(&mut stmt, bot, model)?;
        let mut scores = Vec::new();
        while let Some(row) = rows.next()? {
            let rusqlite::types::ValueRef::Blob(bytes) = row.get_ref(2)? else {
                return Ok(false);
            };
            if bytes.len() != size_of_val(query) {
                return Ok(false);
            }
            let similarity = dot_product(bytes, query);
            if !similarity.is_finite() {
                return Ok(false);
            }
            if similarity > 0. {
                scores.push((similarity, (row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)));
            }
        }
        scores.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        for (rank, (_, key)) in scores.into_iter().enumerate() {
            *self.chunks.entry(key).or_default() += lexical::rrf_score(None, Some(rank), 0);
        }
        Ok(true)
    }

    fn keys(self, results: &Results) -> Vec<(i64, Option<i64>, f32)> {
        // Metadata adds one vote per matching chunk. It never manufactures body evidence
        // or lets a document with many chunks accumulate more votes than a short one.
        let mut keys = Vec::new();
        let mut matched = HashSet::new();
        for ((doc, chunk), score) in self.chunks {
            matched.insert(doc);
            keys.push((
                doc,
                Some(chunk),
                score + lexical::rrf_score(self.metadata.get(&doc).copied(), None, 0),
            ));
        }
        if *results != Results::Chunks {
            for (doc, rank) in self.metadata {
                if !matched.contains(&doc) {
                    keys.push((doc, None, lexical::rrf_score(Some(rank), None, 0)));
                }
            }
        }
        keys.sort_unstable_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
        keys
    }

    fn page(
        self,
        db: &Connection,
        results: Results,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<LibraryHit>> {
        let keys = self.keys(&results);
        let mut matched = HashSet::new();
        let mut documents = db.prepare_cached(&format!("{SELECT_DOCUMENT} WHERE d.id = ?1"))?;
        let mut chunks = chunk_reader(db)?;
        keys.into_iter()
            .filter(|(doc, _, _)| results != Results::Documents || matched.insert(*doc))
            .skip(offset as usize)
            .take(limit as usize)
            .map(|(doc, chunk, score)| {
                let document = documents.query_row([doc], read_document)?;
                let chunk = match chunk {
                    Some(id) if results != Results::Documents => Some(
                        chunks.query_row(params![id, document.id.as_bytes()], |row| {
                            read_chunk(row, document.id, -f64::from(score))
                        })?,
                    ),
                    _ => None,
                };
                Ok(LibraryHit { document, chunk })
            })
            .collect()
    }
}
