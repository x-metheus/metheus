use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::timeout;

use super::*;

mod docx;
mod links;
mod ocr;
mod pptx;
mod spreadsheet;
mod transcription;

const DEADLINE: Duration = Duration::from_secs(5);

fn replace_xml(bytes: &[u8], part: &str, from: &str, to: &str) -> Result<Vec<u8>> {
    use std::io::{Cursor, Read, Write};
    use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    let mut changed = false;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.name()? == part {
            let mut xml = String::new();
            entry.read_to_string(&mut xml)?;
            assert!(xml.contains(from));
            out.start_file(part, SimpleFileOptions::default())?;
            out.write_all(xml.replacen(from, to, 1).as_bytes())?;
            changed = true;
        } else {
            out.raw_copy_file(entry)?;
        }
    }
    assert!(changed);
    Ok(out.finish()?.into_inner())
}

async fn private_library() -> Result<(
    tempfile::TempDir,
    metheus_daemon_instance::LockedDaemonHome,
    BotLibrary,
)> {
    let dir = tempfile::tempdir()?;
    let mut home = metheus_daemon_instance::DaemonHome::at(dir.path())?.lock()?;
    let store = open_private_store(&mut home).await?;
    let owner = store.knowledge_index(store.create_bot("Owner".into()).await?.id);
    Ok((dir, home, owner))
}

async fn open_private_store(home: &mut metheus_daemon_instance::LockedDaemonHome) -> Result<Store> {
    use crate::store::{schema, vault};
    let instance = crate::instance::Instance::initialize(home)?;
    let mut store = Store::recover_on_startup(
        schema::open(&instance.database)?,
        schema::open_knowledge(&instance.knowledge_database)?,
        vault::KeySource::Fixture,
    )?;
    // Keep parser fixtures deterministic even on OCR-capable hosts.
    store.library_ocr = None;
    store.recover_library_deletions(home).await?;
    Ok(store)
}

#[tokio::test]
async fn library_calendar_uses_the_saved_zone_on_each_side_of_daylight_saving() -> Result<()> {
    use crate::store::{MemoryWrite, UserMessageSource};
    let (_dir, _home, owner) = private_library().await?;
    let bot = owner.bot;
    owner.store.with_connection(move |db| {
        db.execute("INSERT INTO messages(id,bot_id,role,text,created_at) VALUES(1,?1,0,'My time zone is America/New_York.',100)", [bot.as_bytes()])?;
        Ok(())
    }).await?;
    let zone = serde_json::from_value(serde_json::json!({
        "key": "profile.time_zone", "value": "America/New_York", "evidence": "My time zone is America/New_York."
    }))?;
    assert!(matches!(
        owner
            .store
            .remember(UserMessageSource { bot, message_id: 1 }, zone)
            .await?,
        MemoryWrite::Applied
    ));
    let local = owner.store.library_local_time();
    let millis = |iso| {
        chrono::DateTime::parse_from_rfc3339(iso)
            .unwrap()
            .timestamp_millis()
    };
    assert_eq!(
        local(millis("2026-03-08T04:59:00Z"))?,
        "2026-03-07T23:59:00-05:00"
    );
    assert_eq!(
        local(millis("2026-03-09T04:01:00Z"))?,
        "2026-03-09T00:01:00-04:00"
    );
    Ok(())
}

fn stage(name: &str) -> assets::Upload {
    assets::Upload {
        filename: name.into(),
        target: metheus_protocol::library::UploadTarget::Chat,
        key: Uuid::new_v4(),
        media_type: None,
    }
}

async fn upload_pdf(owner: &BotLibrary, name: &str) -> Result<Document> {
    let bytes = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pdf")
            .join(name),
    )?;
    upload_and_parse(owner, name, bytes).await
}

pub(in crate::store) async fn upload_and_parse(
    owner: &BotLibrary,
    name: &str,
    bytes: Vec<u8>,
) -> Result<Document> {
    let mut upload = stage(name);
    upload.target = metheus_protocol::library::UploadTarget::Library;
    let receipt = owner
        .upload(upload, futures::stream::iter([Ok::<_, ()>(bytes)]))
        .await?;
    wait_for_parse(owner, receipt.document_id.unwrap()).await
}

pub(in crate::store) async fn wait_for_parse(owner: &BotLibrary, id: Uuid) -> Result<Document> {
    wait_for_document(owner, id, |doc| {
        !matches!(
            doc.parse_status,
            ParseStatus::Pending | ParseStatus::Running
        )
    })
    .await
}

async fn wait_for_document(
    owner: &BotLibrary,
    id: Uuid,
    ready: impl Fn(&Document) -> bool,
) -> Result<Document> {
    // Parsing and native OCR share workers on a cold runner. Subscribe before
    // reading so that a commit during the read also wakes this waiter.
    timeout(Duration::from_secs(30), async {
        let mut changes = owner.store.subscribe_library_changes();
        loop {
            let (_, doc) = owner.document(id).await?.unwrap();
            if ready(&doc) {
                return Ok(doc);
            }
            changes.recv().await?;
        }
    })
    .await?
}

#[tokio::test]
async fn citations_and_source_links_share_one_turn_limit() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let store = &owner.store;
    let reader = store.knowledge_index(store.create_bot("Reader".into()).await?.id);
    let scope = crate::recall::RecallScope {
        bot_id: reader.bot,
        through: i64::MAX,
    };
    upload_and_parse(&owner, "holdings.md", b"Private".to_vec()).await?;
    upload_and_parse(&reader, "local.md", b"Marina".to_vec()).await?;

    let evidence = LibraryEvidence::default();
    let sources = evidence.clone();
    let mut markers = std::collections::HashSet::new();
    for pair in 0..=128 {
        let (local, foreign) = tokio::try_join!(
            reader.search_evidence("Marina", LibraryFilter::All, &evidence),
            store.search_library_provenance(scope, "holdings", LibraryFilter::All, &sources),
        )?;
        let citation = local["hits"][0].get("citation").unwrap();
        let link = foreign["hits"][0].get("source_link").unwrap();
        if pair == 128 {
            assert!(citation.is_null() && link.is_null());
        } else {
            for (marker, prefix) in [(citation, "[[cite:"), (link, "[[source:")] {
                let marker = marker.as_str().unwrap();
                assert!(marker.starts_with(prefix));
                assert!(markers.insert(marker.to_owned()));
            }
        }
    }
    assert_eq!(markers.len(), 256);
    let fresh = reader
        .search_evidence("Marina", LibraryFilter::All, &LibraryEvidence::default())
        .await?;
    assert!(fresh["hits"][0]["citation"].is_string());
    Ok(())
}

#[tokio::test]
async fn provenance_ranking_cannot_resolve_competing_collaboration_sources() -> Result<()> {
    use super::SourceSelection;
    let (_dir, _home, owner) = private_library().await?;
    let store = &owner.store;
    let reader = store.create_bot("Reader".into()).await?.id;
    let other = store.knowledge_index(store.create_bot("Other".into()).await?.id);
    let twin = store.knowledge_index(store.create_bot("Owner".into()).await?.id);
    let doc = upload_and_parse(&owner, "results.md", b"private".to_vec()).await?;
    for i in 0..5 {
        upload_and_parse(&other, "results.md", format!("entry {i}").into_bytes()).await?;
    }
    let check = async |by_name: bool, by_id: bool| -> Result<()> {
        let evidence = LibraryEvidence::default();
        let results = store
            .search_library_provenance(
                crate::recall::RecallScope {
                    bot_id: reader,
                    through: i64::MAX,
                },
                "results.md",
                LibraryFilter::All,
                &evidence,
            )
            .await?;
        let hits = results["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 6);
        assert!(hits.iter().all(|hit| hit["title"] == "results.md"));
        let hit = hits
            .iter()
            .find(|hit| hit["document_id"] == doc.id.to_string())
            .unwrap();
        let marker = hit["source_link"].as_str().unwrap();
        let link = Uuid::parse_str(
            marker
                .trim_start_matches("[[source:")
                .trim_end_matches("]]"),
        )?;
        for (authored_owner, selectable) in [(None, by_name), (Some(owner.bot), by_id)] {
            let selection = SourceSelection::Live {
                evidence: evidence.clone(),
                link,
                authored_owner,
            };
            let observed = store
                .collaboration_source(reader, owner.bot, selection)
                .await?;
            assert_eq!(
                observed.map(|d| d.document_id()),
                selectable.then_some(doc.id),
                "{authored_owner:?}"
            );
        }
        Ok(())
    };
    check(true, true).await?;
    let unrelated = upload_and_parse(&other, "old results.md", b"unrelated".to_vec()).await?;
    check(true, true).await?;
    other.remove(unrelated.id).await?;
    let competing = upload_and_parse(&twin, "old results.md", b"other owner".to_vec()).await?;
    check(false, true).await?;
    twin.remove(competing.id).await?;
    upload_and_parse(&owner, "older results.md", b"same owner".to_vec()).await?;
    check(false, false).await
}

#[tokio::test]
async fn the_last_evidence_slot_cannot_hide_an_alternative_from_earlier_markers() -> Result<()> {
    use super::SourceSelection;
    let (_dir, _home, owner) = private_library().await?;
    let store = &owner.store;
    let reader = store.create_bot("Reader".into()).await?.id;
    let scope = crate::recall::RecallScope {
        bot_id: reader,
        through: i64::MAX,
    };
    upload_and_parse(&owner, "agenda.md", b"first".to_vec()).await?;
    let evidence = LibraryEvidence::default();
    let search =
        || store.search_library_provenance(scope, "agenda.md", LibraryFilter::All, &evidence);
    let first = search().await?;
    for _ in 1..255 {
        assert!(search().await?["hits"][0]["source_link"].is_string());
    }
    upload_and_parse(&owner, "old agenda.md", b"second".to_vec()).await?;
    let last = search().await?;
    assert!(last["hits"][1]["source_link"].is_null());
    for result in [last, first] {
        let marker = result["hits"][0]["source_link"].as_str().unwrap();
        let selection = SourceSelection::Live {
            evidence: evidence.clone(),
            link: Uuid::parse_str(
                marker
                    .trim_start_matches("[[source:")
                    .trim_end_matches("]]"),
            )?,
            authored_owner: Some(owner.bot),
        };
        assert!(
            store
                .collaboration_source(reader, owner.bot, selection)
                .await?
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test]
async fn collaboration_source_requires_the_observed_live_or_published_revision() -> Result<()> {
    use super::SourceSelection;
    let (_dir, _home, owner) = private_library().await?;
    let doc = upload_and_parse(&owner, "records.md", b"private".to_vec()).await?;
    let store = &owner.store;
    let reader = store.create_bot("Viewer".into()).await?.id;
    let foreign = store.create_bot("Foreign".into()).await?.id;
    let search = async |evidence: &LibraryEvidence| {
        store
            .search_library_provenance(
                crate::recall::RecallScope {
                    bot_id: reader,
                    through: i64::MAX,
                },
                "records",
                LibraryFilter::All,
                evidence,
            )
            .await
    };
    let evidence = LibraryEvidence::default();
    let hits = search(&evidence).await?;
    let hits = hits["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    let marker = hit["source_link"].as_str().unwrap();
    let link = Uuid::parse_str(
        marker
            .trim_start_matches("[[source:")
            .trim_end_matches("]]"),
    )?;
    let live = || SourceSelection::Live {
        evidence: evidence.clone(),
        link,
        authored_owner: None,
    };
    let observed = store
        .collaboration_source(reader, owner.bot, live())
        .await?
        .unwrap();
    assert_eq!(observed.document_id(), doc.id);
    assert_eq!(observed.revision(), doc.document_revision);
    assert_eq!(observed.title(), "records.md");
    assert!(
        store
            .collaboration_source(foreign, owner.bot, live())
            .await?
            .is_none()
    );
    assert!(
        store
            .collaboration_source(reader, foreign, live())
            .await?
            .is_none()
    );
    assert!(
        store
            .collaboration_source(
                reader,
                owner.bot,
                SourceSelection::Live {
                    evidence: evidence.clone(),
                    link: Uuid::new_v4(),
                    authored_owner: None,
                }
            )
            .await?
            .is_none()
    );
    assert!(
        store
            .collaboration_source(
                reader,
                owner.bot,
                SourceSelection::Live {
                    evidence: LibraryEvidence::default(),
                    authored_owner: None,
                    link
                }
            )
            .await?
            .is_none()
    );
    let mut reply = crate::store::Reply::from(format!("See the record.{marker}"));
    reply.parts.evidence = evidence.clone();
    let (event, _) = store
        .commit_reply(reader, Uuid::new_v4(), reply, None, Default::default())
        .await?;
    let message = serde_json::from_str::<serde_json::Value>(&event.data)?["id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        store
            .previous_collaboration_link(reader, i64::MAX)
            .await?
            .unwrap()
            .1
            .id,
        link
    );
    assert!(
        store
            .previous_collaboration_link(reader, message)
            .await?
            .is_none()
    );
    upload_and_parse(&owner, "records.md", b"other".to_vec()).await?;
    let alternatives = LibraryEvidence::default();
    let hits = search(&alternatives).await?;
    let hits = hits["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    let first = hits[0]["source_link"].as_str().unwrap();
    let second = hits[1]["source_link"].as_str().unwrap();
    for authored_owner in [None, Some(owner.bot)] {
        let selection = SourceSelection::Live {
            evidence: alternatives.clone(),
            link: Uuid::parse_str(first.trim_start_matches("[[source:").trim_end_matches("]]"))?,
            authored_owner,
        };
        assert!(
            store
                .collaboration_source(reader, owner.bot, selection)
                .await?
                .is_none()
        );
    }
    let mut ambiguous = crate::store::Reply::from(format!("Which record?{first}{second}"));
    ambiguous.parts.evidence = alternatives;
    store
        .commit_reply(reader, Uuid::new_v4(), ambiguous, None, Default::default())
        .await?;
    assert!(
        store
            .previous_collaboration_link(reader, i64::MAX)
            .await?
            .is_none()
    );
    let saved = || SourceSelection::Published { message, link };
    // The published Phase 2 SourceLink itself has no document ID.
    let bound = store
        .collaboration_source(reader, owner.bot, saved())
        .await?
        .unwrap();
    assert_eq!(
        (bound.document_id(), bound.revision()),
        (doc.id, doc.document_revision)
    );
    assert!(
        store
            .collaboration_source(foreign, owner.bot, saved())
            .await?
            .is_none()
    );
    owner
        .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
        .await?;
    for selection in [live(), saved()] {
        assert!(
            store
                .collaboration_source(reader, owner.bot, selection)
                .await?
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test]
async fn source_only_direct_upload_links_target_the_owner_and_reject_stale_or_replayed_markers()
-> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let doc = upload_and_parse(&owner, "holdings.md", b"ClassifiedMarina".to_vec()).await?;
    let store = &owner.store;
    let reader = store.create_bot("Viewer".into()).await?.id;
    let scope = crate::recall::RecallScope {
        bot_id: reader,
        through: i64::MAX,
    };
    let evidence = LibraryEvidence::default();
    let found = store
        .search_library_provenance(scope, "holdings", LibraryFilter::All, &evidence)
        .await?;
    assert!(!found.to_string().contains("ClassifiedMarina"));
    let marker = found["hits"][0]["source_link"].as_str().unwrap();
    let publish = async |evidence: LibraryEvidence| -> Result<serde_json::Value> {
        let mut reply = crate::store::Reply::from(format!("Ask the owner.{marker}"));
        reply.parts.evidence = evidence;
        let (event, _) = store
            .commit_reply(reader, Uuid::new_v4(), reply, None, Default::default())
            .await?;
        Ok(serde_json::from_str(&event.data)?)
    };
    let message = publish(evidence.clone()).await?;
    assert!(message.get("citations").is_none());
    let id = message["id"].as_i64().unwrap();
    let link: metheus_protocol::library::SourceLink =
        serde_json::from_value(message["sourceLinks"][0].clone())?;
    assert_eq!(link.bot_id, owner.bot);
    assert_eq!(link.message_id, None);
    assert_eq!(
        store
            .resolve_source_link(reader, id, link.id)
            .await?
            .as_ref(),
        Some(&link)
    );
    assert!(
        store
            .resolve_source_link(owner.bot, id, link.id)
            .await?
            .is_none()
    );
    assert!(
        publish(LibraryEvidence::default())
            .await?
            .get("sourceLinks")
            .is_none()
    );
    owner
        .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
        .await?;
    assert!(publish(evidence).await?.get("sourceLinks").is_none());
    assert!(
        store
            .resolve_source_link(reader, id, link.id)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn web_snapshot_search_by_capture_time_cites_the_earlier_page_after_restart() -> Result<()> {
    let (_dir, mut home, owner) = private_library().await?;
    let bot = owner.bot;
    let url = "https://example.org/private/forecast?key=opaque";
    let earlier = "2025-04-18T09:37:21.654Z";
    let later = "2025-04-18T16:52:43.654Z";
    let save = async |time: &str, body: &str| -> Result<Uuid> {
        let (id, _) = owner
            .save_web_snapshot_at(url.parse()?, body.into(), time.parse()?)
            .await?;
        assert_eq!(
            wait_for_parse(&owner, id).await?.parse_status,
            ParseStatus::Ready
        );
        owner
            .update_metadata(id, "Forecast archive".into(), None, None)
            .await?;
        Ok(id)
    };
    let first = save(earlier, "Morning drizzle").await?;
    let second = save(later, "Afternoon sunshine").await?;
    drop(owner);
    let store = open_private_store(&mut home).await?;
    let owner = store.knowledge_index(bot);
    let known = owner
        .read_evidence(first, None, ReadTarget::Start, &LibraryEvidence::default())
        .await?
        .unwrap();
    let capture = known["captured_at"].as_str().unwrap();
    assert_eq!(capture, earlier);
    assert_eq!(owner.search(url, 1).await?.documents[0].id, second);
    let page = owner.search(capture, 2).await?;
    assert_eq!(
        page.documents[0].id, first,
        "query {capture}, later {second}"
    );
    assert_eq!(page.documents[1].id, second);

    let evidence = LibraryEvidence::default();
    let found = owner
        .search_evidence(&format!("{url} {capture}"), LibraryFilter::All, &evidence)
        .await?;
    let hit = &found["hits"][0];
    let id = hit["document_id"].as_str().unwrap().parse()?;
    assert_eq!(id, first);
    assert_eq!(hit["title"], "Forecast archive");
    assert_eq!(hit["source_uri"], "https://example.org");
    assert_eq!(hit["captured_at"], earlier);
    assert!(!found.to_string().contains("private/forecast"));
    let read = owner
        .read_evidence(
            id,
            hit["document_revision"].as_i64(),
            ReadTarget::Start,
            &evidence,
        )
        .await?
        .unwrap();
    assert!(!read.to_string().contains("private/forecast"));
    let marker = read["chunks"][0]["citation"].as_str().unwrap();
    let mut reply = crate::store::Reply::from(format!("Drizzle{marker}"));
    reply.parts.evidence = evidence;
    let (event, _) = store
        .commit_reply(bot, Uuid::new_v4(), reply, None, Default::default())
        .await?;
    let message: serde_json::Value = serde_json::from_str(&event.data)?;
    let citation: metheus_protocol::library::LibraryCitation =
        serde_json::from_value(message["citations"][0].clone())?;
    assert_eq!(citation.document_id, first);
    let preview = owner
        .preview_text(
            citation.document_id,
            citation.document_revision,
            Some(citation.locator),
        )
        .await?
        .unwrap();
    assert!(preview.contains(url) && preview.contains(earlier));
    assert!(preview.contains("Morning drizzle"));
    assert!(!preview.contains(later) && !preview.contains("sunshine"));

    let scope = crate::recall::RecallScope {
        bot_id: store.create_bot("Visitor".into()).await?.id,
        through: i64::MAX,
    };
    for query in [url, "opaque", "drizzle", "sunshine", capture] {
        let found = store
            .search_library_provenance(
                scope,
                query,
                LibraryFilter::All,
                &LibraryEvidence::default(),
            )
            .await?;
        assert_eq!(found["hits"], serde_json::json!([]));
    }
    Ok(())
}

#[tokio::test]
async fn web_snapshot_keeps_private_provenance_and_issues_bounded_citations() -> Result<()> {
    let (dir, _home, mut owner) = private_library().await?;
    let url = "https://example.org/private/tea?key=opaque";
    let markdown = "# Inventory\n\n## 茶叶\n\nJasmine 438";
    let save = |owner: BotLibrary| async move {
        owner.save_web_snapshot(url.parse()?, markdown.into()).await
    };
    let (id, title) = save(owner.clone()).await?;
    let doc = wait_for_parse(&owner, id).await?;
    assert_eq!(doc.title, title);
    assert!(!title.contains("private"));
    assert_eq!(doc.origin, "web_snapshot");
    assert_eq!(doc.storage_mode, "private_asset");
    assert_eq!(doc.source_uri.as_deref(), Some(url));
    assert_eq!(doc.parse_status, ParseStatus::Ready);
    let asset = doc.asset_id.unwrap();
    let original = String::from_utf8(owner.asset(asset).await?.unwrap().content)?;
    assert!(original.contains(url) && original.ends_with(markdown));
    let evidence = LibraryEvidence::default();
    let found = owner
        .search_evidence("Jasmine", LibraryFilter::All, &evidence)
        .await?;
    let hit = &found["hits"][0];
    assert_eq!(hit["document_id"], id.to_string());
    assert_eq!(hit["section_path"], "Inventory > 茶叶");
    assert_eq!(hit["source_uri"], "https://example.org");
    let capture = hit["captured_at"].as_str().unwrap();
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(capture)?.timestamp_millis(),
        doc.created_at
    );
    assert!(original.contains(capture));
    assert!(hit["citation"].as_str().unwrap().starts_with("[[cite:"));
    assert_eq!(owner.search("opaque", 1).await?.documents[0].id, id);
    let read = owner
        .read_evidence(
            id,
            Some(doc.document_revision),
            ReadTarget::Start,
            &evidence,
        )
        .await?
        .unwrap();
    assert_eq!(read["captured_at"], capture);
    assert!(read.to_string().contains("Jasmine"));
    assert!(!read.to_string().contains("private/tea"));
    let locator = metheus_protocol::library::LibraryLocator {
        chunk_index: Some(hit["chunk_index"].as_u64().unwrap() as u32),
        section_path: Some("Inventory > 茶叶".into()),
        ..Default::default()
    };
    // Renaming must not rewrite the original capture location.
    owner
        .update_metadata(id, format!("Archived {title}"), None, None)
        .await?;
    for target in [None, Some(locator.clone())] {
        let preview = owner.preview_text(id, 1, target).await?.unwrap();
        assert!(preview.contains(url) && preview.contains(capture));
        assert!(preview.contains("Jasmine 438"));
    }
    assert!(
        owner
            .preview_text(id, 2, Some(locator.clone()))
            .await?
            .is_none()
    );
    let other = owner.store.create_bot("Visitor".into()).await?.id;
    assert!(
        owner
            .store
            .knowledge_index(other)
            .preview_text(id, 1, Some(locator.clone()))
            .await?
            .is_none()
    );
    let scope = crate::recall::RecallScope {
        bot_id: other,
        through: i64::MAX,
    };
    for query in ["opaque", "Jasmine", "example.org"] {
        let result = owner
            .store
            .search_library_provenance(
                scope,
                query,
                LibraryFilter::All,
                &LibraryEvidence::default(),
            )
            .await?;
        assert_eq!(result["hits"], serde_json::json!([]));
    }
    let result = owner
        .store
        .search_library_provenance(
            scope,
            &title,
            LibraryFilter::All,
            &LibraryEvidence::default(),
        )
        .await?;
    assert_eq!(
        result["hits"][0]["source_message_ids"],
        serde_json::json!([])
    );
    assert!(!result.to_string().contains("example.org"));
    owner.store.library_quota = doc.byte_size.unwrap() as u64;
    assert!(matches!(
        save(owner.clone())
            .await
            .unwrap_err()
            .downcast_ref::<assets::UploadError>(),
        Some(assets::UploadError::Quota)
    ));
    owner.remove(id).await?;
    assert!(owner.preview_text(id, 1, Some(locator)).await?.is_none());
    assert!(owner.asset(asset).await?.is_none());
    assert!(owner.search("Jasmine", 1).await?.documents.is_empty());
    let (replacement, _) = save(owner.clone()).await?;
    assert_ne!(replacement, id);
    let files = dir
        .path()
        .join(crate::instance::LIBRARY_ASSETS)
        .join(owner.bot.to_string());
    assert!(files.exists());
    owner.store.delete_bot(owner.bot).await?;
    assert!(!files.exists());
    Ok(())
}

#[tokio::test]
async fn pdf_text_keeps_physical_pages_and_column_order() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    for (file, query, anchors) in [
        (
            "word.pdf",
            "comment",
            &["Here is some text", "Here is a comment"][..],
        ),
        (
            "columns.pdf",
            "Thursday",
            &[
                "Orders open",
                "Check the item",
                "Ship by",
                "Returns close",
                "Keep all",
                "Refunds take",
            ][..],
        ),
    ] {
        let doc = upload_pdf(&owner, file).await?;
        assert_eq!(doc.parse_status, ParseStatus::Ready);
        let hits = owner.search_chunks(query, 2).await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].document_id, doc.id);
        assert_eq!(hits[0].page_number, Some(1));
        assert_eq!(
            hits[0].extraction_method,
            markdown::ExtractionMethod::Parser
        );
        let normalized = hits[0]
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut text = normalized.as_str();
        for anchor in anchors {
            text = text
                .split_once(anchor)
                .unwrap_or_else(|| panic!("missing {anchor} in {normalized}"))
                .1;
        }
    }
    Ok(())
}

#[tokio::test]
async fn pdf_scans_keep_searchable_text_on_other_physical_pages() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let ledger = upload_pdf(&owner, "ledger.pdf").await?;
    assert_eq!(ledger.parse_status, ParseStatus::NeedsOcr);
    ocr::wait_for_ocr(&owner, ledger.id, "unavailable").await?;
    for (query, number, first, last) in [
        ("采购合同", 1, "采购合同", "书面通知"),
        ("匯款收據", 3, "匯款收據", "櫃檯辦理"),
        ("請求書", 4, "納品書", "ご負担"),
        ("Reference", 6, "Reference", "12345678901234567890"),
    ] {
        let hits = owner.search_chunks(query, 2).await?;
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0].document_id, ledger.id);
        assert_eq!(hits[0].page_number, Some(number));
        assert_eq!(
            hits[0].extraction_method,
            markdown::ExtractionMethod::Parser
        );
        assert!(hits[0].text.split_once(first).unwrap().1.contains(last));
    }
    assert!(owner.search_chunks("Receipt", 1).await?.is_empty());
    let scan = upload_pdf(&owner, "scan.pdf").await?;
    assert_eq!(scan.parse_status, ParseStatus::NeedsOcr);
    assert_eq!(owner.search("scan", 1).await?.documents[0].id, scan.id);
    let pages = owner.pdf_pages(ledger.id, ledger.document_revision).await?;
    let parser = Some(markdown::ExtractionMethod::Parser);
    assert_eq!(
        pages
            .iter()
            .map(|p| (p.page_number, p.extraction_method))
            .collect::<Vec<_>>(),
        [
            (1, parser),
            (2, None),
            (3, parser),
            (4, parser),
            (5, None),
            (6, parser)
        ]
    );
    assert_eq!(
        owner.pdf_pages(scan.id, 1).await?[0].extraction_method,
        None
    );
    assert!(owner.pdf_pages(ledger.id, 2).await?.is_empty());
    let other = owner
        .store
        .knowledge_index(owner.store.create_bot("Other".into()).await?.id);
    assert!(other.pdf_pages(ledger.id, 1).await?.is_empty());
    owner.remove(ledger.id).await?;
    assert!(owner.pdf_pages(ledger.id, 1).await?.is_empty());
    assert!(owner.search_chunks("請求書", 1).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn removing_a_private_pdf_reclaims_its_original_and_derived_data() -> Result<()> {
    let (dir, _home, owner) = private_library().await?;
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    let asset = doc.asset_id.unwrap();
    let original = dir
        .path()
        .join(crate::instance::LIBRARY_ASSETS)
        .join(owner.bot.to_string())
        .join(format!("{asset}.original"));
    assert!(original.is_file());
    assert!(owner.thumbnail(asset).await?.is_some());
    assert!(!owner.search_chunks("Reference", 1).await?.is_empty());
    ocr::wait_for_ocr(&owner, doc.id, "unavailable").await?;
    let revision = owner.search("ledger", 1).await?.library_revision;
    owner
        .store
        .with_library(owner.bot, |db, _, _| {
            db.execute_batch(
            "INSERT INTO chunk_embeddings SELECT chunk_id, 'fixture', X'12' FROM document_chunks;
             CREATE TRIGGER interrupt BEFORE UPDATE ON library_revisions
             BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )?;
            Ok(())
        })
        .await?;
    assert!(owner.remove(doc.id).await.is_err());
    assert!(owner.asset(asset).await?.is_some());
    assert_eq!(
        owner.search_chunks("Reference", 1).await?[0].document_id,
        doc.id
    );
    owner
        .store
        .with_library(owner.bot, |db, _, _| {
            db.execute_batch("DROP TRIGGER interrupt")?;
            Ok(())
        })
        .await?;
    assert_eq!(owner.remove(doc.id).await?, Some(revision + 1));
    assert!(!original.try_exists()?);
    assert!(owner.thumbnail(asset).await?.is_none());
    assert!(owner.asset(asset).await?.is_none());
    assert!(owner.search("ledger", 1).await?.documents.is_empty());
    assert!(owner.search_chunks("Reference", 1).await?.is_empty());
    owner
        .store
        .with_library(owner.bot, |db, _, _| {
            for table in [
                "pdf_pages",
                "document_chunks",
                "documents_fts",
                "document_chunks_fts",
                "chunk_embeddings",
            ] {
                let count: i64 =
                    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })?;
                assert_eq!(count, 0, "{table}");
            }
            Ok(())
        })
        .await?;
    // A completed tombstone no longer owns a file later created at this path.
    std::fs::write(&original, b"replacement")?;
    owner.store.recover_uploads().await?;
    assert_eq!(std::fs::read(&original)?, b"replacement");
    assert!(owner.document(doc.id).await?.is_none());
    Ok(())
}

// A directory at the original's name makes remove_file fail even as root.
fn block_unlink(dir: &tempfile::TempDir, bot: Uuid, asset: Uuid) -> Result<std::path::PathBuf> {
    let path = dir
        .path()
        .join(crate::instance::LIBRARY_ASSETS)
        .join(bot.to_string())
        .join(format!("{asset}.original"));
    obstruct_original(path)
}

fn obstruct_original(path: std::path::PathBuf) -> Result<std::path::PathBuf> {
    std::fs::rename(&path, path.with_extension("held"))?;
    std::fs::create_dir(&path)?;
    Ok(path)
}

fn unblock_unlink(path: &std::path::Path) -> Result<()> {
    std::fs::remove_dir(path)?;
    std::fs::rename(path.with_extension("held"), path)?;
    Ok(())
}

async fn release_and_wait_for_retry(path: &std::path::Path) -> Result<()> {
    tokio::time::pause();
    // Keep the obstruction through the first retry, then allow a later one to succeed.
    tokio::time::sleep(Duration::from_secs(20)).await;
    unblock_unlink(path)?;
    timeout(Duration::from_secs(30), async {
        while path.try_exists()? {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        std::io::Result::Ok(())
    })
    .await??;
    tokio::time::resume();
    Ok(())
}

#[tokio::test]
async fn blocked_unlink_commits_once_and_holds_quota_until_service_retry() -> Result<()> {
    use assets::UploadError;

    let (dir, _home, mut owner) = private_library().await?;
    owner.store.recover_uploads().await?;
    let content = b"Confidential";
    owner.store.library_quota = content.len() as u64;
    let upload = |key| {
        let mut upload = stage("notes.txt");
        upload.key = key;
        upload.target = metheus_protocol::library::UploadTarget::Library;
        owner.upload(upload, futures::stream::iter([Ok::<_, ()>(content)]))
    };
    let key = Uuid::new_v4();
    let receipt = upload(key).await?;
    let id = receipt.document_id.unwrap();
    wait_for_parse(&owner, id).await?;
    let original = block_unlink(&dir, owner.bot, receipt.asset_id)?;
    let mut changes = owner.store.subscribe_library_changes();
    let revision = owner.remove(id).await?.unwrap();
    assert_eq!(changes.try_recv()?.library_revision, revision);
    assert_eq!(owner.remove(id).await?, None);
    assert!(owner.asset(receipt.asset_id).await?.is_none());
    assert!(owner.search_chunks("Confidential", 1).await?.is_empty());
    assert!(matches!(
        upload(Uuid::new_v4()).await.unwrap_err().downcast_ref(),
        Some(UploadError::Quota)
    ));
    assert!(matches!(
        upload(key).await.unwrap_err().downcast_ref(),
        Some(UploadError::KeyConflict)
    ));

    release_and_wait_for_retry(&original).await?;
    assert!(changes.is_empty());
    assert!(matches!(
        upload(key).await.unwrap_err().downcast_ref(),
        Some(UploadError::KeyConflict)
    ));
    assert_ne!(upload(Uuid::new_v4()).await?.asset_id, receipt.asset_id);
    Ok(())
}

#[tokio::test]
async fn startup_reclaims_missing_and_ready_originals_and_retries_locked_ones() -> Result<()> {
    let (dir, mut home, owner) = private_library().await?;
    let bot = owner.bot;
    let remove = async |name: &str| -> Result<_> {
        let doc = upload_and_parse(&owner, name, b"private".to_vec()).await?;
        let path = block_unlink(&dir, bot, doc.asset_id.unwrap())?;
        assert!(owner.remove(doc.id).await?.is_some());
        Ok(path)
    };
    let ready = remove("ready.txt").await?;
    let missing = remove("missing.txt").await?;
    let locked = remove("locked.txt").await?;
    drop(owner);
    // Crash before unlink, after unlink but before releasing quota, and with
    // a third original still locked until after startup.
    unblock_unlink(&ready)?;
    unblock_unlink(&missing)?;
    std::fs::remove_file(missing)?;
    let store = open_private_store(&mut home).await?.with_library_quota(7);
    store.recover_uploads().await?;
    let owner = store.knowledge_index(bot);
    assert!(!ready.try_exists()?);
    assert!(owner.search("private", 3).await?.documents.is_empty());
    assert!(matches!(
        upload_and_parse(&owner, "new.txt", b"private".to_vec())
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(assets::UploadError::Quota)
    ));
    release_and_wait_for_retry(&locked).await?;
    upload_and_parse(&owner, "new.txt", b"private".to_vec()).await?;
    Ok(())
}

#[tokio::test]
async fn pdf_page_images_are_bounded_and_tied_to_the_live_revision() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let ledger = upload_pdf(&owner, "ledger.pdf").await?;
    let id = ledger.id;
    let other = owner
        .store
        .knowledge_index(owner.store.create_bot("Other".into()).await?.id);
    assert!(other.render_pdf_page(id, 1, 2).await?.is_none());
    assert!(owner.render_pdf_page(id, 2, 2).await?.is_none());
    for page in [0, 7, u32::MAX] {
        assert!(owner.render_pdf_page(id, 1, page).await.is_err());
    }
    let png = owner.render_pdf_page(id, 1, 2).await?.unwrap();
    assert!(png.len() <= metheus_protocol::library::MAX_IMAGE_BYTES);
    let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.to_luma8();
    assert!(image.width() <= 1600 && image.height() == 1600);
    assert!(
        image
            .enumerate_pixels()
            .any(|(_, y, pixel)| y > 640 && pixel[0] < 220)
    );
    owner.reindex(id, pdf::VERSION.into(), None).await?;
    assert!(owner.render_pdf_page(id, 1, 2).await?.is_none());
    assert!(owner.pdf_pages(id, 2).await?.is_empty());
    owner.remove(id).await?;
    assert!(owner.render_pdf_page(id, 2, 2).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn pdf_oversize_content_is_rejected_before_text_or_rendering() -> Result<()> {
    use std::fmt::Write;
    let (_dir, _home, owner) = private_library().await?;
    // Large drawing streams can yield very little indexable text. A comment
    // exercises the decoded stream budget without expensive operators.
    let stream = format!("%{}\n", "x".repeat(4 * 1024 * 1024));
    let mut source = String::from("%PDF-1.7\n");
    let mut xref = String::from("xref\n0 5\n0000000000 65535 f \n");
    for (i, object) in [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>",
        &format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
    ]
    .iter()
    .enumerate()
    {
        writeln!(xref, "{:010} 00000 n ", source.len())?;
        writeln!(source, "{} 0 obj\n{object}\nendobj", i + 1)?;
    }
    let start = source.len();
    writeln!(
        source,
        "{xref}trailer\n<< /Root 1 0 R /Size 5 >>\nstartxref\n{start}\n%%EOF"
    )?;
    let doc = upload_and_parse(&owner, "drawing.pdf", source.into_bytes()).await?;
    assert_eq!(doc.parse_status, ParseStatus::Failed);
    assert!(owner.pdf_pages(doc.id, 1).await?.is_empty());
    assert!(owner.thumbnail(doc.asset_id.unwrap()).await.is_err());
    assert_eq!(owner.search("drawing", 1).await?.documents[0].id, doc.id);
    Ok(())
}

#[tokio::test]
async fn cancelled_stage_releases_its_key_but_holds_quota_until_service_retry() -> Result<()> {
    let (dir, _home, mut owner) = private_library().await?;
    owner.store.recover_uploads().await?;
    let content = b"Unsent";
    owner.store.library_quota = 2 * content.len() as u64;
    let upload = |key| {
        let mut upload = stage("notes.txt");
        upload.key = key;
        owner.upload(upload, futures::stream::iter([Ok::<_, ()>(content)]))
    };
    let key = Uuid::new_v4();
    let cancelled = upload(key).await?.asset_id;
    let original = block_unlink(&dir, owner.bot, cancelled)?;
    assert!(owner.discard_staged(cancelled).await?);
    assert!(!owner.discard_staged(cancelled).await?);
    assert!(owner.asset(cancelled).await?.is_none());
    let fresh = upload(key).await?.asset_id;
    assert_ne!(fresh, cancelled);
    assert_eq!(upload(key).await?.asset_id, fresh);
    assert!(matches!(
        upload(Uuid::new_v4()).await.unwrap_err().downcast_ref(),
        Some(assets::UploadError::Quota)
    ));
    release_and_wait_for_retry(&original).await?;
    let next = upload(Uuid::new_v4()).await?.asset_id;
    assert_eq!(owner.asset(fresh).await?.unwrap().content, content);
    // Repeating cancellation and retrying other cleanup must leave this path alone.
    std::fs::write(&original, b"replacement")?;
    assert!(!owner.discard_staged(cancelled).await?);
    let blocked = block_unlink(&dir, owner.bot, next)?;
    assert!(owner.discard_staged(next).await?);
    release_and_wait_for_retry(&blocked).await?;
    assert_eq!(std::fs::read(original)?, b"replacement");
    Ok(())
}

#[tokio::test]
async fn failed_publication_retries_a_locked_original_without_returning_a_receipt() -> Result<()> {
    use anyhow::Context;
    let (dir, _home, mut owner) = private_library().await?;
    owner.store.recover_uploads().await?;
    let content = b"Unsent";
    owner.store.library_quota = content.len() as u64;
    let files = dir
        .path()
        .join(crate::instance::LIBRARY_ASSETS)
        .join(owner.bot.to_string());
    let (blocked, mut path) = oneshot::channel();
    owner
        .store
        .with_library(owner.bot, move |db, _, _| {
            let mut once = Some(blocked);
            db.commit_hook(Some(move || {
                let Some(blocked) = once.take() else {
                    return false;
                };
                // Reject the SQL commit after sync and obstruct the rollback unlink.
                let block = || {
                    let entry = std::fs::read_dir(&files)?
                        .next()
                        .context("missing original")??;
                    obstruct_original(entry.path())
                };
                let _ = blocked.send(block());
                true
            }));
            Ok(())
        })
        .await?;
    let key = Uuid::new_v4();
    let upload = || {
        let mut upload = stage("draft.txt");
        upload.key = key;
        owner.upload(upload, futures::stream::iter([Ok::<_, ()>(content)]))
    };
    assert!(upload().await.is_err());
    let path = path.try_recv()??;
    assert!(matches!(
        upload().await.unwrap_err().downcast_ref(),
        Some(assets::UploadError::Quota)
    ));
    release_and_wait_for_retry(&path).await?;
    upload().await?;
    Ok(())
}

#[tokio::test]
async fn expired_stages_retry_independently_without_discarding_recent_uploads() -> Result<()> {
    let (dir, _home, mut owner) = private_library().await?;
    owner.store.recover_uploads().await?;
    let content = b"Unsent";
    owner.store.library_quota = 3 * content.len() as u64;
    let upload = || {
        owner.upload(
            stage("draft.txt"),
            futures::stream::iter([Ok::<_, ()>(content)]),
        )
    };
    let mut expired = [upload().await?.asset_id, upload().await?.asset_id];
    expired.sort();
    let [locked, ready] = expired;
    let bot = owner.bot;
    owner
        .store
        .with_library(bot, move |db, _, _| {
            db.execute(
                "UPDATE library_assets SET created_at = 0 WHERE bot_id = ?1",
                [bot.as_bytes()],
            )?;
            Ok(())
        })
        .await?;
    let recent = upload().await?.asset_id;
    let blocked = block_unlink(&dir, bot, locked)?;
    let other = blocked.with_file_name(format!("{ready}.original"));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3601)).await;
    tokio::time::resume();
    timeout(DEADLINE, async {
        while owner.asset(ready).await?.is_some() {
            tokio::task::yield_now().await;
        }
        anyhow::Ok(())
    })
    .await??;
    assert!(!other.try_exists()?);
    assert!(owner.asset(locked).await?.is_none());
    upload().await?;
    assert!(matches!(
        upload().await.unwrap_err().downcast_ref(),
        Some(assets::UploadError::Quota)
    ));
    release_and_wait_for_retry(&blocked).await?;
    upload().await?;
    assert_eq!(owner.asset(recent).await?.unwrap().content, content);
    Ok(())
}

#[tokio::test]
async fn staged_cleanup_protects_submission_intent_and_published_files() -> Result<()> {
    use futures::stream;
    let (dir, _home, owner) = private_library().await?;
    let data = b"%PDF-1.5\n1 0 obj << /Type /Catalog >> endobj\n%%EOF";
    let body = || stream::iter(data.chunks(7).map(Ok::<_, ()>));
    let pending = owner.upload(stage("reserved.pdf"), body()).await?.asset_id;
    let abandoned = owner.upload(stage("unused.pdf"), body()).await?.asset_id;
    let locked = owner.upload(stage("locked.pdf"), body()).await?.asset_id;
    let blocked = block_unlink(&dir, owner.bot, locked)?;
    let mut upload = stage("direct.pdf");
    upload.target = metheus_protocol::library::UploadTarget::Library;
    let committed = owner.upload(upload, body()).await?.asset_id;
    let bot = owner.bot;
    owner.store.with_connection(move |db| {
        db.execute("INSERT INTO messages(id,bot_id,role,text,created_at) VALUES(1,?1,0,'Sent',100)", [bot.as_bytes()])?;
        db.execute("INSERT INTO pending_library_submissions(message_id,bot_id,asset_id) VALUES(1,?1,?2)", params![bot.as_bytes(),pending.as_bytes()])?;
        Ok(())
    }).await?;
    let files = dir
        .path()
        .join(crate::instance::LIBRARY_ASSETS)
        .join(bot.to_string());
    let partial = files.join(format!("{}.original", Uuid::new_v4()));
    std::fs::write(&partial, b"interrupted publication")?;
    #[cfg(windows)]
    let reader = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&partial)?
    };
    assert!(!owner.discard_staged(pending).await?);
    assert!(!owner.discard_staged(committed).await?);
    owner.store.recover_uploads().await?;
    #[cfg(windows)]
    drop(reader);
    assert!(owner.asset(abandoned).await?.is_none());
    assert!(owner.asset(locked).await?.is_none());
    release_and_wait_for_retry(&blocked).await?;
    assert!(!partial.try_exists()?);
    for id in [pending, committed] {
        assert_eq!(
            owner.store.attachment(bot, id).await?.unwrap().content,
            data
        );
    }
    let path = files.join(format!("{pending}.original"));
    std::fs::write(&path, vec![b'X'; data.len()])?;
    assert!(owner.asset(pending).await.is_err());
    #[cfg(unix)]
    {
        let external = dir.path().join("external");
        std::fs::write(&external, data)?;
        std::fs::remove_file(&path)?;
        std::os::unix::fs::symlink(&external, &path)?;
        assert!(owner.asset(pending).await.is_err());
    }
    owner.store.delete_bot(bot).await?;
    assert!(!files.exists());
    assert!(owner.asset(committed).await.is_err());
    Ok(())
}

#[tokio::test]
async fn failed_and_cancelled_workspace_snapshots_release_the_private_stage() -> Result<()> {
    let (dir, home, owner) = private_library().await?;
    let original = dir.path().join("workspace/notes.md");
    std::fs::write(&original, "Unpublished draft")?;
    let stage = async || {
        owner
            .stage_workspace_file(home.directory().open_dir("workspace")?, "notes.md".into())
            .await
    };
    let cancelled = stage().await?;
    let failed = stage().await?;
    let ids = [cancelled.id(), failed.id()];
    let (entered, busy) = oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let worker = owner.store.clone();
    let blocking = tokio::spawn(async move {
        worker
            .with_connection(move |_| {
                entered.send(()).unwrap();
                resume.recv_timeout(DEADLINE)?;
                Ok(())
            })
            .await
    });
    busy.await?;
    {
        let mut saving = std::pin::pin!(cancelled.save_snapshot(None));
        assert!(futures::poll!(&mut saving).is_pending());
    }
    release.send(())?;
    blocking.await??;
    owner
        .store
        .with_library_state(owner.bot, |_, db, _, _| {
            db.execute_batch(
                "CREATE TEMP TRIGGER reject_snapshot AFTER INSERT ON documents
            BEGIN SELECT RAISE(ABORT, 'snapshot rollback'); END;",
            )?;
            Ok(())
        })
        .await?;
    let error = failed.save_snapshot(None).await.unwrap_err();
    assert!(format!("{error:#}").contains("snapshot rollback"));
    for id in ids {
        let path = dir
            .path()
            .join(crate::instance::LIBRARY_ASSETS)
            .join(owner.bot.to_string())
            .join(format!("{id}.original"));
        timeout(DEADLINE, async {
            while path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert!(owner.asset(id).await?.is_none());
    }
    let page = owner.search("notes", 10).await?;
    assert!(page.documents.is_empty());
    assert_eq!(std::fs::read_to_string(original)?, "Unpublished draft");
    Ok(())
}

#[tokio::test]
async fn failed_reply_transactions_discard_private_files_without_publishing() -> Result<()> {
    use crate::store::{Reply, ReplyParts, work::Settlement};
    let (dir, home, mut owner) = private_library().await?;
    owner.store.recover_uploads().await?;
    let other = owner.store.create_bot("Other".into()).await?.id;
    let workspace = dir.path().join("workspace");
    let content = "BMI,weight\n22,70";
    owner.store.library_quota = content.len() as u64;
    std::fs::write(workspace.join("report.csv"), content)?;
    owner
        .store
        .with_connection(|db| {
            db.execute_batch(
                "CREATE TRIGGER reject_reply AFTER INSERT ON message_attachments
            BEGIN SELECT RAISE(ABORT, 'rollback submitted reply'); END;",
            )?;
            Ok(())
        })
        .await?;
    for bot in [other, owner.bot] {
        let file = owner
            .stage_workspace_file(home.directory().open_dir("workspace")?, "report.csv".into())
            .await?;
        let id = file.id();
        let path = dir
            .path()
            .join(crate::instance::LIBRARY_ASSETS)
            .join(owner.bot.to_string())
            .join(format!("{id}.original"));
        assert!(path.exists());
        if bot == owner.bot {
            block_unlink(&dir, bot, id)?;
        }
        let reply = Reply {
            text: "Report".into(),
            parts: ReplyParts {
                attachments: vec![file],
                ..ReplyParts::default()
            },
        };
        let result = owner
            .store
            .commit_reply(bot, Uuid::new_v4(), reply, None, Settlement::default())
            .await;
        let Err(error) = result else {
            panic!("reply must be rejected")
        };
        let expected = if bot == other {
            "unavailable for this Bot"
        } else {
            "rollback submitted reply"
        };
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        timeout(DEADLINE, async {
            while !matches!(owner.asset(id).await, Ok(None)) {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        if bot == owner.bot {
            let upload = || {
                owner.upload(
                    stage("new.csv"),
                    futures::stream::iter([Ok::<_, ()>(content)]),
                )
            };
            assert!(matches!(
                upload().await.unwrap_err().downcast_ref(),
                Some(assets::UploadError::Quota)
            ));
            release_and_wait_for_retry(&path).await?;
            upload().await?;
        }
        assert!(!path.try_exists()?);
        assert_eq!(
            std::fs::read_to_string(workspace.join("report.csv"))?,
            content
        );
        assert!(
            owner
                .store
                .conversation(bot)
                .await?
                .unwrap()
                .messages
                .is_empty()
        );
    }
    assert!(owner.search("report", 10).await?.documents.is_empty());
    Ok(())
}

#[tokio::test]
async fn removing_before_message_projection_keeps_the_committed_original_readable() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    let asset = doc.asset_id.unwrap();
    let bot = owner.bot;
    let bytes = owner.asset(asset).await?.unwrap().content;
    owner.store.with_connection(move |main| {
        main.execute("INSERT INTO messages(id,bot_id,role,text,created_at) VALUES(1,?1,0,'Sent',100)", [bot.as_bytes()])?;
        main.execute("INSERT INTO pending_library_submissions(message_id,bot_id,asset_id) VALUES(1,?1,?2)", params![bot.as_bytes(),asset.as_bytes()])?;
        Ok(())
    }).await?;
    assert!(owner.remove(doc.id).await?.is_some());
    assert_eq!(
        owner.store.attachment(bot, asset).await?.unwrap().content,
        bytes
    );
    owner.store.recover_uploads().await?;
    assert_eq!(
        owner.store.attachment(bot, asset).await?.unwrap().content,
        bytes
    );
    assert!(owner.search("", 1).await?.documents.is_empty());
    owner
        .store
        .with_library(bot, move |db, _, _| {
            let count: i64 = db.query_row(
                "SELECT count(*) FROM document_messages WHERE document_id = ?1 AND message_id = 1",
                [doc.id.as_bytes()],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1);
            Ok(())
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn streaming_caps_and_deletion_interrupt_before_publication() -> Result<()> {
    use futures::stream;
    let (dir, _home, owner) = private_library().await?;
    for (name, mib) in [("huge.png", 10), ("huge.txt", 25)] {
        let chunk = vec![b'Z'; 1024 * 1024];
        let stream = stream::iter((0..=mib).map(|_| Ok::<_, ()>(&chunk)));
        let error = owner.upload(stage(name), stream).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<assets::UploadError>(),
            Some(assets::UploadError::TooLarge)
        ));
    }
    let (entered, ready) = oneshot::channel();
    let reader = owner.clone();
    let task = tokio::spawn(async move {
        let mut entered = Some(entered);
        let body = stream::poll_fn(move |_| {
            if let Some(entered) = entered.take() {
                entered.send(()).unwrap();
                std::task::Poll::Ready(Some(Ok::<_, ()>(b"first frame")))
            } else {
                std::task::Poll::Pending
            }
        });
        reader.upload(stage("document.txt"), body).await
    });
    timeout(DEADLINE, ready).await??;
    owner.store.delete_bot(owner.bot).await?;
    assert!(
        timeout(DEADLINE, task)
            .await??
            .unwrap_err()
            .is::<LibraryBotUnavailable>()
    );
    assert!(
        !dir.path()
            .join(crate::instance::LIBRARY_ASSETS)
            .join(owner.bot.to_string())
            .exists()
    );
    Ok(())
}

#[tokio::test]
async fn office_packages_require_matching_parts_and_bounded_expansion() -> Result<()> {
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    let (_dir, _home, owner) = private_library().await?;
    let package = |primary: &str, filler: usize| -> Result<Vec<u8>> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("[Content_Types].xml", options)?;
        writer.write_all(b"<Types/>")?;
        writer.start_file(primary, options)?;
        writer.write_all(b"<document/>")?;
        for i in 0..filler {
            writer.start_file(format!("word/part-{i}"), options)?;
        }
        Ok(writer.finish()?.into_inner())
    };
    let send = |name: &str, bytes: Vec<u8>| {
        owner.upload(stage(name), futures::stream::iter([Ok::<_, ()>(bytes)]))
    };
    let bytes = package("word/document.xml", 0)?;
    let item = send("terms.docx", bytes.clone()).await?;
    assert_eq!(
        item.media_type,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
    );
    assert!(send("false.xlsx", bytes.clone()).await.is_err());
    for (name, primary) in [
        ("crowded.docx", "word/document.xml"),
        ("crowded.pptx", "ppt/presentation.xml"),
    ] {
        assert!(send(name, package(primary, 2048)?).await.is_err());
    }
    let mut forged = bytes;
    let offset = forged
        .windows(4)
        .position(|part| part == b"PK\x01\x02")
        .unwrap();
    forged[offset + 24..offset + 28].copy_from_slice(&100_000_000_u32.to_le_bytes());
    assert!(send("expanded.docx", forged).await.is_err());
    Ok(())
}

#[tokio::test]
async fn text_processor_publishes_only_the_claimed_revision_to_bot_scoped_bm25() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let store = Store::open(file.path())?;
    let owner = store.knowledge_index(store.create_bot("Owner".into()).await?.id);
    let other = store.knowledge_index(store.create_bot("Other".into()).await?.id);
    let id = Uuid::new_v4();
    owner
        .add(NewDocument {
            id,
            title: "/private/work/Instructions".into(),
            kind: "file".into(),
            caption: None,
            source_uri: Some(
                "https://reader:secret@docs.example/path/key?signature=private".into(),
            ),
            source: DocumentSource::WorkspaceLink {
                root_id: "root".into(),
                relative_path: "manual.md".into(),
                authorized_at: 1,
            },
            parse_status: ParseStatus::Pending,
            parser_version: TEXT_PARSER_VERSION.into(),
        })
        .await?;
    let result = owner
        .parse_next_text(|doc| async move {
            assert_eq!(doc.id, id);
            Ok(include_bytes!("markdown/fixtures/manual.md").to_vec())
        })
        .await?;
    assert_eq!(result, JobProgress::Published(3));
    let (revision, doc) = owner.document(id).await?.unwrap();
    assert_eq!(revision, 3);
    assert_eq!(doc.parse_status, ParseStatus::Ready);
    assert_eq!(doc.parser_version.as_deref(), Some(TEXT_PARSER_VERSION));
    assert_eq!(doc.chunker_version.as_deref(), Some("markdown-v1:384:50"));
    for query in ["订单", "查一下FOB-782-Q的进度", "packing"] {
        let page = owner.search(query, 10).await?;
        assert_eq!(page.documents.len(), 1, "body query {query}");
        assert_eq!(page.documents[0].id, id);
        assert_eq!(page.library_revision, revision);
        let hits = owner.search_chunks(query, 10).await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].document_id, id);
        assert_eq!(hits[0].chunk_index, 1);
        assert_eq!(hits[0].section_path.as_deref(), Some("Warehouse > Packing"));
        assert_eq!(
            hits[0].extraction_method,
            markdown::ExtractionMethod::Parser
        );
        assert!(hits[0].text.contains("Verify seal"));
        assert!(other.search_chunks(query, 10).await?.is_empty());
    }
    let evidence = LibraryEvidence::default();
    let output = owner
        .search_evidence("Instructions", LibraryFilter::All, &evidence)
        .await?;
    let metadata = &output["hits"][0];
    assert_eq!(metadata["title"], "Instructions");
    assert!(metadata["chunk_index"].is_null());
    assert!(metadata.get("citation").is_none());
    let packing = ReadTarget::Section("Warehouse > Packing".into());
    let page = owner
        .read_chunks(id, Some(doc.document_revision), packing)
        .await?
        .unwrap();
    assert_eq!(page.chunks.len(), 1);
    assert_eq!(metadata["source_uri"], "https://docs.example");
    assert!(!output.to_string().contains("private"));
    assert!(page.chunks[0].text.contains("Verify seal"));
    let around = owner
        .read_chunks(id, None, ReadTarget::Chunk(1))
        .await?
        .unwrap();
    assert_eq!(around.chunks[0].chunk_index, 0);
    assert!(around.chunks.len() >= 2);
    assert!(
        other
            .read_chunks(id, None, ReadTarget::Start)
            .await?
            .is_none()
    );
    assert!(
        owner
            .read_chunks(id, Some(999), ReadTarget::Start)
            .await?
            .is_none()
    );
    assert!(
        owner
            .read_chunks(id, None, ReadTarget::Chunk(99))
            .await?
            .is_none()
    );
    for state in [
        "authorization_revoked = 1",
        "authorization_revoked = 0, source_status = 'disconnected'",
    ] {
        store
            .with_library(owner.bot, move |db, _, _| {
                db.execute(
                    &format!("UPDATE documents SET {state} WHERE document_id = ?1"),
                    [id.as_bytes()],
                )?;
                Ok(())
            })
            .await?;
        assert!(
            owner
                .read_chunks(id, None, ReadTarget::Start)
                .await?
                .is_none()
        );
        let (_, metadata) = owner.document(id).await?.unwrap();
        assert_eq!(metadata.source_status, "disconnected");
        assert!(owner.search_hits("Instructions", 5).await?.hits.is_empty());
    }
    store
        .with_library(owner.bot, move |db, _, _| {
            db.execute(
                "UPDATE documents SET source_status = 'available' WHERE document_id = ?1",
                [id.as_bytes()],
            )?;
            Ok(())
        })
        .await?;
    assert!(owner.search_chunks("!!!", 1).await?.is_empty());
    owner.reindex(id, TEXT_PARSER_VERSION.into(), None).await?;
    assert!(owner.search_chunks("packing", 1).await?.is_empty());
    let result = owner
        .parse_next_text(|_| async {
            owner.remove(id).await?;
            Ok(b"outdated".to_vec())
        })
        .await?;
    assert_eq!(result, JobProgress::Discarded);
    assert!(owner.search_chunks("outdated", 1).await?.is_empty());
    assert!(store.delete_bot(owner.bot).await?);
    assert!(
        owner
            .read_chunks(id, None, ReadTarget::Start)
            .await
            .is_err()
    );
    assert!(
        owner
            .search_evidence("Instructions", LibraryFilter::All, &evidence)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn persisted_csv_cells_are_returned_in_source_order() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let csv = format!(
        "district,date\n{}",
        (1..=30)
            .map(|day| format!("area{day:02},2026-04-{day:02}\n"))
            .collect::<String>()
    );
    let doc = upload_and_parse(&owner, "votes.csv", csv.into()).await?;
    let page = owner
        .read_chunks(doc.id, None, ReadTarget::Start)
        .await?
        .unwrap();
    assert!(page.chunks.len() > 1);
    for chunk in page.chunks {
        assert_eq!(
            chunk.cells.first().map(|cell| cell.value.as_str()),
            Some("district")
        );
        assert!(chunk.cells.windows(2).all(|cells| {
            (cells[0].source_span.start, cells[0].source_span.end)
                <= (cells[1].source_span.start, cells[1].source_span.end)
        }));
        assert!(
            chunk
                .cells
                .iter()
                .all(|cell| cell.source_span.end <= chunk.text.len())
        );
    }
    Ok(())
}

#[tokio::test]
async fn clipped_csv_exposes_only_fully_framed_cells_in_either_reading() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let doc =
        upload_and_parse(&owner, "sample.csv", "Region,Value\nNorth,England\n".into()).await?;
    let page = owner
        .read_chunks(doc.id, None, ReadTarget::Start)
        .await?
        .unwrap();
    let mut chunk = page.chunks.into_iter().next().unwrap();
    chunk.text.truncate(chunk.text.find("land").unwrap());
    let clipped = chunk.into_passage();
    assert!(matches!(
        clipped.evidence,
        evidence::PassageEvidence::Unverifiable
    ));
    Ok(())
}

#[tokio::test]
async fn structured_publication_rolls_back_on_second_chunk_then_retries_with_locators() -> Result<()>
{
    use markdown::{ChunkBudget, ExtractionMethod, Locator, MarkdownSection};

    let (_dir, home, owner) = private_library().await?;
    let store = &owner.store;
    let id = upload(&owner, ParseStatus::Pending).await?;
    let prepare = |_| async {
        prepare_markdown(
            [
                MarkdownSection {
                    markdown: "Orchid stock held at the eastern depot for overseas shipping".into(),
                    section_path: Some("Scan".into()),
                    locator: Locator::Page(7),
                    extraction_method: ExtractionMethod::OsOcr,
                    structured_evidence: markdown::StructuredEvidence::Plain,
                },
                MarkdownSection {
                    markdown: "Orchid orchid orchid".into(),
                    section_path: None,
                    locator: Locator::Sheet {
                        name: "Garden".into(),
                        row_start: 3,
                        row_end: 11,
                    },
                    extraction_method: ExtractionMethod::Parser,
                    structured_evidence: markdown::StructuredEvidence::Plain,
                },
            ],
            ChunkBudget::default(),
        )
    };
    store
        .with_library(owner.bot, |db, _, _| {
            db.execute_batch(
                "CREATE TRIGGER interrupt BEFORE INSERT ON document_chunks
            WHEN NEW.chunk_index = 1 BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
            )?;
            Ok(())
        })
        .await?;
    assert!(
        owner
            .run_next(Stage::Parse, "pdf-v1", prepare)
            .await
            .is_err()
    );
    assert!(owner.search_chunks("orchid", 2).await?.is_empty());
    let (revision, doc) = owner.document(id).await?.unwrap();
    assert_eq!(revision, 2);
    assert_eq!(doc.parse_status, ParseStatus::Running);
    assert_eq!(doc.chunker_version, None);
    store
        .with_library(owner.bot, |db, _, _| {
            Ok(db.execute_batch("DROP TRIGGER interrupt")?)
        })
        .await?;
    store.recover_library_jobs().await?;
    owner.run_next(Stage::Parse, "pdf-v1", prepare).await?;
    let hits = owner.search_chunks("orchid", 2).await?;
    assert_eq!(hits.len(), 2);
    assert!(hits[0].rank < hits[1].rank);
    assert_eq!(hits[0].sheet.as_deref(), Some("Garden"));
    assert_eq!((hits[0].row_start, hits[0].row_end), (Some(3), Some(11)));
    assert_eq!(hits[1].page_number, Some(7));
    assert_eq!(hits[1].extraction_method, ExtractionMethod::OsOcr);
    let evidence = LibraryEvidence::default();
    let read = owner
        .read_evidence(id, None, ReadTarget::Start, &evidence)
        .await?
        .unwrap();
    let pages = &read["chunks"];
    let scan = pages[0]["citation"].as_str().unwrap();
    let sheet = pages[1]["citation"].as_str().unwrap();
    let publish = async |evidence, attachments| -> Result<serde_json::Value> {
        let mut reply = crate::store::Reply::from(format!("East{scan} and garden{sheet}"));
        reply.parts.evidence = evidence;
        reply.parts.attachments = attachments;
        let (event, _) = store
            .commit_reply(owner.bot, Uuid::new_v4(), reply, None, Default::default())
            .await?;
        Ok(serde_json::from_str(&event.data)?)
    };
    let workspace = home.directory().open_dir("workspace")?;
    workspace.write("summary.txt", b"East and garden")?;
    let file = owner
        .stage_workspace_file(workspace, "summary.txt".into())
        .await?;
    let committed = publish(evidence.clone(), vec![file]).await?;
    assert_eq!(committed["attachments"][0]["name"], "summary.txt");
    let citations = &committed["citations"];
    assert_eq!(citations[0]["locator"]["pageNumber"], 7);
    assert_eq!(citations[1]["locator"]["sheet"], "Garden");
    assert_eq!(citations[1]["locator"]["rowStart"], 3);
    assert_eq!(citations[1]["locator"]["rowEnd"], 11);
    let mut locator: metheus_protocol::library::LibraryLocator =
        serde_json::from_value(citations[1]["locator"].clone())?;
    assert_eq!(
        owner
            .preview_text(id, 1, Some(locator.clone()))
            .await?
            .as_deref(),
        Some("Orchid orchid orchid")
    );
    locator.row_end = Some(12);
    assert!(owner.preview_text(id, 1, Some(locator)).await?.is_none());
    owner.reindex(id, "pdf-v1".into(), None).await?;
    owner.run_next(Stage::Parse, "pdf-v1", prepare).await?;
    assert!(
        publish(evidence.clone(), Vec::new())
            .await?
            .get("citations")
            .is_none()
    );
    let current = LibraryEvidence::default();
    let fresh = owner
        .read_evidence(id, None, ReadTarget::Start, &current)
        .await?
        .unwrap();
    let mut removed = crate::store::Reply::from(format!(
        "East{}",
        fresh["chunks"][0]["citation"].as_str().unwrap()
    ));
    removed.parts.evidence = current;
    owner.remove(id).await?;
    assert!(
        owner
            .read_chunks(id, None, ReadTarget::Start)
            .await?
            .is_none()
    );
    let (event, _) = store
        .commit_reply(owner.bot, Uuid::new_v4(), removed, None, Default::default())
        .await?;
    assert!(!event.data.contains("citations"));
    assert!(owner.search_chunks("orchid", 2).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn deleted_bots_keep_worker_slots_until_blocking_parsers_return() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let store = &owner.store;
    let other = store.knowledge_index(store.create_bot("Other".into()).await?.id);
    upload(&other, ParseStatus::NeedsOcr).await?;
    let mut workers = Vec::new();
    let mut parsers = Vec::new();
    for _ in 0..WORKER_LIMIT {
        let doc = upload_and_parse(&owner, "notes.txt", b"Private notes".to_vec()).await?;
        owner
            .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
            .await?;
        let index = owner.clone();
        let (started, running) = oneshot::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        workers.push(tokio::spawn(async move {
            index
                .run_blocking_parser(TEXT_PARSER_VERSION, move |doc, bytes, budget| {
                    started.send(()).unwrap();
                    paused.recv_timeout(DEADLINE)?;
                    chunks::prepare_text(doc.filename.as_deref().unwrap(), bytes, budget)
                })
                .await
        }));
        timeout(DEADLINE, running).await??;
        parsers.push(resume);
    }

    assert!(timeout(DEADLINE, store.delete_bot(owner.bot)).await??);
    for worker in workers {
        assert_eq!(timeout(DEADLINE, worker).await???, JobProgress::Discarded);
    }
    assert_eq!(store.library_workers.available_permits(), 0);
    let mut next =
        std::pin::pin!(other.run_next(Stage::Ocr, "pdf-v1", |_| async { Ok(IndexResult::Ready) }));
    assert!(futures::poll!(&mut next).is_pending());
    parsers.pop().unwrap().send(())?;
    assert!(matches!(
        timeout(DEADLINE, next).await??,
        JobProgress::Published(_)
    ));
    for resume in parsers {
        resume.send(())?;
    }
    let _all = timeout(
        DEADLINE,
        store.library_workers.acquire_many(WORKER_LIMIT as u32),
    )
    .await??;
    assert!(owner.search_chunks("Private", 1).await.is_err());
    Ok(())
}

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
    check_late_results(Stage::Parse, ParseStatus::Pending, IndexResult::Prepared).await?;
    check_late_results(Stage::Ocr, ParseStatus::NeedsOcr, IndexResult::Prepared).await?;
    check_late_results(
        Stage::Ocr,
        ParseStatus::NeedsOcr,
        IndexResult::PreparedNeedsOcr,
    )
    .await
}

async fn check_late_results(
    stage: Stage,
    initial: ParseStatus,
    publication: fn(PreparedIndex) -> IndexResult,
) -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let store = &owner.store;
    for action in ["reindex", "remove", "delete_bot"] {
        let id = upload(&owner, initial).await?;
        let index = owner.clone();
        let (started, paused) = oneshot::channel();
        let (resume, resumed) = oneshot::channel();
        let worker = tokio::spawn(async move {
            index
                .run_next(stage, "pdf-v1", |document| async move {
                    started.send(document.id).unwrap();
                    let _ = resumed.await;
                    chunks::prepare_chunks(
                        [markdown::MarkdownSection {
                            markdown: "obsolete".into(),
                            section_path: None,
                            locator: markdown::Locator::Page(1),
                            extraction_method: if stage == Stage::Ocr {
                                markdown::ExtractionMethod::OsOcr
                            } else {
                                markdown::ExtractionMethod::Parser
                            },
                            structured_evidence: markdown::StructuredEvidence::Plain,
                        }],
                        markdown::ChunkBudget::default(),
                    )
                    .map(publication)
                })
                .await
        });
        let claimed = timeout(DEADLINE, paused).await??;
        let page = timeout(DEADLINE, owner.search("inventory", 1)).await??;
        if stage == Stage::Ocr {
            assert_eq!(page.documents[0].ocr_status, "running");
        } else {
            assert_eq!(page.documents[0].parse_status, ParseStatus::Running);
        }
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
        assert!(owner.search_chunks("obsolete", 1).await?.is_empty());
        let current = owner.search("inventory", 1).await?;
        assert_eq!(Some(current.library_revision), published);
        if action == "reindex" {
            assert_eq!(current.documents[0].document_revision, 2);
            assert_eq!(current.documents[0].content_hash, Some(vec![1]));
            assert_eq!(current.documents[0].parse_status, ParseStatus::Pending);
            owner.remove(id).await?;
        } else {
            assert!(current.documents.is_empty());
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
    let (_dir, _home, owner) = private_library().await?;
    let store = &owner.store;
    let other = store.knowledge_index(store.create_bot("Other".into()).await?.id);
    let mut changes = store.subscribe_library_changes();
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
    for library_revision in 1..=4 {
        assert_eq!(
            changes.try_recv()?,
            LibraryChanged {
                bot_id: owner.bot,
                library_revision
            }
        );
    }
    assert!(
        changes.is_empty(),
        "no invalidations for rollbacks or no-ops"
    );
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
