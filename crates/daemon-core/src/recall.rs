use std::fmt;
use std::sync::Arc;

use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::cards::{CardPart, CardResponse};
pub use crate::embedder::{Availability, DIMENSIONS, Embedder, Unavailable, prepare_model};
use crate::recall_assets::ModelLocation;
use crate::store::{Role, Store};

pub const TOOL_NAME: &str = "recall";
pub const MAX_CONTEXT_WINDOW: usize = 2;
const PASSAGE_BYTES: usize = 480;
const PASSAGE_OVERLAP: usize = 80;
const MAX_QUERY_BYTES: usize = 4_096;

#[derive(Clone, Copy)]
pub struct RecallScope {
    pub bot_id: Uuid,
    pub through: i64,
}

pub use metheus_protocol::SearchMode;

#[derive(Debug, Serialize)]
pub struct QueryOutcome {
    pub mode: SearchMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
    pub messages: Vec<Hit>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Attachment {
    pub(crate) id: Uuid,
    pub(crate) title: String,
    pub(crate) kind: String,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub(crate) bot_id: Uuid,
    pub(crate) message_id: i64,
    pub(crate) created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bot_name: Option<String>,
    pub(crate) role: Role,
    pub(crate) text: String,
    pub(crate) start_byte: usize,
    pub(crate) end_byte: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) truncated: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) attachments: Vec<Attachment>,
}

#[derive(Debug, Serialize)]
pub struct ContextMessage {
    pub(crate) bot_id: Uuid,
    pub(crate) message_id: i64,
    pub(crate) created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bot_name: Option<String>,
    pub(crate) role: Role,
    pub(crate) text: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) focus: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) attachments: Vec<Attachment>,
}

#[derive(Clone, Copy)]
pub enum CardRead {
    /// Exact evidence returned to the model can satisfy a reread after a conflict.
    Recall,
    /// Loading the surface to validate a proposed update cannot satisfy a reread.
    Refresh,
}

#[derive(Debug, Serialize)]
pub struct CardEvidence {
    #[serde(skip)]
    pub reread_required: bool,
    pub(crate) bot_id: Uuid,
    pub(crate) message_id: i64,
    pub(crate) created_at: String,
    pub card: CardPart,
    pub(crate) actions: Vec<ActionEvidence>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ActionEvidence {
    pub(crate) group_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) item_key: Option<String>,
    pub(crate) blocking: bool,
    pub(crate) repeatable: bool,
    pub(crate) available: bool,
    #[serde(flatten)]
    pub(crate) outcome: Outcome,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum Outcome {
    Pending,
    Skipped,
    Accepted {
        message_id: i64,
        response: Box<CardResponse>,
    },
}

#[derive(Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupScope {
    #[default]
    CurrentBot,
    SourceBot,
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueryError {
    InvalidQuery,
    Failed,
}

impl fmt::Display for QueryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidQuery => "invalid Recall query",
            Self::Failed => "Recall lookup failed",
        })
    }
}

impl std::error::Error for QueryError {}

#[derive(Clone)]
pub struct Recall(Arc<RecallInner>);

struct RecallInner {
    embedder: Embedder,
    store: Store,
    changes: Notify,
}

impl Recall {
    pub fn start(runtime: &Handle, location: Option<ModelLocation>, store: Store) -> Self {
        let embedder = Embedder::start(runtime, location);
        Self::with_embedder(runtime, embedder, store)
    }

    pub fn with_embedder(runtime: &Handle, embedder: Embedder, store: Store) -> Self {
        let recall = Self(Arc::new(RecallInner {
            embedder,
            store,
            changes: Notify::new(),
        }));
        let worker = recall.clone();
        runtime.spawn(async move {
            if worker.0.embedder.wait_ready().await {
                let mut after = 0;
                loop {
                    if worker.backfill(None, &mut after).await.is_err() {
                        tracing::warn!(
                            code = "recall_index_failed",
                            "Recall could not index Conversation history"
                        );
                    }
                    worker.0.changes.notified().await;
                }
            }
        });
        recall
    }

    /// Access the shared local embedding engine.
    #[must_use]
    pub fn embedder(&self) -> &Embedder {
        &self.0.embedder
    }

    /// Current time in the same display zone as recalled messages.
    pub fn current_time(&self) -> String {
        crate::store::local_time(chrono::Utc::now(), self.0.store.message_time_zone())
    }

    #[must_use]
    pub fn availability(&self) -> Availability {
        self.0.embedder.availability()
    }

    pub(crate) fn history_changed(&self) {
        self.0.changes.notify_one();
    }

    async fn backfill(
        &self,
        scope: Option<(RecallScope, LookupScope)>,
        after: &mut i64,
    ) -> Result<()> {
        loop {
            let pending = self.0.store.unindexed_messages(*after, scope).await?;
            let Some(last) = pending.last() else {
                return Ok(());
            };
            let through = last.id;
            // Release inference between database batches so Recall queries can run during backfill.
            let rows = self
                .0
                .embedder
                .run_blocking(move |encoder| {
                    pending
                        .into_iter()
                        .map(|message| {
                            let spans = passages(&message.text);
                            let mut bytes = Vec::new();
                            for (start, end) in spans {
                                let vector = encoder.embed_passage(&message.text[start..end])?;
                                bytes.extend(vector.into_iter().flat_map(f32::to_le_bytes));
                            }
                            Ok((message.id, message.bot, bytes))
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .await?;
            self.0.store.save_recall_vectors(rows).await?;
            *after = through;
        }
    }

    /// Reads a committed Bot Card without a search model. Missing and out-of-scope
    /// revisions are indistinguishable.
    ///
    /// # Errors
    /// Returns [`QueryError::Failed`] if the stored evidence cannot be read.
    pub async fn card(
        &self,
        scope: RecallScope,
        card_id: Uuid,
        revision: Option<u32>,
        purpose: CardRead,
    ) -> Result<Option<CardEvidence>, QueryError> {
        self.0
            .store
            .recall_card(scope, card_id, revision, purpose)
            .await
            .map_err(|_| QueryError::Failed)
    }

    /// Require an exact read of the current card after a conflicting update.
    ///
    /// # Errors
    /// Returns [`QueryError::Failed`] if the card is unavailable or the write fails.
    pub async fn require_reread(
        &self,
        scope: RecallScope,
        card_id: Uuid,
    ) -> Result<(), QueryError> {
        self.0
            .store
            .require_card_reread(scope, card_id)
            .await
            .map_err(|_| QueryError::Failed)
    }

    /// Reads a message in full along with up to `context_window` surrounding messages in the same
    /// Conversation, bounded by `scope.through`. Works without an embedding model.
    ///
    /// # Errors
    /// Returns [`QueryError::InvalidQuery`] if `message_id <= 0` or [`QueryError::Failed`] on DB error.
    pub async fn message_context(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        message_id: i64,
        context_window: usize,
    ) -> Result<Vec<ContextMessage>, QueryError> {
        if message_id <= 0 {
            return Err(QueryError::InvalidQuery);
        }
        if scope.through == 0 || message_id > scope.through {
            return Ok(Vec::new());
        }
        let window = context_window.min(MAX_CONTEXT_WINDOW);
        self.0
            .store
            .recall_message_context(scope, lookup, message_id, window)
            .await
            .map_err(|_| QueryError::Failed)
    }

    /// Searches original messages within the caller's Conversation history boundary.
    /// Uses hybrid lexical + vector RRF when the local model is ready, and degrades to
    /// lexical-only FTS5 search while the model is loading or unavailable.
    ///
    /// # Errors
    /// Returns [`QueryError::InvalidQuery`] if the query is empty or oversized, or
    /// [`QueryError::Failed`] if the lookup fails.
    pub async fn query(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        query: &str,
    ) -> Result<QueryOutcome, QueryError> {
        let query = query.trim();
        if query.is_empty() || query.len() > MAX_QUERY_BYTES {
            return Err(QueryError::InvalidQuery);
        }
        match self.availability() {
            Availability::Ready => {
                let messages = self
                    .search_hybrid(scope, lookup, query)
                    .await
                    .map_err(|_| QueryError::Failed)?;
                Ok(QueryOutcome {
                    mode: SearchMode::Hybrid,
                    note: None,
                    messages,
                })
            }
            Availability::Loading => {
                let messages = self
                    .search_lexical_only(scope, lookup, query)
                    .await
                    .map_err(|_| QueryError::Failed)?;
                Ok(QueryOutcome {
                    mode: SearchMode::LexicalOnly,
                    note: Some(
                        "Recall is preparing its local model; results used lexical search only.",
                    ),
                    messages,
                })
            }
            Availability::Unavailable { .. } => {
                let messages = self
                    .search_lexical_only(scope, lookup, query)
                    .await
                    .map_err(|_| QueryError::Failed)?;
                Ok(QueryOutcome {
                    mode: SearchMode::LexicalOnly,
                    note: Some(
                        "The local Recall model is unavailable; results used lexical search only.",
                    ),
                    messages,
                })
            }
        }
    }

    async fn search_hybrid(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        query: &str,
    ) -> Result<Vec<Hit>> {
        if scope.through == 0 {
            return Ok(Vec::new());
        }
        // A follow-up can arrive before the background index catches up.
        self.backfill(Some((scope, lookup)), &mut 0).await?;
        let vector = self.0.embedder.embed_query(query.to_owned()).await?;
        self.0
            .store
            .search_recall(scope, lookup, query.to_owned(), Some(vector))
            .await
    }

    async fn search_lexical_only(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        query: &str,
    ) -> Result<Vec<Hit>> {
        if scope.through == 0 {
            return Ok(Vec::new());
        }
        self.0
            .store
            .search_recall(scope, lookup, query.to_owned(), None)
            .await
    }
}

pub(crate) fn passages(text: &str) -> impl Iterator<Item = (usize, usize)> + Clone + '_ {
    std::iter::successors((!text.is_empty()).then_some(0_usize), |&start| {
        let end = text.floor_char_boundary(start.saturating_add(PASSAGE_BYTES));
        (end < text.len()).then(|| text.floor_char_boundary(end - PASSAGE_OVERLAP))
    })
    .map(|start| {
        (
            start,
            text.floor_char_boundary(start.saturating_add(PASSAGE_BYTES)),
        )
    })
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Handle;
    use uuid::Uuid;

    use super::{LookupScope, QueryError, Recall, RecallScope, SearchMode, Store};

    #[tokio::test]
    async fn recall_query_validates_utf8_byte_length_and_degrades_to_lexical_without_model() {
        let file = tempfile::NamedTempFile::new().expect("create a test database");
        let store = Store::open(file.path()).expect("open the test Store");
        let recall = Recall::start(&Handle::current(), None, store);
        let scope = RecallScope {
            bot_id: Uuid::new_v4(),
            through: 0,
        };
        let at_limit = "é".repeat(2048);
        for query in [" \n\t".to_owned(), format!("{at_limit}!")] {
            let error = recall
                .query(scope, LookupScope::CurrentBot, &query)
                .await
                .expect_err("empty or oversized query must be rejected");
            assert_eq!(error, QueryError::InvalidQuery);
        }
        let outcome = recall
            .query(scope, LookupScope::CurrentBot, &format!(" {at_limit} "))
            .await
            .expect("valid query degrades to lexical-only without a configured model");
        assert_eq!(outcome.mode, SearchMode::LexicalOnly);
        assert!(
            outcome
                .note
                .is_some_and(|note| note.contains("Recall model is unavailable"))
        );
        assert!(outcome.messages.is_empty());
    }
}
