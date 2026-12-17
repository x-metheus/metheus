use anyhow::Result;
use metheus_daemon_core::store::knowledge::{
    DocumentSource, JobProgress, KnowledgeIndex, NewDocument, ParseStatus, Stage,
    TEXT_PARSER_VERSION,
};
use metheus_daemon_core::store::{Store, schema, vault::KeySource};
use tokio::time::timeout;
use uuid::Uuid;

use super::{DEADLINE, Daemon, Provider, bot_id, daemon_home, http_client};

#[tokio::test]
async fn restart_requeues_interrupted_library_work_once_and_preserves_pending_items() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let bot = Uuid::parse_str(bot_id(&daemon.create(&http_client()).await))?;
    daemon.stop().await;
    let open = || -> Result<_> {
        let store = Store::recover_on_startup(
            schema::open(&db)?,
            schema::open_knowledge(&daemon_home(&db).join("knowledge.db"))?,
            KeySource::Fixture,
        )?;
        Ok(store.knowledge_index(bot))
    };
    {
        let index = open()?;
        for title in ["Interrupted", "Waiting", "Removed"] {
            let id = Uuid::new_v4();
            index
                .add(NewDocument {
                    id,
                    title: title.into(),
                    kind: "file".into(),
                    caption: None,
                    source_uri: None,
                    source: DocumentSource::WorkspaceLink {
                        root_id: "test-root".into(),
                        relative_path: format!("notes/{title}.md"),
                        authorized_at: 101,
                    },
                    parse_status: ParseStatus::Pending,
                    parser_version: TEXT_PARSER_VERSION.into(),
                })
                .await?;
            if title == "Removed" {
                index.remove(id).await?;
            }
        }
        let (started, paused) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            index
                .run_next(Stage::Parse, TEXT_PARSER_VERSION, |doc| async move {
                    started.send(doc.title).unwrap();
                    std::future::pending().await
                })
                .await
        });
        assert_eq!(timeout(DEADLINE, paused).await??, "Interrupted");
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
    }
    for _ in 0..2 {
        Daemon::start(&db, &provider).await.stop().await;
    }
    let index = open()?;
    let page = index.search("md", 10).await?;
    assert!(index.search("notes", 10).await?.documents.is_empty());
    assert_eq!(page.library_revision, 6);
    assert_eq!(page.documents.len(), 2);
    assert!(
        page.documents
            .iter()
            .all(|doc| doc.parse_status == ParseStatus::Pending)
    );
    for (title, revision) in [("Interrupted", 8), ("Waiting", 10)] {
        let result = index
            .parse_next_text(|doc| async move {
                assert_eq!(doc.title, title);
                Ok(format!("# Dispatch\n\nManifest for {title}").into_bytes())
            })
            .await?;
        assert_eq!(result, JobProgress::Published(revision));
    }
    let hits = index.search_chunks("manifest", 10).await?;
    assert_eq!(hits.len(), 2);
    assert!(
        hits.iter()
            .all(|hit| hit.section_path.as_deref() == Some("Dispatch"))
    );
    assert_eq!(
        index.parse_next_text(|_| async { unreachable!() }).await?,
        JobProgress::Idle
    );
    Ok(())
}
