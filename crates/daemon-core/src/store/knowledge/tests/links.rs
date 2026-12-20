use std::fs;

use metheus_private_fs::open_absolute_dir;

use super::*;
use crate::approvals::Authorization;

#[tokio::test]
async fn linked_visuals_preview_and_recognize_live_bytes_without_private_assets() -> Result<()> {
    let (dir, _home, mut owner) = private_library().await?;
    let root = dir.path().canonicalize()?.join("linked");
    fs::create_dir(&root)?;
    fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/ledger.pdf"),
        root.join("ledger.pdf"),
    )?;
    let png = ocr::screenshot()?;
    fs::write(root.join("bill.png"), &png)?;
    owner.store.library_ocr = Some(std::sync::Arc::new(|bytes| {
        assert_eq!(image::guess_format(bytes)?, image::ImageFormat::Png);
        Ok("LinkedMariner".into())
    }));
    owner
        .store
        .bind_library_workspace(Some(root.clone()))
        .await?;
    owner.store.recover_library_jobs().await?;
    for name in ["ledger.pdf", "bill.png"] {
        let (id, _) = owner
            .link_workspace(
                open_absolute_dir(&root)?,
                name.into(),
                Authorization::WorkspaceLink(0),
            )
            .await?;
        let doc = ocr::wait_for_ocr(&owner, id, "ready").await?;
        assert!(doc.asset_id.is_none());
        assert!(!doc.supports_transcription());
        assert!(
            owner
                .search_chunks("LinkedMariner", 8)
                .await?
                .iter()
                .any(|hit| hit.document_id == id)
        );
        let version = doc.document_revision;
        if name.ends_with("pdf") {
            assert!(owner.render_pdf_page(id, version, 1).await?.is_some());
            assert!(owner.render_pdf_page(id, version + 1, 1).await?.is_none());
        } else {
            assert_eq!(owner.linked_image(id, version).await?.unwrap().1, png);
        }
        owner.revoke_workspace_link(id).await?.unwrap();
        assert!(owner.render_pdf_page(id, version, 1).await?.is_none());
        assert!(owner.linked_image(id, version).await?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn workspace_link_edits_replace_the_index_once_and_disconnect_on_move() -> Result<()> {
    let (dir, _home, owner) = private_library().await?;
    let root = dir.path().canonicalize()?.join("linked");
    fs::create_dir(&root)?;
    let file = root.join("plan.md");
    fs::write(&file, "Peppermint inventory")?;
    owner
        .store
        .bind_library_workspace(Some(root.clone()))
        .await?;
    owner.store.recover_library_jobs().await?;
    assert!(
        owner
            .link_workspace(
                open_absolute_dir(&root)?,
                "plan.md".into(),
                Authorization::Automatic(0)
            )
            .await
            .is_err()
    );
    assert!(
        owner
            .link_workspace(
                open_absolute_dir(&root)?,
                "plan.md".into(),
                Authorization::Once(0)
            )
            .await
            .is_err()
    );
    let (id, _) = owner
        .link_workspace(
            open_absolute_dir(&root)?,
            "plan.md".into(),
            Authorization::WorkspaceLink(0),
        )
        .await?;
    let first = wait_for_parse(&owner, id).await?;
    assert_eq!(owner.search_chunks("Peppermint", 5).await?.len(), 1);
    fs::write(&file, "Tangerine inventory")?;
    assert!(owner.search_chunks("Peppermint", 5).await?.is_empty());
    let edited = wait_for_parse(&owner, id).await?;
    assert_eq!(edited.document_revision, first.document_revision + 1);
    assert_ne!(first.content_hash, edited.content_hash);
    assert_eq!(owner.search_chunks("Tangerine", 5).await?.len(), 1);
    fs::rename(&file, root.join("moved.md"))?;
    assert!(
        owner
            .read_chunks(id, None, ReadTarget::Start)
            .await?
            .is_none()
    );
    fs::write(&file, "Unapproved replacement")?;
    assert!(owner.search_chunks("Tangerine", 5).await?.is_empty());
    let (_, doc) = owner.document(id).await?.unwrap();
    assert_eq!(doc.source_status, "disconnected");
    assert!(doc.content_hash.is_none());
    let (reconnected, _) = owner
        .link_workspace(
            open_absolute_dir(&root)?,
            "plan.md".into(),
            Authorization::WorkspaceLink(0),
        )
        .await?;
    assert_eq!(reconnected, id);
    let live = wait_for_parse(&owner, id).await?;
    assert!(live.document_revision > doc.document_revision);
    assert_eq!(owner.search_chunks("replacement", 5).await?.len(), 1);
    let result = owner
        .run_next(Stage::Embed, TEXT_PARSER_VERSION, |_| async {
            fs::remove_file(&file)?;
            Ok(IndexResult::Ready)
        })
        .await?;
    assert_eq!(result, JobProgress::Discarded);
    assert_eq!(
        owner.document(id).await?.unwrap().1.source_status,
        "disconnected"
    );
    Ok(())
}

#[tokio::test]
async fn workspace_link_disconnects_when_the_file_identity_is_replaced() -> Result<()> {
    let (dir, _home, owner) = private_library().await?;
    let root = dir.path().canonicalize()?.join("linked");
    fs::create_dir(&root)?;
    let file = root.join("draft.txt");
    fs::write(&file, "Original")?;
    owner
        .store
        .bind_library_workspace(Some(root.clone()))
        .await?;
    let (id, _) = owner
        .link_workspace(
            open_absolute_dir(&root)?,
            "draft.txt".into(),
            Authorization::WorkspaceLink(0),
        )
        .await?;
    let moved = root.join("old.txt");
    fs::rename(&file, moved)?;
    fs::write(&file, "Replacement")?;

    assert!(owner.preview_text(id, 1, None).await?.is_none());
    assert_eq!(
        owner.document(id).await?.unwrap().1.source_status,
        "disconnected"
    );
    Ok(())
}

#[tokio::test]
async fn workspace_link_does_not_follow_the_root_to_a_new_configured_path() -> Result<()> {
    let (dir, _home, owner) = private_library().await?;
    let root = dir.path().canonicalize()?.join("original");
    fs::create_dir(&root)?;
    fs::write(root.join("draft.txt"), "Original")?;
    owner
        .store
        .bind_library_workspace(Some(root.clone()))
        .await?;
    let (id, _) = owner
        .link_workspace(
            open_absolute_dir(&root)?,
            "draft.txt".into(),
            Authorization::WorkspaceLink(0),
        )
        .await?;
    let renamed = root.with_file_name("changed");
    fs::rename(root, &renamed)?;
    owner.store.bind_library_workspace(Some(renamed)).await?;
    assert!(
        owner
            .reindex(id, TEXT_PARSER_VERSION.into(), None)
            .await?
            .is_none()
    );
    assert_eq!(
        owner.document(id).await?.unwrap().1.source_status,
        "disconnected"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_links_reject_file_parent_and_root_replacement_before_preview() -> Result<()> {
    use std::os::unix::fs::symlink;
    for component in ["file", "parent", "root", "new_root"] {
        let (dir, _home, owner) = private_library().await?;
        let root = dir.path().canonicalize()?.join("linked");
        let parent = root.join("reports");
        fs::create_dir_all(&parent)?;
        let file = parent.join("data.txt");
        fs::write(&file, "Confidential inventory")?;
        owner
            .store
            .bind_library_workspace(Some(root.clone()))
            .await?;
        owner.store.recover_library_jobs().await?;
        let (id, _) = owner
            .link_workspace(
                open_absolute_dir(&root)?,
                "reports/data.txt".into(),
                Authorization::WorkspaceLink(0),
            )
            .await?;
        let doc = wait_for_parse(&owner, id).await?;
        let target = match component {
            "file" => &file,
            "parent" => &parent,
            _ => &root,
        };
        let moved = dir.path().join("former");
        fs::rename(target, &moved)?;
        if component == "new_root" {
            fs::create_dir_all(&parent)?;
            fs::write(&file, "Confidential inventory")?;
        } else {
            symlink(&moved, target)?;
        }
        assert!(
            owner
                .preview_text(id, doc.document_revision, None)
                .await?
                .is_none(),
            "{component}"
        );
        assert!(owner.search_chunks("Confidential", 5).await?.is_empty());
        assert_eq!(
            owner.document(id).await?.unwrap().1.source_status,
            "disconnected"
        );
        if matches!(component, "file" | "parent") {
            assert!(
                owner
                    .link_workspace(
                        open_absolute_dir(&root)?,
                        "reports/data.txt".into(),
                        Authorization::WorkspaceLink(0)
                    )
                    .await
                    .is_err()
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn changed_links_drop_old_fts_and_vectors_before_hybrid_backfill() -> Result<()> {
    let (dir, _home, mut owner) = private_library().await?;
    let root = dir.path().canonicalize()?.join("linked");
    fs::create_dir(&root)?;
    let file = root.join("orders.txt");
    fs::write(&file, "Juniper stock")?;
    owner.store = owner
        .store
        .with_library_embeddings(ocr::LocalVectors("linked"));
    owner
        .store
        .bind_library_workspace(Some(root.clone()))
        .await?;
    owner.store.recover_library_jobs().await?;
    let (id, _) = owner
        .link_workspace(
            open_absolute_dir(&root)?,
            "orders.txt".into(),
            Authorization::WorkspaceLink(0),
        )
        .await?;
    let hybrid = async || -> Result<Document> {
        tokio::select! {
            result = owner.store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
            result = ocr::wait_for_hybrid(&owner, id) => result,
        }
    };
    wait_for_parse(&owner, id).await?;
    let first = hybrid().await?;
    fs::write(&file, "Basil stock")?;
    assert!(
        owner
            .preview_text(id, first.document_revision, None)
            .await?
            .is_none()
    );
    wait_for_parse(&owner, id).await?;
    let page = owner.search_hits("Juniper", 5).await?;
    assert_eq!(page.mode, SearchMode::LexicalOnly);
    assert!(page.hits.is_empty());
    let latest = hybrid().await?;
    assert_eq!(latest.document_revision, first.document_revision + 1);
    assert!(
        owner
            .preview_text(id, latest.document_revision, None)
            .await?
            .unwrap()
            .contains("Basil")
    );
    owner.revoke_workspace_link(id).await?.unwrap();
    assert!(owner.search_hits("Basil", 5).await?.hits.is_empty());
    owner
        .store
        .with_library(owner.bot, |db, _, _| {
            for table in ["document_chunks", "document_chunks_fts", "chunk_embeddings"] {
                assert_eq!(
                    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                        .get::<_, i64>(0))?,
                    0,
                    "{table}"
                );
            }
            Ok(())
        })
        .await?;
    owner.remove(id).await?.unwrap();
    assert_eq!(fs::read_to_string(&file)?, "Basil stock");
    Ok(())
}
