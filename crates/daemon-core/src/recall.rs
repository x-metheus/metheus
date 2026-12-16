use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
#[cfg(feature = "recall")]
use fastembed::{
    InitOptionsUserDefined, Pooling, QuantizationMode, TextEmbedding, TokenizerFiles,
    UserDefinedEmbeddingModel,
};
#[cfg(feature = "recall")]
use ort::environment::GlobalThreadPoolOptions;
#[cfg(feature = "recall")]
use rayon::{ThreadPool, ThreadPoolBuilder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

use crate::cards::{CardPart, CardResponse};
use crate::recall_assets::{self, ModelLocation};
use crate::store::{Role, Store};

pub const TOOL_NAME: &str = "recall";
pub(crate) const DIMENSIONS: usize = 384;
const PASSAGE_BYTES: usize = 480;
const PASSAGE_OVERLAP: usize = 80;
const MAX_QUERY_BYTES: usize = 4_096;

#[derive(Clone, Copy)]
pub struct RecallScope {
    pub bot_id: Uuid,
    pub through: i64,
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

#[derive(Clone, Copy, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    rename = "RecallAvailability",
    tag = "status",
    rename_all = "snake_case"
)]
pub enum Availability {
    Loading,
    Ready,
    Unavailable { reason: Unavailable },
}

#[derive(Clone, Copy, Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename = "RecallUnavailable", rename_all = "snake_case")]
pub enum Unavailable {
    NotConfigured,
    ModelMissing,
    ModelUnreadable,
    VerificationFailed,
    InitializationFailed,
    DownloadFailed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueryError {
    InvalidQuery,
    Loading,
    Unavailable,
    Failed,
}

impl fmt::Display for QueryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidQuery => "invalid Recall query",
            Self::Loading => "Recall model is loading",
            Self::Unavailable => "Recall model is unavailable",
            Self::Failed => "Recall lookup failed",
        })
    }
}

impl std::error::Error for QueryError {}

#[derive(Clone)]
pub struct Recall(Arc<RecallInner>);

struct RecallInner {
    model: OnceLock<Result<Encoder, Unavailable>>,
    store: Store,
    inference: Mutex<()>,
    changes: Notify,
}

impl Recall {
    pub fn start(runtime: &Handle, location: Option<ModelLocation>, store: Store) -> Self {
        let recall = Self(Arc::new(RecallInner {
            model: OnceLock::new(),
            store,
            inference: Mutex::default(),
            changes: Notify::new(),
        }));
        if let Some(location) = location {
            let recall = recall.clone();
            runtime.spawn(async move {
                let loaded = ensure_model(location.directory, location.download).await;
                let ready = loaded.is_ok();
                let _ = recall.0.model.set(loaded);
                if ready {
                    let mut after = 0;
                    loop {
                        if recall.backfill(None, &mut after).await.is_err() {
                            tracing::warn!(
                                code = "recall_index_failed",
                                "Recall could not index Conversation history"
                            );
                        }
                        recall.0.changes.notified().await;
                    }
                }
            });
        } else {
            let _ = recall.0.model.set(Err(Unavailable::NotConfigured));
        }
        recall
    }

    /// Current time in the same display zone as recalled messages.
    pub fn current_time(&self) -> String {
        crate::store::local_time(chrono::Utc::now(), self.0.store.message_time_zone())
    }

    pub fn availability(&self) -> Availability {
        match self.0.model.get() {
            None => Availability::Loading,
            Some(Ok(_)) => Availability::Ready,
            Some(Err(reason)) => Availability::Unavailable { reason: *reason },
        }
    }

    pub(crate) fn history_changed(&self) {
        self.0.changes.notify_one();
    }

    fn encoder(&self) -> Result<&Encoder> {
        self.0
            .model
            .get()
            .and_then(|model| model.as_ref().ok())
            .context("Recall model unavailable")
    }

    async fn backfill(
        &self,
        scope: Option<(RecallScope, LookupScope)>,
        after: &mut i64,
    ) -> Result<()> {
        loop {
            // Release inference between database batches so Recall queries can run during backfill.
            let _inference = self.0.inference.lock().await;
            let pending = self.0.store.unindexed_messages(*after, scope).await?;
            let Some(last) = pending.last() else {
                return Ok(());
            };
            let through = last.id;
            let recall = self.clone();
            let rows = tokio::task::spawn_blocking(move || {
                let encoder = recall.encoder()?;
                pending
                    .into_iter()
                    .map(|message| {
                        let spans = passages(&message.text);
                        let mut bytes = Vec::new();
                        for (start, end) in spans {
                            let vector = encoder.embed("passage: ", &message.text[start..end])?;
                            bytes.extend(vector.into_iter().flat_map(f32::to_le_bytes));
                        }
                        Ok((message.id, message.bot, bytes))
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .await??;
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

    /// Searches original messages within the caller's Conversation history boundary.
    ///
    /// # Errors
    ///
    /// Returns a [`QueryError`] if the query is invalid, the model is loading or
    /// unavailable, or the lookup fails.
    pub async fn query(
        &self,
        scope: RecallScope,
        lookup: LookupScope,
        query: &str,
    ) -> Result<Vec<Hit>, QueryError> {
        let query = query.trim();
        if query.is_empty() || query.len() > MAX_QUERY_BYTES {
            return Err(QueryError::InvalidQuery);
        }
        match self.availability() {
            Availability::Loading => Err(QueryError::Loading),
            Availability::Unavailable { .. } => Err(QueryError::Unavailable),
            Availability::Ready => self
                .search(scope, lookup, query)
                .await
                .map_err(|_| QueryError::Failed),
        }
    }

    async fn search(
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
        let guard = self.0.inference.lock().await;
        let recall = self.clone();
        let query = query.to_owned();
        let (query, vector) = tokio::task::spawn_blocking(move || {
            let vector = recall.encoder()?.embed("query: ", &query)?;
            Ok::<_, anyhow::Error>((query, vector))
        })
        .await??;
        drop(guard);
        self.0
            .store
            .search_recall(scope, lookup, query, vector)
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

pub(crate) fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        .map(|token| token.trim_matches(['-', '_', '.']))
        .filter(|token| token.len() >= 3 && token.bytes().any(|byte| byte.is_ascii_digit()))
}

#[cfg(feature = "recall")]
struct Encoder {
    model: TextEmbedding,
    tokenizers: ThreadPool,
}

#[cfg(feature = "recall")]
impl Encoder {
    fn embed(&self, prefix: &str, text: &str) -> Result<[f32; DIMENSIONS]> {
        let input = format!("{prefix}{text}");
        // Dynamic quantization adjusts to each input. Encode passages and queries individually.
        let embeddings = self
            .tokenizers
            .install(|| self.model.embed(vec![input], None))?;
        let [embedding]: [_; 1] = embeddings
            .try_into()
            .map_err(|_| anyhow::anyhow!("expected one Recall vector"))?;
        let vector: [f32; DIMENSIONS] = embedding
            .try_into()
            .map_err(|_| anyhow::anyhow!("unexpected Recall vector width"))?;
        anyhow::ensure!(
            vector.iter().all(|value| value.is_finite()),
            "non-finite Recall vector"
        );
        Ok(vector)
    }
}

#[cfg(not(feature = "recall"))]
enum Encoder {}

#[cfg(not(feature = "recall"))]
impl Encoder {
    fn embed(&self, _prefix: &str, _text: &str) -> Result<[f32; DIMENSIONS]> {
        match *self {}
    }
}

pub async fn prepare_model(directory: PathBuf, download: bool) -> Result<(), Unavailable> {
    ensure_model(directory, download).await.map(drop)
}

async fn ensure_model(directory: PathBuf, download: bool) -> Result<Encoder, Unavailable> {
    let staged = if download
        && !tokio::fs::try_exists(&directory)
            .await
            .map_err(recall_assets::file_error)?
    {
        Some(recall_assets::download(&directory).await?)
    } else {
        None
    };
    tokio::task::spawn_blocking(move || {
        let source = staged
            .as_ref()
            .map_or(directory.as_path(), |stage| stage.path());
        let model = load_model(source)?;
        if let Some(staged) = staged {
            std::fs::rename(staged.path(), &directory).map_err(recall_assets::file_error)?;
        }
        Ok(model)
    })
    .await
    .unwrap_or(Err(Unavailable::InitializationFailed))
}

#[cfg(feature = "recall")]
fn load_model(directory: &Path) -> Result<Encoder, Unavailable> {
    let onnx = recall_assets::ONNX.read(directory)?;
    let tokenizer = TokenizerFiles {
        tokenizer_file: recall_assets::TOKENIZER.read(directory)?,
        config_file: recall_assets::CONFIG.read(directory)?,
        special_tokens_map_file: recall_assets::SPECIAL_TOKENS.read(directory)?,
        tokenizer_config_file: recall_assets::TOKENIZER_CONFIG.read(directory)?,
    };

    // FastEmbed's per-session default follows host CPU count. Use a bounded
    // global ONNX pool so an idle Recall model does not spin alongside chat.
    let threads = GlobalThreadPoolOptions::default()
        .with_intra_threads(3)
        .and_then(|options| options.with_inter_threads(1))
        .and_then(|options| options.with_spin_control(false))
        .map_err(|_| Unavailable::InitializationFailed)?;
    ort::init()
        .with_global_thread_pool(threads)
        .commit()
        .map_err(|_| Unavailable::InitializationFailed)?;

    let tokenizers = ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .map_err(|_| Unavailable::InitializationFailed)?;
    let model = UserDefinedEmbeddingModel::new(onnx, tokenizer)
        .with_pooling(Pooling::Mean)
        .with_quantization(QuantizationMode::Dynamic);
    let model = tokenizers
        .install(|| {
            TextEmbedding::try_new_from_user_defined(model, InitOptionsUserDefined::default())
        })
        .map_err(|_| Unavailable::InitializationFailed)?;
    let encoder = Encoder { model, tokenizers };
    encoder
        .embed("query: ", "Recall model check")
        .map_err(|_| Unavailable::InitializationFailed)?;
    Ok(encoder)
}

#[cfg(not(feature = "recall"))]
fn load_model(directory: &Path) -> Result<Encoder, Unavailable> {
    let _ = recall_assets::ONNX.read(directory)?;
    let _ = recall_assets::TOKENIZER.read(directory)?;
    let _ = recall_assets::CONFIG.read(directory)?;
    let _ = recall_assets::SPECIAL_TOKENS.read(directory)?;
    let _ = recall_assets::TOKENIZER_CONFIG.read(directory)?;
    Err(Unavailable::InitializationFailed)
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Handle;
    use uuid::Uuid;

    use super::{LookupScope, QueryError, Recall, RecallScope, Store};

    #[tokio::test]
    async fn recall_query_validates_utf8_byte_length_before_checking_model() {
        let file = tempfile::NamedTempFile::new().expect("create a test database");
        let store = Store::open(file.path()).expect("open the test Store");
        let recall = Recall::start(&Handle::current(), None, store);
        let scope = RecallScope {
            bot_id: Uuid::new_v4(),
            through: 0,
        };
        let at_limit = "é".repeat(2048);
        for (query, expected) in [
            (" \n\t".to_owned(), QueryError::InvalidQuery),
            (format!("{at_limit}!"), QueryError::InvalidQuery),
            (format!(" {at_limit} "), QueryError::Unavailable),
        ] {
            let error = recall
                .query(scope, LookupScope::CurrentBot, &query)
                .await
                .expect_err("the query must fail without a configured model");
            assert_eq!(error, expected);
        }
    }
}
