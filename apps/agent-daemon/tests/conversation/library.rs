use anyhow::Result;
use metheus_daemon_core::approvals::Authorization;
use metheus_daemon_core::store::knowledge::{
    KnowledgeIndex, ParseStatus, Stage, TEXT_PARSER_VERSION,
};
use metheus_daemon_core::store::{Store, schema, vault::KeySource};
use metheus_daemon_instance::DaemonHome;
use tokio::time::timeout;
use uuid::Uuid;

use super::{
    DEADLINE, Daemon, Provider, attachments, bot_id, daemon_home, host_tools, http_client,
};

#[tokio::test]
async fn restart_requeues_interrupted_library_work_once_and_preserves_pending_items() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    super::provision_settings(&db);
    std::fs::write(
        daemon_home(&db).join("config.toml"),
        format!("listen_port = 0\n{}", super::VAULT_FIXTURE_CONFIG),
    )?;
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Library").await;
    let bot = Uuid::parse_str(bot_id(&daemon.create(&client).await))?;
    daemon.stop().await;
    let root = daemon_home(&db).join("workspace").canonicalize()?;
    let open = async || -> Result<_> {
        let store = Store::recover_on_startup(
            schema::open(&db)?,
            schema::open_knowledge(&daemon_home(&db).join("knowledge.db"))?,
            KeySource::Fixture,
        )?;
        store.bind_library_workspace(Some(root.clone())).await?;
        Ok(store.knowledge_index(bot))
    };
    let mut live = Vec::new();
    {
        let home = DaemonHome::at(daemon_home(&db))?.lock()?;
        let index = open().await?;
        std::fs::create_dir(root.join("notes"))?;
        for title in ["Interrupted", "Waiting", "Removed"] {
            let path = format!("notes/{title}.md");
            std::fs::write(
                root.join(&path),
                format!("# Dispatch\n\nManifest for {title}"),
            )?;
            let (id, _) = index
                .link_workspace(
                    home.directory().open_dir("workspace")?,
                    path,
                    Authorization::WorkspaceLink(0),
                )
                .await?;
            if title == "Removed" {
                index.remove(id).await?;
            } else {
                live.push(id);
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
        assert_eq!(timeout(DEADLINE, paused).await??, "Interrupted.md");
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
    }
    for _ in 0..2 {
        let daemon = Daemon::start(&db, &provider).await;
        let url = format!("{}/bots/{bot}", daemon.url);
        for &id in &live {
            let item = attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
            assert_eq!(item["item"]["document_revision"], 1);
        }
        daemon.stop().await;
    }
    let index = open().await?;
    let page = index.search("md", 10).await?;
    assert!(index.search("notes", 10).await?.documents.is_empty());
    // Three adds, one removal, one interrupted claim, one recovery and two claim/commit pairs.
    assert_eq!(page.library_revision, 10);
    assert_eq!(page.documents.len(), 2);
    assert!(
        page.documents
            .iter()
            .all(|doc| doc.parse_status == ParseStatus::Ready)
    );
    let hits = index.search_chunks("manifest", 10).await?;
    assert_eq!(hits.len(), 2);
    assert!(
        hits.iter()
            .all(|hit| hit.section_path.as_deref() == Some("Dispatch"))
    );
    assert!(root.join("notes/Removed.md").is_file());
    drop(index);
    // Recovery must fail closed even before a host Workspace has been bound.
    let unbound = Store::recover_on_startup(
        schema::open(&db)?,
        schema::open_knowledge(&daemon_home(&db).join("knowledge.db"))?,
        KeySource::Fixture,
    )?
    .knowledge_index(bot);
    assert!(unbound.search_chunks("manifest", 10).await?.is_empty());
    assert_eq!(
        unbound.document(live[0]).await?.unwrap().1.source_status,
        "disconnected"
    );
    Ok(())
}
