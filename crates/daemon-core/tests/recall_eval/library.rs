use std::time::Duration;

use anyhow::Result;
use futures::future::BoxFuture;
use metheus_daemon_core::recall::{Availability, Embedder, SearchMode, Unavailable};
use metheus_daemon_core::store::Store;
use metheus_daemon_core::store::knowledge::{
    BotLibrary, DocumentSource, EmbeddingProvider, KnowledgeIndex, NewDocument, ParseStatus,
    TEXT_PARSER_VERSION,
};
use metheus_protocol::library::LibraryFilter;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use uuid::Uuid;

pub(super) async fn check_shared_embedder(store: &Store, embedder: &Embedder) -> Result<()> {
    // A Bot deletion drops its waiting future. The blocking encoder call can
    // still be running, so the shared session must remain serialized.
    let (started, active) = oneshot::channel();
    let (release, resumed) = std::sync::mpsc::channel();
    tokio::select! {
        result = embedder.run_blocking(move |_| {
            started.send(()).unwrap();
            resumed.recv_timeout(Duration::from_secs(5))?;
            Ok(())
        }) => panic!("passage ended before cancellation: {result:?}"),
        ready = active => ready?,
    }
    let next = embedder.run_blocking(|_| Ok(()));
    tokio::pin!(next);
    let blocked = timeout(Duration::from_millis(100), &mut next)
        .await
        .is_err();
    release.send(())?;
    assert!(
        blocked,
        "cancelled passage released inference while still running"
    );
    next.await?;
    let configured = store.clone().with_library_embeddings(embedder.clone());
    // Hold the passage language constant for each contrast. E5 has a strong
    // same-language bias, even for unrelated topics in a mixed-language corpus.
    for (name, food, travel, recipe, shuttle) in [
        (
            "Chinese",
            "烤苹果派的食谱，包括面粉、黄油和肉桂。",
            "从酒店去机场的班车每小时发车一次。",
            "apple pie recipe",
            "airport shuttle",
        ),
        (
            "English",
            "Apple pie recipe with flour, butter and cinnamon.",
            "The airport shuttle departs from the hotel every hour.",
            "苹果派的食谱",
            "从酒店去机场的班车",
        ),
    ] {
        let index = configured.knowledge_index(store.create_bot(name.into()).await?.id);
        let food = document(&index, "A", food).await?;
        let travel = document(&index, "B", travel).await?;
        backfill(&configured, &index).await?;
        for (query, expected) in [(recipe, food), (shuttle, travel)] {
            let page = index.search_hits(query, 2).await?;
            assert_eq!(page.mode, SearchMode::Hybrid);
            assert_eq!(page.hits[0].document.id, expected, "{query}");
        }
    }
    // In a mixed corpus the title can supply the lexical evidence that
    // counterbalances same-language bias without re-embedding the body.
    let mixed = configured.knowledge_index(store.create_bot("Mixed".into()).await?.id);
    document(&mixed, "A", "烤苹果派的食谱，包括面粉、黄油和肉桂。").await?;
    let travel = document(
        &mixed,
        "B",
        "The airport shuttle departs from the hotel every hour.",
    )
    .await?;
    backfill(&configured, &mixed).await?;
    let query = "从酒店去机场的班车";
    let before = mixed.search_hits(query, 2).await?;
    assert!(before.hits.iter().any(|hit| hit.document.id == travel));
    mixed
        .update_metadata(travel, "酒店班车".into(), None, None)
        .await?;
    let titled = mixed.search_hits(query, 2).await?;
    assert_eq!(titled.mode, SearchMode::Hybrid);
    assert_eq!(titled.hits[0].document.id, travel);
    Ok(())
}

struct Fake {
    model: &'static str,
    width: usize,
    status: Availability,
    paused: Option<mpsc::UnboundedSender<oneshot::Sender<()>>>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            model: "a:2",
            width: 2,
            status: Availability::Ready,
            paused: None,
        }
    }
}

impl Fake {
    fn vector(&self, shipping: bool) -> Vec<f32> {
        // Switch axes so reading even a same-width vector from the old model
        // would reverse the ranking.
        let mut vector = vec![0.; self.width];
        vector[usize::from(shipping == (self.model == "b:2"))] = 1.;
        vector
    }
}

impl EmbeddingProvider for Fake {
    fn model_id(&self) -> &str {
        self.model
    }
    fn dimensions(&self) -> usize {
        self.width
    }
    fn max_tokens(&self) -> usize {
        512
    }
    fn availability(&self) -> Availability {
        self.status
    }
    fn embed_passage(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        Box::pin(async move {
            if let Some(sender) = &self.paused {
                let (resume, resumed) = oneshot::channel();
                sender.send(resume).unwrap();
                resumed.await?;
            }
            anyhow::ensure!(!text.contains("fault"), "inference error");
            Ok(self.vector(text.contains("运输")))
        })
    }
    fn embed_query(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        Box::pin(async move {
            assert_eq!(self.status, Availability::Ready);
            anyhow::ensure!(!text.contains("fault"), "inference error");
            Ok(self.vector(text.contains("shipping")))
        })
    }
}

async fn document(index: &BotLibrary, title: &str, body: &str) -> Result<Uuid> {
    let id = Uuid::new_v4();
    index
        .add(NewDocument {
            id,
            title: title.into(),
            kind: "file".into(),
            caption: None,
            source_uri: None,
            source: DocumentSource::WorkspaceLink {
                root_id: "root".into(),
                relative_path: format!("{id}.md"),
                authorized_at: 1,
            },
            parse_status: ParseStatus::Pending,
            parser_version: TEXT_PARSER_VERSION.into(),
        })
        .await?;
    index
        .parse_next_text(|_| async { Ok(body.as_bytes().to_vec()) })
        .await?;
    Ok(id)
}

async fn backfill(store: &Store, index: &BotLibrary) -> Result<()> {
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
            result = async {
                loop {
                    if index.search_hits("shipping", 1).await?.mode == SearchMode::Hybrid {
                        return Ok(());
                    }
                    tokio::task::yield_now().await;
                }
            } => result,
        }
    })
    .await?
}

#[tokio::test]
async fn unavailable_or_failing_queries_keep_body_hits_even_with_vectors_on_disk() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let bot = store.create_bot("Storage".into()).await?.id;
    let configured = store.clone().with_library_embeddings(Fake::default());
    let index = configured.knowledge_index(bot);
    let id = document(&index, "Manual", "inventory log").await?;
    backfill(&configured, &index).await?;
    for (status, query) in [
        (Availability::Loading, "inventory"),
        (
            Availability::Unavailable {
                reason: Unavailable::NotConfigured,
            },
            "log",
        ),
        (Availability::Ready, "inventory fault"),
    ] {
        let configured = store.clone().with_library_embeddings(Fake {
            status,
            ..Fake::default()
        });
        let page = configured
            .knowledge_index(bot)
            .search_hits(query, 1)
            .await?;
        assert_eq!(page.mode, SearchMode::LexicalOnly);
        assert!(page.note.is_some());
        assert_eq!(page.hits[0].chunk.as_ref().unwrap().document_id, id);
    }
    Ok(())
}

#[tokio::test]
async fn partial_batches_release_store_and_discard_superseded_vectors() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let (paused, mut passages) = mpsc::unbounded_channel();
    let store = Store::open(file.path())?.with_library_embeddings(Fake {
        paused: Some(paused),
        ..Fake::default()
    });
    let bot = store.create_bot("Storage".into()).await?.id;
    let index = store.knowledge_index(bot);
    let id = document(&index, "Manual", &"# Previous\n运输\n\n".repeat(5)).await?;
    let initial = index.document(id).await?.unwrap().0;
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
            result = async {
                for _ in 0..4 { passages.recv().await.unwrap().send(()).unwrap(); }
                let resume = passages.recv().await.unwrap();
                let page = index.search_hits("previous", 10).await?;
                assert_eq!(page.mode, SearchMode::LexicalOnly);
                assert!(page.library_revision > initial + 1, "first batch should have committed");
                assert_eq!(page.hits.len(), 5);
                assert_eq!(index.search("previous", 10).await?.documents.len(), 1);
                index.reindex(id, TEXT_PARSER_VERSION.into(), None).await?;
                index.parse_next_text(|_| async { Ok(b"replacement".to_vec()) }).await?;
                resume.send(()).unwrap();
                passages.recv().await.unwrap().send(()).unwrap();
                loop {
                    let page = index.search_hits("shipping", 10).await?;
                    if page.mode == SearchMode::Hybrid {
                        assert!(page.hits.is_empty(), "old vector attached to reused chunk ID");
                        break;
                    }
                }
                assert_eq!(index.search_chunks("replacement", 1).await?[0].text.trim(), "replacement");
                let pending = document(&index, "Queued", "new arrival").await?;
                let canceled = passages.recv().await.unwrap();
                assert!(index.remove(pending).await?.is_some());
                canceled.send(()).unwrap();
                document(&index, "Another", "survivor").await?;
                let _next = passages.recv().await.unwrap();
                assert!(index.document(pending).await?.is_none());
                assert!(index.search_hits("arrival", 1).await?.hits.is_empty());
                Ok(())
            } => result,
        }
    }).await?
}

#[tokio::test]
async fn failed_passage_does_not_block_other_documents() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?.with_library_embeddings(Fake::default());
    let index = store.knowledge_index(store.create_bot("Storage".into()).await?.id);
    let failed = document(&index, "Bad", "fault").await?;
    document(&index, "Also bad", "fault").await?;
    let healthy = document(&index, "Good", "supplies").await?;
    timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
            result = async {
                while index.document(healthy).await?.unwrap().1.embed_status != "ready" {
                    tokio::task::yield_now().await;
                }
                assert_eq!(index.document(failed).await?.unwrap().1.embed_status, "failed");
                assert_eq!(index.search_hits("supplies", 1).await?.mode, SearchMode::LexicalOnly);
                Ok(())
            } => result,
        }
    })
    .await?
}

#[tokio::test]
async fn bilingual_library_ranks_shared_evidence_and_requires_complete_model_coverage() -> Result<()>
{
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let bot = store.create_bot("Logistics".into()).await?.id;
    let index = store.knowledge_index(bot);
    let unrelated = document(&index, "Records", "shipping shipping shipping").await?;
    let target = document(&index, "Shipping schedule", "运输时间表").await?;
    let other = store.knowledge_index(store.create_bot("Other".into()).await?.id);
    document(&other, "Shipping schedule", "运输 shipping").await?;
    for (model, width) in [("a:2", 2), ("b:2", 2), ("b:2", 3)] {
        let configured = store.clone().with_library_embeddings(Fake {
            model,
            width,
            ..Fake::default()
        });
        let index = configured.knowledge_index(bot);
        let lexical = index.search_hits("shipping", 10).await?;
        assert_eq!(lexical.mode, SearchMode::LexicalOnly);
        assert!(lexical.note.is_some());
        assert_eq!(lexical.hits.len(), 2);
        assert_eq!(lexical.hits[0].document.id, unrelated);
        assert!(lexical.hits[1].chunk.is_none());
        backfill(&configured, &index).await?;
        let hybrid = index.search_hits("shipping", 10).await?;
        assert_eq!(hybrid.mode, SearchMode::Hybrid);
        assert!(hybrid.note.is_none());
        assert_eq!(hybrid.model_id.as_deref(), Some(model));
        assert_eq!(hybrid.hits.len(), 2);
        assert_eq!(hybrid.hits[0].document.id, target);
        assert!(hybrid.hits[0].chunk.as_ref().unwrap().text.contains("运输"));
        let evidence = Default::default();
        let output = index
            .search_evidence("shipping", LibraryFilter::Files, &evidence)
            .await?;
        assert_eq!(output["mode"], "hybrid");
        assert!(output["note"].is_null());
        assert_eq!(output["hits"][0]["document_id"], target.to_string());
        assert!(output["hits"][0]["citation"].is_string());
        assert_eq!(index.search("shipping", 1).await?.documents[0].id, target);
        let second = index
            .search_page("shipping", LibraryFilter::Files, 1, 1)
            .await?;
        assert_eq!(second.library_revision, hybrid.library_revision);
        assert_eq!(second.documents[0].id, unrelated);
        assert!(
            index
                .search_page("shipping", LibraryFilter::Media, 1, 0)
                .await?
                .documents
                .is_empty()
        );
        assert_eq!(
            index.search_chunks("shipping", 1).await?[0].document_id,
            target
        );
        assert_eq!(
            index.search_chunks("freight", 1).await?[0].document_id,
            unrelated
        );
    }
    Ok(())
}
