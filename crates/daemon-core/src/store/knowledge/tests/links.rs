use std::fs;

use metheus_private_fs::open_absolute_dir;

use super::*;
use crate::approvals::Authorization;

#[tokio::test]
async fn workspace_link_edits_replace_the_index_once_and_disconnect_on_move() -> Result<()> {
    let (dir, _home, owner) = private_library().await?;
    let root = dir.path().canonicalize()?.join("linked");
    fs::create_dir(&root)?;
    let file = root.join("plan.md");
    fs::write(&file, "Peppermint inventory")?;
    owner
        .store
        .recover_workspace_links(Some(root.clone()))
        .await?;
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
    let (id, _) = owner
        .link_workspace(
            open_absolute_dir(&root)?,
            "plan.md".into(),
            Authorization::Once(0),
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
    Ok(())
}
