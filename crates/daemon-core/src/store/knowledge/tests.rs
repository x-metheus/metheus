use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::timeout;

use super::*;

const DEADLINE: Duration = Duration::from_secs(5);

#[tokio::test]
async fn all_bots_share_worker_capacity_and_stages_advance_independently() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let owner = store.knowledge_index(store.create_bot("Owner".into()).await?.id);
    let other = store.knowledge_index(store.create_bot("Other".into()).await?.id);
    upload(&other, ParseStatus::NeedsOcr).await?;
    let mut workers = vec![];
    for _ in 0..2 {
        upload(&owner, ParseStatus::Pending).await?;
        let index = owner.clone();
        let (started, paused) = oneshot::channel();
        let (resume, resumed) = oneshot::channel();
        let worker = tokio::spawn(async move {
            index
                .run_next(Stage::Parse, "pdf-v1", |_| async move {
                    started.send(()).unwrap();
                    resumed.await?;
                    Ok(IndexResult::UnsupportedPending)
                })
                .await
        });
        timeout(DEADLINE, paused).await??;
        workers.push((resume, worker));
    }
    let mut ocr =
        std::pin::pin!(other.run_next(Stage::Ocr, "pdf-v1", |_| async { Ok(IndexResult::Ready) }));
    assert!(timeout(Duration::from_millis(200), &mut ocr).await.is_err());
    for (resume, worker) in workers {
        resume.send(()).unwrap();
        assert!(matches!(worker.await??, JobProgress::Published(_)));
    }
    assert_eq!(timeout(DEADLINE, ocr).await??, JobProgress::Published(3));
    assert_eq!(
        other
            .run_next(Stage::Embed, "pdf-v2", |_| async { unreachable!() })
            .await?,
        JobProgress::Idle
    );
    assert_eq!(
        other
            .run_next(Stage::Embed, "pdf-v1", |_| async {
                Ok(IndexResult::Failed)
            })
            .await?,
        JobProgress::Published(5)
    );
    let doc = other.search("inventory", 1).await?.documents.remove(0);
    assert_eq!(doc.parse_status, ParseStatus::Ready);
    assert_eq!(doc.ocr_status, "ready");
    assert_eq!(doc.embed_status, "failed");
    assert_eq!(doc.document_revision, 1);
    Ok(())
}

#[tokio::test]
async fn parser_version_change_alone_invalidates_the_prepared_write() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let owner = store.knowledge_index(store.create_bot("Owner".into()).await?.id);
    let id = upload(&owner, ParseStatus::Pending).await?;
    let result = owner
        .run_next(Stage::Parse, "pdf-v1", |_| async {
            // Simulate a parser upgrade independent of the content revision.
            store
                .with_library(owner.bot, move |db, _, _| {
                    db.execute(
                        "UPDATE documents SET parser_version = 'pdf-v2' WHERE document_id = ?1",
                        [id.as_bytes()],
                    )?;
                    Ok(())
                })
                .await?;
            Ok(IndexResult::Prepared(PreparedIndex(Box::new(|_, _| {
                panic!("stale payload reached storage")
            }))))
        })
        .await?;
    assert_eq!(result, JobProgress::Discarded);
    assert_eq!(owner.search("inventory", 1).await?.library_revision, 2);
    owner.reindex(id, "pdf-v2".into(), None).await?;
    let result = owner
        .run_next(Stage::Parse, "pdf-v2", |_| async {
            Ok(IndexResult::Prepared(PreparedIndex(Box::new(
                move |tx, claimed| {
                    assert_eq!(claimed, id);
                    tx.execute(
                        "UPDATE documents SET chunker_version = 'v1' WHERE document_id = ?1",
                        [claimed.as_bytes()],
                    )?;
                    Ok(())
                },
            ))))
        })
        .await?;
    assert_eq!(result, JobProgress::Published(5));
    let (revision, document) = owner.document(id).await?.unwrap();
    assert_eq!(revision, 5);
    assert_eq!(document.chunker_version.as_deref(), Some("v1"));
    assert_eq!(document.parse_status, ParseStatus::Ready);
    Ok(())
}

#[tokio::test]
async fn paused_indexing_releases_store_and_late_results_cannot_publish() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let owner = store.knowledge_index(store.create_bot("Owner".into()).await?.id);
    let id = upload(&owner, ParseStatus::Pending).await?;
    for action in ["reindex", "remove", "delete_bot"] {
        let index = owner.clone();
        let (started, paused) = oneshot::channel();
        let (resume, resumed) = oneshot::channel();
        let worker = tokio::spawn(async move {
            index
                .run_next(Stage::Parse, "pdf-v1", |document| async move {
                    started.send(document.id).unwrap();
                    let _ = resumed.await;
                    Ok(IndexResult::Ready)
                })
                .await
        });
        let claimed = timeout(DEADLINE, paused).await??;
        let page = timeout(DEADLINE, owner.search("inventory", 1)).await??;
        assert_eq!(page.documents[0].parse_status, ParseStatus::Running);
        timeout(
            DEADLINE,
            store.commit_reply(
                owner.bot,
                Uuid::new_v4(),
                "Still responsive".into(),
                None,
                Default::default(),
            ),
        )
        .await??;
        if action == "delete_bot" {
            assert!(store.delete_bot(owner.bot).await?);
            assert_eq!(timeout(DEADLINE, worker).await???, JobProgress::Discarded);
            assert!(owner.search("inventory", 1).await.is_err());
            continue;
        }
        assert_eq!(claimed, id);
        let published = if action == "reindex" {
            owner.reindex(id, "pdf-v1".into(), Some(vec![1])).await?
        } else {
            owner.remove(id).await?
        };
        resume.send(()).unwrap();
        assert_eq!(worker.await??, JobProgress::Discarded);
        let current = owner.search("inventory", 1).await?;
        assert_eq!(Some(current.library_revision), published);
        if action == "reindex" {
            assert_eq!(current.documents[0].document_revision, 2);
            assert_eq!(current.documents[0].content_hash, Some(vec![1]));
            assert_eq!(current.documents[0].parse_status, ParseStatus::Pending);
        } else {
            assert!(current.documents.is_empty());
            upload(&owner, ParseStatus::Pending).await?;
        }
    }
    Ok(())
}

async fn upload(index: &BotLibrary, status: ParseStatus) -> Result<Uuid> {
    let bot = index.bot;
    let asset = Uuid::new_v4();
    index.store.with_library(bot, move |db, _, _| {
        db.execute(
            "INSERT INTO library_assets(asset_id, bot_id, filename, media_type, byte_size, content_hash, created_at)
             VALUES (?1, ?2, '清单LP-832-A明细.pdf', 'application/pdf', 42, X'ff', 1000)",
            params![asset.as_bytes(), bot.as_bytes()],
        )?;
        Ok(())
    }).await?;
    let id = Uuid::new_v4();
    index
        .add(NewDocument {
            id,
            title: "蓝鲸迁徙".into(),
            kind: "file".into(),
            caption: Some("quarterly inventory".into()),
            source_uri: Some("https://example.org/dispatch".into()),
            source: DocumentSource::Asset {
                id: asset,
                origin: AssetOrigin::LibraryUpload,
            },
            parse_status: status,
            parser_version: "pdf-v1".into(),
        })
        .await?;
    Ok(id)
}

#[tokio::test]
async fn metadata_replacement_reindex_and_tombstone_publish_once_or_roll_back() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let owner = store.knowledge_index(store.create_bot("Owner".into()).await?.id);
    let other = store.knowledge_index(store.create_bot("Other".into()).await?.id);
    let id = upload(&owner, ParseStatus::Failed).await?;
    assert!(other.document(id).await?.is_none());
    let (revision, metadata) = owner.document(id).await?.unwrap();
    assert_eq!(revision, 1);
    assert_eq!(metadata.filename.as_deref(), Some("清单LP-832-A明细.pdf"));
    assert_eq!(metadata.media_type.as_deref(), Some("application/pdf"));
    assert_eq!(metadata.byte_size, Some(42));
    assert_eq!(metadata.storage_mode, "private_asset");
    assert_eq!(metadata.origin, "library_upload");
    assert_eq!(metadata.content_hash, Some(vec![0xff]));
    assert_eq!(owner.search("", 10).await?.documents[0].id, id);
    assert!(owner.search("!!!", 10).await?.documents.is_empty());
    assert_eq!(other.remove(id).await?, None);
    assert_eq!(other.search("", 10).await?.library_revision, 0);
    let replace = || owner.update_metadata(id, "成本分析".into(), Some("revised".into()), None);
    store
        .with_library(owner.bot, |db, _, _| {
            db.execute_batch(
                "CREATE TRIGGER interrupt BEFORE UPDATE ON library_revisions
                            BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
            )?;
            Ok(())
        })
        .await?;
    assert!(replace().await.is_err());
    let unchanged = owner.search("迁徙", 1).await?;
    assert_eq!(unchanged.library_revision, 1);
    assert_eq!(unchanged.documents[0].parse_status, ParseStatus::Failed);
    assert!(owner.search("成本", 1).await?.documents.is_empty());
    store
        .with_library(owner.bot, |db, _, _| {
            Ok(db.execute_batch("DROP TRIGGER interrupt")?)
        })
        .await?;
    assert_eq!(replace().await?, Some(2));
    assert!(
        owner
            .search("迁徙 inventory dispatch", 10)
            .await?
            .documents
            .is_empty()
    );
    assert_eq!(
        owner.search("成本", 1).await?.documents[0].document_revision,
        1
    );
    assert_eq!(owner.reindex(id, "pdf-v2".into(), None).await?, Some(3));
    let doc = owner.search("revised", 1).await?.documents.remove(0);
    assert_eq!(doc.document_revision, 2);
    assert_eq!(doc.parse_status, ParseStatus::Pending);
    assert_eq!(doc.parser_version.as_deref(), Some("pdf-v2"));
    assert_eq!(owner.remove(id).await?, Some(4));
    assert!(owner.document(id).await?.is_none());
    assert!(owner.search("", 10).await?.documents.is_empty());
    assert_eq!(owner.remove(id).await?, None);
    assert_eq!(replace().await?, None);
    assert_eq!(owner.reindex(id, "pdf-v3".into(), None).await?, None);
    let removed = owner.search("成本", 10).await?;
    assert!(removed.documents.is_empty());
    assert_eq!(removed.library_revision, 4);
    Ok(())
}

#[tokio::test]
async fn metadata_matches_cjk_adjacent_codes_before_extraction_only_in_owning_library() -> Result<()>
{
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let owner = store.knowledge_index(store.create_bot("Owner".into()).await?.id);
    let other = store.knowledge_index(store.create_bot("Other".into()).await?.id);
    for status in [
        ParseStatus::Pending,
        ParseStatus::NeedsOcr,
        ParseStatus::UnsupportedPending,
        ParseStatus::Failed,
    ] {
        upload(&owner, status).await?;
    }
    for query in ["迁徙", "订单LP-832-A的进度", "inventory", "dispatch"] {
        let page = owner.search(query, 10).await?;
        assert_eq!(page.library_revision, 4);
        assert_eq!(page.documents.len(), 4, "{query}");
        assert!(other.search(query, 10).await?.documents.is_empty());
    }
    assert!(owner.search("unrelated", 10).await?.documents.is_empty());
    Ok(())
}
