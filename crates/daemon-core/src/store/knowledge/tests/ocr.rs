use futures::future::BoxFuture;

use super::*;

pub(super) async fn upload_image(owner: &BotLibrary, png: Vec<u8>) -> Result<Uuid> {
    let mut upload = stage("snapshot.png");
    upload.target = metheus_protocol::library::UploadTarget::Library;
    let receipt = owner
        .upload(upload, futures::stream::iter([Ok::<_, ()>(png)]))
        .await?;
    Ok(receipt.document_id.unwrap())
}

pub(super) fn screenshot() -> Result<Vec<u8>> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(80, 60).write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

pub(super) async fn wait_for_ocr(owner: &BotLibrary, id: Uuid, expected: &str) -> Result<Document> {
    // Native recognition can take several seconds on a cold runner.
    timeout(Duration::from_secs(30), async {
        // Subscribe before reading so a commit during the read also wakes us.
        let mut changes = owner.store.subscribe_library_changes();
        loop {
            let (_, doc) = owner.document(id).await?.unwrap();
            if doc.ocr_status == expected {
                return Ok(doc);
            }
            changes.recv().await?;
        }
    })
    .await?
}

#[tokio::test]
async fn unavailable_host_preserves_image_metadata_and_original() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let png = screenshot()?;
    let id = upload_image(&owner, png.clone()).await?;
    owner
        .update_metadata(id, "snapshot".into(), Some("报销说明".into()), None)
        .await?;
    let doc = wait_for_ocr(&owner, id, "unavailable").await?;
    assert_eq!(doc.parse_status, ParseStatus::NeedsOcr);
    assert_eq!(owner.search("报销说明", 1).await?.documents[0].id, id);
    assert_eq!(
        owner.asset(doc.asset_id.unwrap()).await?.unwrap().content,
        png
    );
    Ok(())
}

#[tokio::test]
async fn screenshot_ocr_is_searchable_and_scoped_to_the_upload() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    owner.store.library_ocr = Some(std::sync::Arc::new(|bytes| {
        assert_eq!(image::guess_format(bytes)?, image::ImageFormat::Png);
        Ok("提交订单 票據 Harbor".into())
    }));
    let id = upload_image(&owner, screenshot()?).await?;
    let doc = wait_for_ocr(&owner, id, "ready").await?;
    assert_eq!(doc.parse_status, ParseStatus::Ready);
    assert_eq!(owner.search("票據", 1).await?.documents[0].id, id);
    let hits = owner.search_chunks("Harbor", 1).await?;
    assert_eq!(hits[0].document_id, id);
    assert_eq!(hits[0].page_number, None);
    assert_eq!(hits[0].extraction_method, markdown::ExtractionMethod::OsOcr);
    let other = owner
        .store
        .knowledge_index(owner.store.create_bot("Other".into()).await?.id);
    assert!(other.search_chunks("提交订单", 1).await?.is_empty());
    Ok(())
}

/// Block a native call without holding the Store. Each response permits one more page.
pub(super) fn controlled_ocr(
    owner: &mut BotLibrary,
) -> tokio::sync::mpsc::UnboundedReceiver<std::sync::mpsc::Sender<String>> {
    let (started, requests) = tokio::sync::mpsc::unbounded_channel();
    owner.store.library_ocr = Some(std::sync::Arc::new(move |bytes| {
        assert_eq!(image::guess_format(bytes)?, image::ImageFormat::Png);
        let (send, receive) = std::sync::mpsc::channel();
        started.send(send)?;
        Ok(receive.recv_timeout(DEADLINE)?)
    }));
    requests
}

#[tokio::test]
async fn late_image_ocr_cannot_replace_a_retry_or_resurrect_a_deleted_bot() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    let mut requests = controlled_ocr(&mut owner);
    let id = upload_image(&owner, screenshot()?).await?;
    let first = timeout(DEADLINE, requests.recv()).await?.unwrap();
    owner.reindex(id, "image-v1".into(), None).await?;
    owner.dispatch_private([id]);
    let retry = timeout(DEADLINE, requests.recv()).await?.unwrap();
    first.send("Superseded".into())?;
    retry.send("Corrected".into())?;
    assert_eq!(
        wait_for_ocr(&owner, id, "ready").await?.document_revision,
        2
    );
    assert_eq!(
        owner.search_chunks("Corrected", 1).await?[0].document_id,
        id
    );
    assert!(owner.search_chunks("Superseded", 1).await?.is_empty());

    upload_image(&owner, screenshot()?).await?;
    let late = timeout(DEADLINE, requests.recv()).await?.unwrap();
    assert!(owner.store.delete_bot(owner.bot).await?);
    late.send("Erased".into())?;
    assert!(owner.search_chunks("Erased", 1).await.is_err());
    Ok(())
}

/// Holding the call counter delays the first response until the test is ready.
fn scripted_ocr<const N: usize>(
    owner: &mut BotLibrary,
    responses: [&'static str; N],
) -> std::sync::Arc<tokio::sync::Mutex<usize>> {
    let calls = std::sync::Arc::new(tokio::sync::Mutex::new(0));
    let count = calls.clone();
    owner.store.library_ocr = Some(std::sync::Arc::new(move |bytes| {
        let mut count = count.blocking_lock();
        let index = *count;
        *count += 1;
        assert_eq!(image::guess_format(bytes)?, image::ImageFormat::Png);
        ensure!(index < responses.len(), "unexpected extra OCR request");
        Ok(responses[index].into())
    }));
    calls
}

#[tokio::test]
async fn blank_scan_preserves_search_on_both_sides_and_stays_unresolved_after_reopen() -> Result<()>
{
    use markdown::ExtractionMethod::{OsOcr, Parser};

    let (_dir, mut home, mut owner) = private_library().await?;
    let responses = ["Northwind", " \n\t", "Southport"];
    let calls = scripted_ocr(&mut owner, responses);
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf");
    let bytes = pdf_oxide::api::merge_pdfs(
        &["scan.pdf", "scan.pdf", "scan.pdf", "columns.pdf"].map(|name| fixtures.join(name)),
    )?;
    // Hold the first response until we inspect the parser's page map.
    let checking_pages = calls.lock().await;
    let doc = upload_and_parse(&owner, "duplex.pdf", bytes).await?;
    let pages = owner.pdf_pages(doc.id, 1).await?;
    assert_eq!(
        pages
            .iter()
            .map(|page| page.extraction_method)
            .collect::<Vec<_>>(),
        [None, None, None, Some(Parser)]
    );
    drop(checking_pages);
    let partial = tokio::select! {
        ready = wait_for_ocr(&owner, doc.id, "ready") => ready?,
        failed = wait_for_ocr(&owner, doc.id, "failed") => failed?,
    };
    assert_eq!(*calls.lock().await, responses.len());
    assert_eq!(partial.ocr_status, "ready");
    assert_eq!(partial.parse_status, ParseStatus::NeedsOcr);
    let bot = owner.bot;
    let recognize = owner.store.library_ocr.take();
    drop(owner);
    let mut owner = open_private_store(&mut home).await?.knowledge_index(bot);
    owner.store.library_ocr = recognize;
    owner.store.recover_library_jobs().await?;
    owner.store.recover_uploads().await?;
    let pages = owner.pdf_pages(doc.id, 1).await?;
    assert_eq!(pages.len(), 4);
    assert_eq!(pages[1].extraction_method, None);
    for (query, page, method) in [
        ("Northwind", 1, OsOcr),
        ("Southport", 3, OsOcr),
        ("Thursday", 4, Parser),
    ] {
        let hits = owner.search_chunks(query, 10).await?;
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0].document_id, doc.id);
        assert_eq!(hits[0].page_number, Some(page));
        assert_eq!(hits[0].extraction_method, method);
        assert_eq!(pages[page as usize - 1].extraction_method, Some(method));
    }
    assert_eq!(owner.document(doc.id).await?.unwrap().1.ocr_status, "ready");
    assert_eq!(*calls.lock().await, responses.len(), "OCR reran on reopen");
    Ok(())
}

#[tokio::test]
async fn mixed_pdf_appends_only_scans_and_invalidates_a_racing_embedding_claim() -> Result<()> {
    check_embedding_race("Turbine", ParseStatus::Ready).await
}

#[tokio::test]
async fn partial_ocr_invalidates_a_racing_embedding_claim_and_backfills() -> Result<()> {
    check_embedding_race("", ParseStatus::NeedsOcr).await
}

async fn check_embedding_race(last_page: &'static str, expected: ParseStatus) -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    let responses = ["Portage", last_page];
    let calls = scripted_ocr(&mut owner, responses);
    // OCR must already be running and can publish only inside the embedding claim.
    let hold_ocr = calls.lock().await;
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    wait_for_ocr(&owner, doc.id, "running").await?;
    let progress = owner
        .run_next(Stage::Embed, pdf::VERSION, |_| async {
            drop(hold_ocr);
            wait_for_ocr(&owner, doc.id, "ready").await?;
            assert_eq!(*calls.lock().await, responses.len());
            // Leave a second claim running for the same revision. The stale
            // completion must not mark the expanded chunk set as embedded.
            let (started, active) = oneshot::channel();
            tokio::select! {
                result = owner.run_next(Stage::Embed, pdf::VERSION, |_| async {
                    started.send(()).unwrap();
                    std::future::pending().await
                }) => panic!("unexpected completion: {result:?}"),
                result = active => result?,
            }
            Ok(IndexResult::Ready)
        })
        .await?;
    assert_eq!(progress, JobProgress::Discarded);
    let pages = owner.pdf_pages(doc.id, 1).await?;
    assert_eq!(pages.len(), 6);
    let mut evidence = vec![
        ("Portage", 2, markdown::ExtractionMethod::OsOcr),
        ("匯款收據", 3, markdown::ExtractionMethod::Parser),
    ];
    if last_page.is_empty() {
        assert_eq!(pages[4].extraction_method, None);
    } else {
        evidence.push((last_page, 5, markdown::ExtractionMethod::OsOcr));
    }
    for (query, page, method) in evidence {
        let hits = owner.search_chunks(query, 10).await?;
        assert_eq!(hits.len(), 1, "{query}");
        assert_eq!(hits[0].page_number, Some(page));
        assert_eq!(hits[0].extraction_method, method);
        assert_eq!(pages[page as usize - 1].extraction_method, Some(method));
    }
    owner.store.recover_library_jobs().await?;
    owner.store = owner
        .store
        .with_library_embeddings(LocalVectors("all-pages"));
    let ready = tokio::select! {
        result = owner.store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
        result = wait_for_hybrid(&owner, doc.id) => result?,
    };
    assert_eq!(ready.parse_status, expected);
    assert_eq!(ready.embed_status, "ready");
    Ok(())
}

#[tokio::test]
async fn blank_image_and_all_blank_scans_fail_without_publishing_ocr() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    owner.store.library_ocr = Some(std::sync::Arc::new(|_| Ok(" \n\t".into())));
    let image = upload_image(&owner, screenshot()?).await?;
    let pdf = upload_pdf(&owner, "ledger.pdf").await?;
    for id in [image, pdf.id] {
        let failed = wait_for_ocr(&owner, id, "failed").await?;
        assert_eq!(failed.parse_status, ParseStatus::NeedsOcr);
    }
    let pages = owner.pdf_pages(pdf.id, 1).await?;
    assert_eq!(pages[1].extraction_method, None);
    assert_eq!(pages[4].extraction_method, None);
    assert_eq!(
        owner.search_chunks("匯款收據", 1).await?[0].page_number,
        Some(3)
    );
    Ok(())
}

#[tokio::test]
async fn oversized_blank_or_native_error_still_rejects_the_entire_ocr_pass() -> Result<()> {
    for response in [Some(" ".repeat(pdf::MAX_PAGE_TEXT + 1)), None] {
        let (_dir, _home, mut owner) = private_library().await?;
        let mut requests = controlled_ocr(&mut owner);
        let doc = upload_pdf(&owner, "ledger.pdf").await?;
        timeout(DEADLINE, requests.recv())
            .await?
            .unwrap()
            .send("Unpublished".into())?;
        let second = timeout(DEADLINE, requests.recv()).await?.unwrap();
        if let Some(text) = response {
            second.send(text)?;
        } else {
            drop(second); // The recognizer returns an error instead of empty text.
        }
        wait_for_ocr(&owner, doc.id, "failed").await?;
        assert!(owner.search_chunks("Unpublished", 1).await?.is_empty());
        let pages = owner.pdf_pages(doc.id, 1).await?;
        assert_eq!(pages[1].extraction_method, None);
        assert_eq!(pages[4].extraction_method, None);
    }
    Ok(())
}

#[tokio::test]
async fn startup_resumes_interrupted_ocr_and_rechecks_host_availability() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    let interrupted = upload_image(&owner, screenshot()?).await?;
    wait_for_ocr(&owner, interrupted, "unavailable").await?;
    owner.reindex(interrupted, "image-v1".into(), None).await?;
    owner
        .run_next(Stage::Parse, "image-v1", |_| async {
            Ok(IndexResult::NeedsOcr)
        })
        .await?;
    let (started, active) = oneshot::channel();
    tokio::select! {
        result = owner.run_next(Stage::Ocr, "image-v1", |_| async {
            started.send(()).unwrap();
            std::future::pending().await
        }) => panic!("unexpected completion: {result:?}"),
        result = active => result?,
    }
    let unavailable = upload_image(&owner, screenshot()?).await?;
    wait_for_ocr(&owner, unavailable, "unavailable").await?;
    owner.store.library_ocr = Some(std::sync::Arc::new(|_| Ok("Recovered".into())));
    owner.store.recover_library_jobs().await?;
    owner.store.recover_uploads().await?;
    for id in [interrupted, unavailable] {
        wait_for_ocr(&owner, id, "ready").await?;
    }
    assert_eq!(owner.search_chunks("Recovered", 3).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn failed_ocr_keeps_parser_search_and_can_retry_a_new_revision() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    owner.store.library_ocr = Some(std::sync::Arc::new(|_| anyhow::bail!("offline failure")));
    owner.store = owner.store.with_library_embeddings(LocalVectors("local"));
    let doc = upload_pdf(&owner, "ledger.pdf").await?;
    let failed = wait_for_ocr(&owner, doc.id, "failed").await?;
    assert_eq!(failed.parse_status, ParseStatus::NeedsOcr);
    assert_eq!(owner.pdf_pages(doc.id, 1).await?[1].extraction_method, None);
    let embedded = tokio::select! {
        result = owner.store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
        result = wait_for_hybrid(&owner, doc.id) => result?,
    };
    assert_eq!(embedded.ocr_status, "failed");
    owner.store.library_ocr = Some(std::sync::Arc::new(|_| Ok("Repaired".into())));
    owner.reindex(doc.id, pdf::VERSION.into(), None).await?;
    owner.dispatch_private([doc.id]);
    let retried = wait_for_ocr(&owner, doc.id, "ready").await?;
    assert_eq!(retried.document_revision, 2);
    assert_eq!(owner.search_chunks("Repaired", 5).await?.len(), 2);
    Ok(())
}

async fn upload_receipt(owner: &BotLibrary) -> Result<[(Uuid, Option<u32>); 2]> {
    let scan = upload_pdf(owner, "scan.pdf").await?;
    let png = owner
        .render_pdf_page(scan.id, scan.document_revision, 1)
        .await?
        .unwrap();
    let image = upload_image(owner, png).await?;
    Ok([(scan.id, Some(1)), (image, None)])
}

#[cfg(windows)]
#[tokio::test]
async fn windows_ocr_reads_uploaded_receipt_and_scanned_pdf() -> Result<()> {
    eprintln!("Windows OCR: probing installed languages");
    let installed = super::super::ocr::winrt::installed_languages()?;
    eprintln!("Windows OCR: starting Library with {installed:?}");
    verify_receipt_ocr(&installed).await
}

#[cfg(not(any(windows, target_os = "macos")))]
#[tokio::test]
async fn headless_host_preserves_uploaded_receipt_and_scanned_pdf_metadata() -> Result<()> {
    verify_receipt_ocr(&[]).await
}

#[cfg(not(target_os = "macos"))]
async fn verify_receipt_ocr(installed: &[String]) -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    let mut queries = Vec::new();
    for (prefix, query) in [("en", "receipt"), ("zh", "收款")] {
        if installed.iter().any(|tag| {
            tag.split('-')
                .next()
                .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        }) {
            queries.push(query);
        }
    }
    eprintln!("Receipt OCR: detecting recognizer after Library startup");
    owner.store.library_ocr = super::super::ocr::detect();
    assert_eq!(
        owner.store.library_ocr.is_some(),
        !queries.is_empty(),
        "{installed:?}"
    );
    eprintln!("Receipt OCR: uploading scanned PDF and image");
    let uploads = upload_receipt(&owner).await?;
    eprintln!("Receipt OCR: waiting for indexing");
    if queries.is_empty() {
        for ((id, _), name) in uploads.into_iter().zip(["scan.pdf", "snapshot.png"]) {
            let doc = wait_for_ocr(&owner, id, "unavailable").await?;
            assert_eq!(doc.parse_status, ParseStatus::NeedsOcr);
            assert_eq!(owner.search(name, 1).await?.documents[0].id, id);
        }
        return Ok(());
    }
    for (id, _) in uploads {
        wait_for_ocr(&owner, id, "ready").await?;
    }
    for query in queries {
        let hits = owner.search_chunks(query, 5).await?;
        for (id, page) in uploads {
            assert!(
                hits.iter().any(|hit| hit.document_id == id
                    && hit.page_number == page
                    && hit.extraction_method == markdown::ExtractionMethod::OsOcr),
                "{installed:?} {query}: {hits:?}"
            );
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_vision_reads_uploaded_receipt_and_scanned_pdf() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    owner.store.library_ocr = Some(super::super::ocr::detect().expect("Vision language support"));
    let uploads = upload_receipt(&owner).await?;
    for (id, _) in uploads {
        wait_for_ocr(&owner, id, "ready").await?;
    }
    let hits = owner.search_chunks("receipt", 3).await?;
    for (id, page) in uploads {
        assert!(
            hits.iter().any(|hit| hit.document_id == id
                && hit.page_number == page
                && hit.extraction_method == markdown::ExtractionMethod::OsOcr
                && hit.text.contains("收款")),
            "{hits:?}"
        );
    }
    Ok(())
}

pub(super) struct LocalVectors(pub(super) &'static str);

impl EmbeddingProvider for LocalVectors {
    fn model_id(&self) -> &str {
        self.0
    }
    fn dimensions(&self) -> usize {
        1
    }
    fn max_tokens(&self) -> usize {
        512
    }
    fn embed_passage(&self, _: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        Box::pin(async { Ok(vec![1.]) })
    }
    fn embed_query(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        self.embed_passage(text)
    }
}

pub(super) async fn wait_for_hybrid(owner: &BotLibrary, id: Uuid) -> Result<Document> {
    timeout(DEADLINE, async {
        loop {
            let result = owner.search_hits("采购合同", 1).await?;
            if result.mode == SearchMode::Hybrid {
                assert_eq!(result.hits[0].document.id, id);
                return Ok(result.hits.into_iter().next().unwrap().document);
            }
            tokio::task::yield_now().await;
        }
    })
    .await?
}

pub(super) struct SmallModel;
impl EmbeddingProvider for SmallModel {
    fn model_id(&self) -> &str {
        "small:1"
    }
    fn dimensions(&self) -> usize {
        1
    }
    fn max_tokens(&self) -> usize {
        24
    }
    fn embed_passage(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        Box::pin(async move {
            if !text.is_ascii() {
                anyhow::ensure!(text.chars().count() <= 24, "oversized CJK passage");
            }
            Ok(vec![1.])
        })
    }
    fn embed_query(&self, text: String) -> BoxFuture<'_, Result<Vec<f32>>> {
        self.embed_passage(text)
    }
}

#[tokio::test]
async fn smaller_model_activation_rechunks_without_losing_ocr_or_repeating_it() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    let mut requests = controlled_ocr(&mut owner);
    let id = upload_image(&owner, screenshot()?).await?;
    timeout(DEADLINE, requests.recv())
        .await?
        .unwrap()
        .send("采购合同".repeat(66))?;
    let original = wait_for_ocr(&owner, id, "ready").await?;
    owner.store = owner.store.with_library_embeddings(SmallModel);
    assert_eq!(
        owner.search_hits("采购合同", 1).await?.mode,
        SearchMode::LexicalOnly
    );
    let ready = tokio::select! {
        result = owner.store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
        result = async {
            loop {
                let doc = owner.document(id).await?.unwrap().1;
                if matches!(doc.embed_status.as_str(), "ready" | "failed") { break Ok::<_, anyhow::Error>(doc); }
                assert!(!owner.search_chunks("采购合同", 2).await?.is_empty());
                tokio::task::yield_now().await;
            }
        } => result?,
    };
    assert_eq!(ready.document_revision, original.document_revision + 1);
    assert_eq!(ready.embed_status, "ready");
    assert_eq!(ready.ocr_status, "ready");
    assert_eq!(
        owner.search_hits("采购合同", 1).await?.model_id.as_deref(),
        Some("small:1")
    );
    let hits = owner.search_chunks("采购合同", 5).await?;
    assert!(
        hits.len() > 1
            && hits
                .iter()
                .all(|h| h.extraction_method == markdown::ExtractionMethod::OsOcr)
    );
    // A prior chunker can have complete vectors in the very same model space.
    owner
        .store
        .with_library(owner.bot, move |db, _, _| {
            db.execute(
                "UPDATE documents SET chunker_version = 'previous' WHERE document_id = ?1",
                [id.as_bytes()],
            )?;
            Ok(())
        })
        .await?;
    assert_eq!(
        owner.search_hits("采购合同", 1).await?.mode,
        SearchMode::LexicalOnly
    );
    let rebuilt = tokio::select! {
        result = owner.store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
        result = wait_for_hybrid(&owner, id) => result?,
    };
    assert_eq!(rebuilt.document_revision, ready.document_revision + 1);
    assert!(requests.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn mixed_pdf_wakes_embeddings_and_backfills_new_models_without_ocr() -> Result<()> {
    let (_dir, _home, mut owner) = private_library().await?;
    owner.store = owner.store.with_library_embeddings(LocalVectors("first"));
    let id = tokio::select! {
        biased;
        result = owner.store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
        result = async {
            let doc = upload_pdf(&owner, "ledger.pdf").await?;
            let ready = wait_for_hybrid(&owner, doc.id).await?;
            assert_eq!(ready.parse_status, ParseStatus::NeedsOcr);
            assert_eq!(ready.embed_status, "ready");
            Ok::<_, anyhow::Error>(doc.id)
        } => result?,
    };
    owner.store = owner.store.with_library_embeddings(LocalVectors("second"));
    assert_eq!(
        owner.search_hits("采购合同", 1).await?.mode,
        SearchMode::LexicalOnly
    );
    let doc = tokio::select! {
        result = owner.store.run_library_embeddings() => panic!("worker stopped: {result:?}"),
        result = wait_for_hybrid(&owner, id) => result?,
    };
    assert_eq!(doc.parse_status, ParseStatus::NeedsOcr);
    assert_eq!(doc.ocr_status, "unavailable");
    Ok(())
}
