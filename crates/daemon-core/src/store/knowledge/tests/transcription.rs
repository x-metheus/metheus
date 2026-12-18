use std::sync::{Arc, Mutex};

use super::super::transcription::{Transcript, Vision, VisionLimits};
use super::*;
use crate::{
    approvals::Decision,
    settings::{ModelAdmissionSnapshot, Update},
};
use metheus_protocol::library::{TranscriptionRequest, TranscriptionSelection};

#[derive(Clone, Default)]
struct Counting(Arc<Mutex<Vec<u32>>>);

impl Vision for Counting {
    fn limits(&self, _: &ModelAdmissionSnapshot) -> Result<VisionLimits> {
        Ok(VisionLimits {
            input: 8192,
            output: 2048,
        })
    }
    async fn transcribe(
        &self,
        snapshot: &ModelAdmissionSnapshot,
        page: u32,
        png: Vec<u8>,
        output: u32,
    ) -> Result<Transcript> {
        assert_eq!(image::guess_format(&png)?, image::ImageFormat::Png);
        assert_eq!(output, 2048);
        self.0.lock().unwrap().push(page);
        if snapshot.model().id() == "alternate" {
            return Ok(Transcript {
                title: "Other report".into(),
                markdown: "NewHarbor 782".into(),
            });
        }
        Ok(Transcript {
            title: "Coastal inventory".into(),
            markdown: format!("# ZXQuay{page}\n\nBalance 599"),
        })
    }
}

async fn configure(library: &BotLibrary, model: &str) -> Result<()> {
    let update = serde_json::from_value(
        serde_json::json!({"provider":"openai", "model":model, "apiKey":"offline"}),
    )?;
    assert!(matches!(
        library
            .store
            .update_settings(update, Default::default())
            .await?,
        Update::Saved(_)
    ));
    Ok(())
}

fn request(doc: &Document) -> TranscriptionRequest {
    TranscriptionRequest {
        document_revision: doc.document_revision,
        selection: TranscriptionSelection::First,
        max_tokens: None,
    }
}

async fn decide(library: &BotLibrary, id: Uuid, choice: Decision) -> Result<()> {
    timeout(DEADLINE, async {
        loop {
            for approval in library.transcription_status(id).await?.active_requests {
                if library
                    .store
                    .resolve_approval(library.bot, approval, choice, None)
                    .await?
                {
                    return Ok(());
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await?
}

async fn approve(
    library: &BotLibrary,
    doc: &Document,
    pages: Vec<u32>,
    provider: &impl Vision,
) -> Result<Vec<u32>> {
    let mut scope = request(doc);
    scope.selection = TranscriptionSelection::Pages(pages);
    let (run, decision) = tokio::join!(
        library.request_transcription(doc.id, scope, provider),
        decide(library, doc.id, Decision::Approve)
    );
    decision?;
    Ok(run?.completed_pages)
}

struct Paused {
    provider: Counting,
    page: u32,
    started: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}
impl Paused {
    fn new(page: u32) -> Self {
        Self {
            provider: Counting::default(),
            page,
            started: Default::default(),
            resume: Default::default(),
        }
    }
}
impl Vision for Paused {
    fn limits(&self, model: &ModelAdmissionSnapshot) -> Result<VisionLimits> {
        self.provider.limits(model)
    }
    async fn transcribe(
        &self,
        model: &ModelAdmissionSnapshot,
        page: u32,
        png: Vec<u8>,
        output: u32,
    ) -> Result<Transcript> {
        let result = self.provider.transcribe(model, page, png, output).await?;
        if self.page == page {
            self.started.notify_one();
            self.resume.notified().await;
        }
        Ok(result)
    }
}

#[tokio::test]
async fn approved_transcription_can_fill_a_blank_scan_after_partial_local_ocr() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    let mut requests = ocr::controlled_ocr(&mut owner);
    configure(&owner, "gpt-4o").await?;
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    for text in ["HarborOCR", ""] {
        timeout(DEADLINE, requests.recv())
            .await?
            .unwrap()
            .send(text.into())?;
    }
    let doc = ocr::wait_for_ocr(&owner, doc.id, "ready").await?;
    assert_eq!(doc.parse_status, ParseStatus::NeedsOcr);
    let provider = Counting::default();
    assert_eq!(approve(&owner, &doc, vec![5], &provider).await?, [5]);
    assert_eq!(*provider.0.lock().unwrap(), [5]);
    assert_eq!(
        owner.search_chunks("HarborOCR", 1).await?[0].page_number,
        Some(2)
    );
    assert_eq!(
        owner.search_chunks("ZXQuay5", 1).await?[0].page_number,
        Some(5)
    );
    assert_eq!(
        owner.document(doc.id).await?.unwrap().1.parse_status,
        ParseStatus::Ready
    );
    Ok(())
}

#[tokio::test]
async fn approved_overlaps_share_inflight_pages_and_retain_parser_and_ocr() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    owner.store.library_ocr = Some(Arc::new(|_| Ok("HarborOCR".into())));
    configure(&owner, "gpt-4o").await?;
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    let doc = ocr::wait_for_ocr(&owner, doc.id, "ready").await?;
    let slow = Paused::new(1);
    let second = owner.store.knowledge_index(owner.bot);
    let peer = async {
        timeout(DEADLINE, slow.started.notified()).await?;
        let mut scope = request(&doc);
        scope.selection = TranscriptionSelection::Pages(vec![1, 3, 4, 5, 6]);
        let confirm = async {
            decide(&second, doc.id, Decision::Approve).await?;
            slow.resume.notify_one();
            anyhow::Ok(())
        };
        let (run, approved) =
            tokio::join!(second.request_transcription(doc.id, scope, &slow), confirm);
        approved?;
        run
    };
    let (first, second) = timeout(Duration::from_secs(45), async {
        tokio::join!(approve(&owner, &doc, (1..=5).collect(), &slow), peer)
    })
    .await?;
    first?;
    assert_eq!(second?.completed_pages, vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(*slow.provider.0.lock().unwrap(), vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(owner.search_chunks("HarborOCR", 6).await?.len(), 2);
    assert_eq!(owner.search_chunks("采购合同", 6).await?.len(), 1);
    assert!(
        owner
            .pdf_pages(doc.id, 1)
            .await?
            .iter()
            .all(|p| p.extraction_method == Some(markdown::ExtractionMethod::Vlm))
    );
    Ok(())
}

#[tokio::test]
async fn a_replacement_request_can_stop_after_publishing_its_first_page() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    configure(&owner, "gpt-4o").await?;
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    let doc = ocr::wait_for_ocr(&owner, doc.id, "unavailable").await?;
    let first = Counting::default();
    approve(&owner, &doc, vec![1, 2, 3], &first).await?;
    assert_eq!(*first.0.lock().unwrap(), [1, 2, 3]);
    configure(&owner, "alternate").await?;
    let replacement = Paused::new(2);
    let interrupt = async {
        timeout(Duration::from_secs(20), replacement.started.notified()).await?;
        let status = owner.transcription_status(doc.id).await?;
        assert_eq!(status.document_revision, doc.document_revision + 1);
        assert_eq!(status.completed_pages, [1, 2, 3]);
        assert_eq!(status.active_requests.len(), 1);
        assert!(
            owner
                .cancel_transcription(doc.id, status.active_requests[0])
                .await?
        );
        anyhow::Ok(())
    };
    let (run, cancel) = tokio::join!(
        approve(&owner, &doc, vec![1, 2, 3], &replacement),
        interrupt
    );
    cancel?;
    assert!(run.is_err());
    assert_eq!(*replacement.provider.0.lock().unwrap(), [1, 2]);
    assert!(
        owner
            .transcription_plan(doc.id, request(&doc), &replacement)
            .await
            .is_err()
    );
    let current = owner.document(doc.id).await?.unwrap().1;
    let plan = owner
        .transcription_plan(doc.id, request(&current), &replacement)
        .await?;
    assert_eq!(plan.cached_pages, [1]);
    assert_eq!(plan.send_pages, [2, 3]);
    assert_eq!(plan.retry_pages, [2]);
    Ok(())
}

#[tokio::test]
async fn cancellation_keeps_commits_and_reservations_across_restart_and_requires_fresh_consent()
-> Result<()> {
    use crate::store::{schema, vault};
    let (_dir, home, owner) = private_library().await?;
    configure(&owner, "gpt-4o").await?;
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    let doc = ocr::wait_for_ocr(&owner, doc.id, "unavailable").await?;
    let slow = Paused::new(2);
    let interrupt = async {
        timeout(Duration::from_secs(20), slow.started.notified()).await?;
        let status = owner.transcription_status(doc.id).await?;
        assert_eq!(status.completed_pages, vec![1]);
        assert!(
            owner
                .cancel_transcription(doc.id, status.active_requests[0])
                .await?
        );
        anyhow::Ok(())
    };
    let (run, cancel) = tokio::join!(approve(&owner, &doc, vec![1, 2, 3], &slow), interrupt);
    cancel?;
    assert!(run.is_err());
    let bot = owner.bot;
    drop(owner);
    let knowledge = home.path().join("knowledge.db");
    let store = Store::recover_on_startup(
        schema::open(&home.path().join("metheus.sqlite3"))?,
        schema::open_knowledge(&knowledge)?,
        vault::KeySource::Fixture,
    )?;
    store.recover_library_deletions(&home).await?;
    store.recover_library_jobs().await?;
    let owner = store.knowledge_index(bot);
    let plan = owner
        .transcription_plan(doc.id, request(&doc), &slow.provider)
        .await?;
    assert_eq!(plan.cached_pages, vec![1]);
    assert_eq!(plan.send_pages, vec![2, 3]);
    assert_eq!(plan.retry_pages, vec![2]);
    assert_eq!(*slow.provider.0.lock().unwrap(), vec![1, 2]);
    assert_eq!(
        approve(&owner, &doc, vec![1, 2, 3], &slow.provider).await?,
        vec![1, 2, 3]
    );
    assert_eq!(*slow.provider.0.lock().unwrap(), vec![1, 2, 2, 3]);
    let contains = |marker: &[u8]| -> Result<bool> {
        Ok(std::fs::read(&knowledge)?
            .windows(marker.len())
            .any(|w| w == marker))
    };
    assert!(contains(b"ZXQuay1")?);
    store.delete_bot(bot).await?;
    assert!(!contains(b"ZXQuay1")? && !contains(b"Coastal inventory")?);
    assert!(owner.transcription_status(doc.id).await.is_err());
    Ok(())
}

async fn image(owner: &BotLibrary) -> Result<Document> {
    let id = ocr::upload_image(owner, ocr::screenshot()?).await?;
    ocr::wait_for_ocr(owner, id, "unavailable").await
}

#[tokio::test]
async fn transcribed_chat_upload_keeps_its_original_source_and_send_after_restart() -> Result<()> {
    use crate::attachments::Submission;
    use crate::recall::{LookupScope, RecallScope};
    use crate::store::{Admission, History, MessageInput, Reply};
    use serde_json::json;

    let (_dir, mut home, mut owner) = private_library().await?;
    owner.store.library_ocr = Some(Arc::new(|_| Ok("PrivateRaster".into())));
    configure(&owner, "original").await?;
    let bot = owner.bot;
    let reader = owner.store.create_bot("Reader".into()).await?.id;
    let upload = owner
        .upload(
            stage("North47.png"),
            futures::stream::iter([Ok::<_, ()>(ocr::screenshot()?)]),
        )
        .await?;
    let input = MessageInput::Text {
        request_id: Some(Uuid::new_v4()),
        text: "Please check this confidential receipt".into(),
        submissions: vec![Submission::Reference {
            id: upload.asset_id,
        }],
    };
    let Admission::Accepted { message_id, .. } = owner
        .store
        .accept_message(bot, input, None, History::Live)
        .await?
    else {
        anyhow::bail!("chat upload was not accepted");
    };
    let id = owner.search("North47", 1).await?.documents[0].id;
    let doc = ocr::wait_for_ocr(&owner, id, "ready").await?;
    approve(&owner, &doc, vec![1], &Counting::default()).await?;
    drop(owner);

    let store = open_private_store(&mut home).await?;
    let scope = RecallScope {
        bot_id: reader,
        through: message_id,
    };
    let evidence = LibraryEvidence::default();
    let find = |q| store.search_library_provenance(scope, q, LibraryFilter::All, &evidence);
    let found = find("NORTH47.png").await?;
    let hit = &found["hits"][0];
    assert_eq!(hit["document_id"], json!(id));
    assert_eq!(hit["bot_id"], json!(bot));
    assert_eq!(hit["bot_name"], "Owner");
    assert_eq!(hit["title"], "Coastal inventory");
    assert_eq!(hit["locator"], "North47.png");
    assert_eq!(hit["source_message_ids"], json!([message_id]));
    let send = store
        .recall_message_context(scope, LookupScope::SourceBot, message_id, 0)
        .await?;
    let send = serde_json::to_value(send)?;
    assert_eq!(
        hit["source_message_created_at"],
        json!([send[0]["created_at"]])
    );
    assert_eq!(send[0]["attachments"][0]["id"], json!(id));
    assert_eq!(
        find("Coastal inventory").await?["hits"][0]["locator"],
        "Coastal inventory"
    );
    for private in ["confidential", "PrivateRaster", "ZXQuay1"] {
        assert_eq!(find(private).await?, json!({"hits": []}));
        assert!(!found.to_string().contains(private));
    }
    let mut reply = Reply::from(format!(
        "Sent to Owner.{}",
        hit["source_link"].as_str().unwrap()
    ));
    reply.parts.evidence = evidence;
    let (event, message) = store
        .commit_reply(reader, Uuid::new_v4(), reply, None, Default::default())
        .await?;
    let saved: serde_json::Value = serde_json::from_str(&event.data)?;
    let link: metheus_protocol::library::SourceLink =
        serde_json::from_value(saved["sourceLinks"][0].clone())?;
    assert_eq!(link.bot_id, bot);
    assert_eq!(link.message_id, Some(message_id));
    drop(store);
    let store = open_private_store(&mut home).await?;
    assert_eq!(
        store.resolve_source_link(reader, message, link.id).await?,
        Some(link)
    );
    Ok(())
}

#[tokio::test]
async fn source_titles_rank_exact_matches_and_never_restore_a_withdrawn_upload_name() -> Result<()>
{
    use crate::recall::RecallScope;
    use serde_json::json;

    let (_dir, _home, owner) = private_library().await?;
    let scope = RecallScope {
        bot_id: owner.store.create_bot("Reader".into()).await?.id,
        through: i64::MAX,
    };
    let evidence = LibraryEvidence::default();
    let find = |q| {
        owner
            .store
            .search_library_provenance(scope, q, LibraryFilter::All, &evidence)
    };
    let exact = upload_and_parse(&owner, "exact.md", b"Private".to_vec()).await?;
    owner
        .update_metadata(exact.id, "snapshot.png".into(), None, None)
        .await?;
    let doc = image(&owner).await?;
    let provider = Counting::default();
    configure(&owner, "original").await?;
    approve(&owner, &doc, vec![1], &provider).await?;
    configure(&owner, "alternate").await?;
    approve(&owner, &doc, vec![1], &provider).await?;
    let partial = upload_and_parse(&owner, "another-snapshot.png.md", b"Private".to_vec()).await?;
    let page = find("SNAPSHOT.PNG").await?;
    let ids: Vec<_> = page["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| &hit["document_id"])
        .collect();
    assert_eq!(json!(ids), json!([exact.id, doc.id, partial.id]));
    assert_eq!(page["hits"][1]["title"], "Other report");
    assert_eq!(page["hits"][1]["locator"], "snapshot.png");
    for hidden in ["Coastal inventory", "exact.md", "Private"] {
        assert_eq!(find(hidden).await?, json!({"hits": []}));
    }
    owner
        .update_metadata(doc.id, "/Hidden/Shared.png".into(), None, None)
        .await?;
    assert_eq!(find("Hidden").await?, json!({"hits": []}));
    assert_eq!(find("Shared").await?["hits"][0]["title"], "Shared.png");
    assert_eq!(
        find("snapshot.png").await?["hits"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn workspace_link_cannot_reuse_private_transcription_before_or_after_revocation() -> Result<()>
{
    let (dir, _home, owner) = private_library().await?;
    let fake = Counting::default();
    configure(&owner, "original").await?;
    let private = image(&owner).await?;
    approve(&owner, &private, vec![1], &fake).await?;

    let root = dir.path().canonicalize()?.join("linked");
    std::fs::create_dir(&root)?;
    std::fs::write(root.join("same.png"), ocr::screenshot()?)?;
    owner
        .store
        .bind_library_workspace(Some(root.clone()))
        .await?;
    owner.store.recover_library_jobs().await?;
    let revision = owner.store.approval_context(owner.bot, None).await?.0;
    let (id, _) = owner
        .link_workspace(
            metheus_private_fs::open_absolute_dir(&root)?,
            "same.png".into(),
            crate::approvals::Authorization::WorkspaceLink(revision),
        )
        .await?;
    let linked = ocr::wait_for_ocr(&owner, id, "unavailable").await?;
    assert_eq!(linked.content_hash, private.content_hash);
    for revoked in [false, true] {
        if revoked {
            assert!(owner.revoke_workspace_link(id).await?.is_some());
        }
        assert!(owner.transcription_status(id).await.is_err());
        assert!(
            owner
                .transcription_plan(id, request(&linked), &fake)
                .await
                .is_err()
        );
        assert!(
            owner
                .request_transcription(id, request(&linked), &fake)
                .await
                .is_err()
        );
    }
    assert_eq!(owner.search_chunks("ZXQuay1", 5).await?.len(), 1);
    assert_eq!(*fake.0.lock().unwrap(), vec![1]);
    Ok(())
}

#[tokio::test]
async fn model_switch_and_same_content_require_ownership_and_reuse_only_this_bots_cache()
-> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let fake = Counting::default();
    configure(&owner, "original").await?;
    let doc = image(&owner).await?;
    let other = owner
        .store
        .knowledge_index(owner.store.create_bot("Other".into()).await?.id);
    assert!(
        other
            .transcription_plan(doc.id, request(&doc), &fake)
            .await
            .is_err()
    );
    approve(&owner, &doc, vec![1], &fake).await?;
    let copy = image(&owner).await?;
    approve(&owner, &copy, vec![1], &fake).await?;
    assert_eq!(owner.search_chunks("ZXQuay1", 5).await?.len(), 2);
    assert_eq!(fake.0.lock().unwrap().len(), 1);
    let duplicate = image(&other).await?;
    assert!(other.search_chunks("ZXQuay1", 5).await?.is_empty());
    approve(&other, &duplicate, vec![1], &fake).await?;
    assert_eq!(fake.0.lock().unwrap().len(), 2);
    configure(&owner, "alternate").await?;
    assert_eq!(owner.search_chunks("ZXQuay1", 5).await?.len(), 2);
    approve(&owner, &doc, vec![1], &fake).await?;
    assert_eq!(owner.search_chunks("ZXQuay1", 5).await?.len(), 1);
    assert_eq!(owner.search_chunks("NewHarbor", 5).await?.len(), 1);
    configure(&owner, "original").await?;
    let (_, next) = owner.document(doc.id).await?.unwrap();
    assert!(next.document_revision > doc.document_revision);
    approve(&owner, &next, vec![1], &fake).await?;
    assert!(owner.search_chunks("NewHarbor", 5).await?.is_empty());
    assert_eq!(owner.search_chunks("ZXQuay1", 5).await?.len(), 2);
    assert_eq!(fake.0.lock().unwrap().len(), 3);
    Ok(())
}

#[tokio::test]
async fn changes_while_awaiting_approval_or_provider_cannot_disclose_or_publish() -> Result<()> {
    for before_send in [true, false] {
        let (_dir, _home, owner) = private_library().await?;
        configure(&owner, "original").await?;
        let doc = image(&owner).await?;
        let slow = Paused::new(1);
        let change = async {
            if before_send {
                while owner
                    .transcription_status(doc.id)
                    .await?
                    .active_requests
                    .is_empty()
                {
                    tokio::task::yield_now().await;
                }
                configure(&owner, "alternate").await?;
            }
            decide(&owner, doc.id, Decision::Approve).await?;
            if !before_send {
                slow.started.notified().await;
                owner.reindex(doc.id, "image-v1".into(), None).await?;
                slow.resume.notify_one();
            }
            anyhow::Ok(())
        };
        let (run, changed) = timeout(DEADLINE, async {
            tokio::join!(
                owner.request_transcription(doc.id, request(&doc), &slow),
                change
            )
        })
        .await?;
        changed?;
        assert!(run.is_err());
        assert_eq!(
            slow.provider.0.lock().unwrap().len(),
            usize::from(!before_send)
        );
        assert!(owner.search_chunks("ZXQuay1", 5).await?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn document_caps_survive_distinct_approvals_and_model_changes() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    owner.store.library_vision =
        Arc::new(super::super::transcription::Requests::with_limits(1, 10240));
    configure(&owner, "original").await?;
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    let doc = ocr::wait_for_ocr(&owner, doc.id, "unavailable").await?;
    let fake = Counting::default();
    let mut scope = request(&doc);
    assert!(
        owner
            .transcription_plan(doc.id, scope.clone(), &fake)
            .await
            .is_err()
    );
    scope.selection = TranscriptionSelection::Current(1);
    scope.max_tokens = Some(10239);
    assert!(
        owner
            .request_transcription(doc.id, scope.clone(), &fake)
            .await
            .is_err()
    );
    assert!(fake.0.lock().unwrap().is_empty());
    approve(&owner, &doc, vec![1], &fake).await?;
    scope.max_tokens = None;
    assert_eq!(
        owner
            .transcription_plan(doc.id, scope.clone(), &fake)
            .await?
            .remaining_tokens,
        0
    );
    scope.selection = TranscriptionSelection::Current(2);
    assert!(
        owner
            .transcription_plan(doc.id, scope.clone(), &fake)
            .await
            .is_err()
    );
    scope.selection = TranscriptionSelection::Current(1);
    configure(&owner, "alternate").await?;
    assert!(
        owner
            .transcription_plan(doc.id, scope, &fake)
            .await
            .is_err()
    );
    assert_eq!(*fake.0.lock().unwrap(), vec![1]);
    Ok(())
}

#[tokio::test]
async fn interrupted_provider_or_permanent_deletion_cannot_publish_or_repeat_a_paid_page()
-> Result<()> {
    struct Failure(Counting);
    impl Vision for Failure {
        fn limits(&self, model: &ModelAdmissionSnapshot) -> Result<VisionLimits> {
            self.0.limits(model)
        }
        async fn transcribe(
            &self,
            model: &ModelAdmissionSnapshot,
            page: u32,
            png: Vec<u8>,
            output: u32,
        ) -> Result<Transcript> {
            let _ = self.0.transcribe(model, page, png, output).await?;
            anyhow::bail!("connection lost after dispatch")
        }
    }
    let (_dir, _home, owner) = private_library().await?;
    configure(&owner, "original").await?;
    let doc = image(&owner).await?;
    let failed = Failure(Counting::default());
    let before = owner
        .transcription_plan(doc.id, request(&doc), &failed)
        .await?;
    assert!(approve(&owner, &doc, vec![1], &failed).await.is_err());
    let after = owner
        .transcription_plan(doc.id, request(&doc), &failed)
        .await?;
    assert_eq!(after.remaining_tokens, before.remaining_tokens - 10240);
    assert_eq!(after.retry_pages, vec![1]);
    assert_eq!(*failed.0.0.lock().unwrap(), vec![1]);
    assert!(owner.search_chunks("ZXQuay1", 1).await?.is_empty());
    let slow = Paused::new(1);
    let delete = async {
        slow.started.notified().await;
        owner.store.delete_bot(owner.bot).await
    };
    let (run, deleted) = timeout(DEADLINE, async {
        tokio::join!(approve(&owner, &doc, vec![1], &slow), delete)
    })
    .await?;
    assert!(deleted? && run.is_err());
    assert!(owner.transcription_status(doc.id).await.is_err());
    Ok(())
}

#[tokio::test]
async fn manual_transcription_requires_consent_and_publishes_cached_visual_evidence() -> Result<()>
{
    let (_dir, _home, owner) = private_library().await?;
    configure(&owner, "gpt-4o").await?;
    let provider = Counting::default();
    let doc = upload_pdf(&owner, "scan.pdf").await?;
    let doc = ocr::wait_for_ocr(&owner, doc.id, "unavailable").await?;
    let plan = owner
        .transcription_plan(doc.id, request(&doc), &provider)
        .await?;
    assert_eq!(plan.send_pages, vec![1]);
    assert_eq!(plan.max_tokens, 10240);
    assert!(provider.0.lock().unwrap().is_empty());
    let run = || owner.request_transcription(doc.id, request(&doc), &provider);
    let (denied, decision) = tokio::join!(run(), decide(&owner, doc.id, Decision::Deny));
    decision?;
    assert!(denied.is_err());
    assert!(provider.0.lock().unwrap().is_empty());
    let (completed, decision) = tokio::join!(run(), decide(&owner, doc.id, Decision::Approve));
    decision?;
    assert_eq!(completed?.completed_pages, vec![1]);
    let hits = owner.search_chunks("ZXQuay1", 3).await?;
    assert_eq!(hits[0].extraction_method, markdown::ExtractionMethod::Vlm);
    assert_eq!(hits[0].page_number, Some(1));
    let doc = owner.search("Coastal", 1).await?.documents.remove(0);
    assert_eq!(doc.title, "Coastal inventory");
    let plan = owner
        .transcription_plan(doc.id, request(&doc), &provider)
        .await?;
    assert_eq!(plan.max_tokens, 0);
    let mut next = owner.clone();
    next.store = next.store.with_library_embeddings(ocr::SmallModel);
    tokio::select! {
        result = next.store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
        result = timeout(DEADLINE, async {
            loop {
                let current = next.document(doc.id).await?.unwrap().1;
                if current.embed_status == "ready" {
                    assert_eq!(current.document_revision, doc.document_revision + 1);
                    assert_eq!(next.pdf_pages(doc.id, current.document_revision).await?[0].extraction_method, Some(markdown::ExtractionMethod::Vlm));
                    assert_eq!(next.transcription_status(doc.id).await?.completed_pages, vec![1]);
                    assert_eq!(next.transcription_plan(doc.id, request(&current), &provider).await?.max_tokens, 0);
                    break Ok::<_, anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        }) => result??,
    }
    assert_eq!(*provider.0.lock().unwrap(), vec![1]);
    Ok(())
}
