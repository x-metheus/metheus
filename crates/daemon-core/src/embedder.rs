//! Shared local embedding engine for Recall and Bot Library indexing.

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
use serde::Serialize;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, watch};

use crate::recall_assets::{self, ModelLocation};

/// Vector dimensionality of the pinned multilingual-e5-small model.
pub const DIMENSIONS: usize = 384;

/// Similarity of normalized vectors after the caller verifies the stored layout.
pub(crate) fn dot_product(bytes: &[u8], vector: &[f32]) -> f32 {
    bytes
        .chunks_exact(size_of::<f32>())
        .zip(vector.iter())
        .map(|(bytes, query)| {
            f32::from_le_bytes(bytes.try_into().expect("four bytes per vector value")) * query
        })
        .sum::<f32>()
}

/// Prefix required by E5 models for indexed passages.
pub const PASSAGE_PREFIX: &str = "passage: ";

/// Prefix required by E5 models for search queries.
pub const QUERY_PREFIX: &str = "query: ";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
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

/// Shared, cheaply cloneable handle to the local embedding model.
#[derive(Clone)]
pub struct Embedder(Arc<EmbedderInner>);

struct EmbedderInner {
    model: OnceLock<Result<Encoder, Unavailable>>,
    status: watch::Sender<Availability>,
    inference: Arc<Mutex<()>>,
}

impl Embedder {
    /// Start loading (and optionally downloading) the local embedding model in the background.
    pub fn start(runtime: &Handle, location: Option<ModelLocation>) -> Self {
        let initial = if location.is_some() {
            Availability::Loading
        } else {
            Availability::Unavailable {
                reason: Unavailable::NotConfigured,
            }
        };
        let (status, _) = watch::channel(initial);
        let embedder = Self(Arc::new(EmbedderInner {
            model: OnceLock::new(),
            status,
            inference: Arc::default(),
        }));
        if let Some(location) = location {
            let worker = embedder.clone();
            runtime.spawn(async move {
                let loaded = ensure_model(location.directory, location.download).await;
                let state = match &loaded {
                    Ok(_) => Availability::Ready,
                    Err(reason) => Availability::Unavailable { reason: *reason },
                };
                let _ = worker.0.model.set(loaded);
                // Loading can finish before Recall or the Library subscribes.
                worker.0.status.send_replace(state);
            });
        } else {
            let _ = embedder.0.model.set(Err(Unavailable::NotConfigured));
        }
        embedder
    }

    /// Return the current readiness state without blocking.
    #[must_use]
    pub fn availability(&self) -> Availability {
        *self.0.status.borrow()
    }

    /// Wait until model loading finishes; returns `true` if `Ready`, `false` if `Unavailable`.
    pub async fn wait_ready(&self) -> bool {
        let mut rx = self.0.status.subscribe();
        loop {
            let state = *rx.borrow_and_update();
            match state {
                Availability::Ready => return true,
                Availability::Unavailable { .. } => return false,
                Availability::Loading => {
                    if rx.changed().await.is_err() {
                        return matches!(self.availability(), Availability::Ready);
                    }
                }
            }
        }
    }

    /// Encode a single search query on the blocking thread pool.
    ///
    /// # Errors
    /// Returns an error if the model is unavailable or inference fails.
    pub async fn embed_query(&self, query: String) -> Result<[f32; DIMENSIONS]> {
        self.embed_with_prefix(QUERY_PREFIX, query).await
    }

    /// Encode a single document or message passage on the blocking thread pool.
    ///
    /// # Errors
    /// Returns an error if the model is unavailable or inference fails.
    pub async fn embed_passage(&self, passage: String) -> Result<[f32; DIMENSIONS]> {
        self.embed_with_prefix(PASSAGE_PREFIX, passage).await
    }

    /// Acquire serialized access to the local inference engine and run a blocking encoding closure.
    ///
    /// # Errors
    /// Returns an error if the model is unavailable, the blocking task fails, or `f` fails.
    pub async fn run_blocking<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&EncoderHandle<'_>) -> Result<T> + Send + 'static,
    {
        let guard = self.0.inference.clone().lock_owned().await;
        let embedder = self.clone();
        tokio::task::spawn_blocking(move || {
            // Cancelling a Library job cannot stop an in-flight blocking call.
            // Keep exclusive access until that call actually returns.
            let _guard = guard;
            let encoder = embedder.encoder()?;
            f(&EncoderHandle(encoder))
        })
        .await?
    }

    async fn embed_with_prefix(
        &self,
        prefix: &'static str,
        text: String,
    ) -> Result<[f32; DIMENSIONS]> {
        self.run_blocking(move |encoder| encoder.embed(prefix, &text))
            .await
    }

    fn encoder(&self) -> Result<&Encoder> {
        self.0
            .model
            .get()
            .and_then(|model| model.as_ref().ok())
            .context("embedding model unavailable")
    }
}

#[tokio::test]
async fn model_load_result_survives_until_the_first_subscriber() {
    let directory = tempfile::tempdir().unwrap();
    let embedder = Embedder::start(
        &Handle::current(),
        Some(ModelLocation::local(directory.path().to_owned())),
    );
    // The status endpoint only reads availability. Recall may subscribe later.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while embedder.availability() == Availability::Loading {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            embedder.availability(),
            Availability::Unavailable {
                reason: Unavailable::ModelMissing,
            }
        );
        assert!(!embedder.wait_ready().await);
    })
    .await
    .expect("loading finishes even without a subscriber");
}

/// Borrowed handle to the loaded local encoder inside [`Embedder::run_blocking`].
pub struct EncoderHandle<'a>(&'a Encoder);

impl EncoderHandle<'_> {
    /// Encode a single text span with the given E5 prefix.
    ///
    /// # Errors
    /// Returns an error if inference fails or produces a malformed vector.
    pub fn embed(&self, prefix: &str, text: &str) -> Result<[f32; DIMENSIONS]> {
        self.0.embed(prefix, text)
    }

    /// Encode a passage with the standard E5 passage prefix.
    ///
    /// # Errors
    /// Returns an error if inference fails or produces a malformed vector.
    pub fn embed_passage(&self, text: &str) -> Result<[f32; DIMENSIONS]> {
        self.0.embed(PASSAGE_PREFIX, text)
    }
}

/// Download (if requested) and verify the pinned local embedding model.
///
/// # Errors
/// Returns [`Unavailable`] if assets are missing, fail verification, or fail CPU inference.
pub async fn prepare_model(directory: PathBuf, download: bool) -> Result<(), Unavailable> {
    ensure_model(directory, download).await.map(drop)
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
            .map_err(|_| anyhow::anyhow!("expected one embedding vector"))?;
        let vector: [f32; DIMENSIONS] = embedding
            .try_into()
            .map_err(|_| anyhow::anyhow!("unexpected embedding vector width"))?;
        anyhow::ensure!(
            vector.iter().all(|value| value.is_finite()),
            "non-finite embedding vector"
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
    // global ONNX pool so an idle embedding model does not spin alongside chat.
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
        .embed(QUERY_PREFIX, "Recall model check")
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
