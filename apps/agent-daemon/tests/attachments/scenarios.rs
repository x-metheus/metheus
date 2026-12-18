use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Daemon, Provider, ReplyStream, bot_id, chat_reply, http_client};

pub(super) const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
const LEDGER_PDF: &[u8] =
    include_bytes!("../../../../crates/daemon-core/tests/fixtures/pdf/ledger.pdf");
const TEXT: &str = "Calibration sample: cobalt.";
const VISION_MODEL: &str = "gpt-4.1-mini";
const SCAN_STATUS: &str = if cfg!(target_os = "macos") {
    "ready"
} else {
    "needs_ocr"
};

async fn start(db: &Path, provider: &Provider, model: &str) -> Daemon {
    let mut command = Daemon::command(db, provider);
    command
        .env("METHEUS_AGENT_MODEL", model)
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY);
    Daemon::launch(command).await
}

pub(super) async fn send(daemon: &Daemon, client: &Client, bot: &str, message: Value) -> Response {
    client
        .post(format!("{}/bots/{bot}/messages", daemon.url))
        .bearer_auth(super::SETTINGS_TOKEN)
        .json(&message)
        .send()
        .await
        .expect("submit message with attachments")
}

async fn download(daemon: &Daemon, client: &Client, bot: &str, attachment: &str) -> Response {
    client
        .get(format!(
            "{}/bots/{bot}/attachments/{attachment}",
            daemon.url
        ))
        .bearer_auth(super::SETTINGS_TOKEN)
        .send()
        .await
        .expect("read Conversation attachment")
}

pub(super) fn upload(
    client: &Client,
    url: &str,
    token: &str,
    target: &str,
    key: Uuid,
    name: &str,
) -> reqwest::RequestBuilder {
    client
        .post(format!("{url}/uploads?target={target}"))
        .bearer_auth(token)
        .header("idempotency-key", key.to_string())
        .header(
            "x-metheus-filename",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(name),
        )
}

pub(super) async fn wait_for_parse(
    client: &Client,
    token: &str,
    url: &str,
    id: Uuid,
    status: &str,
) -> anyhow::Result<Value> {
    tokio::time::timeout(super::DEADLINE, async {
        loop {
            let item: Value = client
                .get(format!("{url}/library/{id}"))
                .bearer_auth(token)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            match item["item"]["parse_status"].as_str() {
                Some("needs_ocr")
                    if matches!(
                        item["item"]["ocr_status"].as_str(),
                        Some("not_requested" | "pending" | "running")
                    ) =>
                {
                    tokio::task::yield_now().await
                }
                Some(actual) if actual == status => return Ok(item),
                Some("pending" | "running") => tokio::task::yield_now().await,
                _ => anyhow::bail!("unexpected status {item}"),
            }
        }
    })
    .await?
}

#[tokio::test]
async fn binary_upload_publishes_one_searchable_pdf_and_only_its_owner_can_download()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let provider = Provider::start().await;
    let daemon = Daemon::start(
        &directory.path().join(".metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let client = http_client();
    let token = super::host_tools::pair(&daemon, &client, "Library").await;
    let url = format!(
        "{}/bots/{}",
        daemon.url,
        bot_id(&daemon.create(&client).await)
    );
    let other = format!(
        "{}/bots/{}",
        daemon.url,
        bot_id(&daemon.create(&client).await)
    );
    let key = Uuid::new_v4();
    // Cross the old 2 MiB JSON ceiling with an opaque binary stream.
    let mut bytes = b"%PDF-1.7\n1 0 obj\n<< /Length 2097152 >>\nstream\n".to_vec();
    bytes.resize(bytes.len() + 2 * 1024 * 1024, 0xff);
    bytes.extend_from_slice(b"\nendstream\nendobj\n%%EOF\n");
    for (bearer, version, expected) in [
        (
            super::SETTINGS_TOKEN,
            metheus_protocol::PROTOCOL_VERSION,
            StatusCode::UNAUTHORIZED,
        ),
        (
            token.as_str(),
            metheus_protocol::MIN_CLIENT_PROTOCOL_VERSION - 1,
            StatusCode::CONFLICT,
        ),
    ] {
        let denied = upload(&client, &url, bearer, "library", key, "private.pdf")
            .header(metheus_protocol::PROTOCOL_VERSION_HEADER, version)
            .body("%PDF-1.7\n%%EOF")
            .send()
            .await?;
        assert_eq!(denied.status(), expected);
    }
    let send = |bot: &str| {
        upload(&client, bot, &token, "library", key, "清单-manifest.pdf")
            .body(bytes.clone())
            .send()
    };
    let (first, retry) = tokio::try_join!(send(&url), send(&url))?;
    let receipt: Value = first.error_for_status()?.json().await?;
    assert_eq!(receipt, retry.error_for_status()?.json::<Value>().await?);
    assert_ne!(
        receipt["asset_id"],
        send(&other)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["asset_id"]
    );
    // The opaque stream has valid upload framing but no PDF page tree. Its
    // metadata and original remain available even when parsing fails.
    let id = Uuid::parse_str(receipt["document_id"].as_str().unwrap())?;
    let failed = wait_for_parse(&client, &token, &url, id, "failed").await?;
    let page: Value = client
        .post(format!("{url}/library/search"))
        .bearer_auth(&token)
        .json(&json!({"query":"manifest"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let item = &page["items"][0];
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["library_revision"], failed["library_revision"]);
    assert_eq!(item["parse_status"], "failed");
    assert_eq!(item["origin"], "library_upload");
    assert_eq!(item["document_id"], receipt["document_id"]);
    let asset = receipt["asset_id"].as_str().unwrap();
    let get = |bot: &str| {
        client
            .get(format!("{bot}/attachments/{asset}"))
            .bearer_auth(&token)
            .send()
    };
    assert_eq!(get(&other).await?.status(), StatusCode::NOT_FOUND);
    let operator = client
        .get(format!("{url}/attachments/{asset}"))
        .send()
        .await?;
    assert_eq!(operator.status(), StatusCode::NOT_FOUND);
    let cancelled = client
        .delete(format!("{url}/uploads/{asset}"))
        .bearer_auth(&token)
        .send()
        .await?;
    assert_eq!(cancelled.status(), StatusCode::NO_CONTENT);
    let original = get(&url).await?.error_for_status()?;
    assert_eq!(original.headers()["content-type"], "application/pdf");
    assert_eq!(original.bytes().await?.as_ref(), bytes);
    assert_eq!(
        upload(&client, &url, &token, "library", key, "清单-manifest.pdf")
            .body("%PDF-1.7\nchanged\n%%EOF")
            .send()
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn paired_removal_releases_quota_but_only_a_fresh_upload_can_readd_the_item()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let png = STANDARD.decode(PNG)?;
    let mut command = Daemon::command(&db, &provider);
    command.env("METHEUS_LIBRARY_QUOTA_BYTES", png.len().to_string());
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let token = super::host_tools::pair(&daemon, &client, "Library").await;
    let owner = daemon.create(&client).await;
    let other = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let key = Uuid::new_v4();
    let put = |url: &str, key| {
        upload(&client, url, &token, "library", key, "pixel.png")
            .body(png.clone())
            .send()
    };
    let receipt: Value = put(&url, key).await?.error_for_status()?.json().await?;
    let other_url = format!("{}/bots/{}", daemon.url, bot_id(&other));
    let copy: Value = put(&other_url, key)
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = receipt["document_id"].as_str().unwrap();
    let asset = receipt["asset_id"].as_str().unwrap();
    let original = super::daemon_home(&db)
        .join("library-assets")
        .join(bot)
        .join(format!("{asset}.original"));
    let delete = |url: &str, bearer: &str| {
        client
            .delete(format!("{url}/library/{id}"))
            .bearer_auth(bearer)
            .send()
    };
    assert_eq!(
        delete(&url, super::SETTINGS_TOKEN).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        delete(&other_url, &token).await?.status(),
        StatusCode::NOT_FOUND
    );
    assert!(original.is_file());
    let mut changes = daemon.notifications(&client, &token).await;
    assert_eq!(delete(&url, &token).await?.status(), StatusCode::NO_CONTENT);
    let empty: Value = client
        .get(format!("{url}/library"))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(empty["items"], json!([]));
    // Either Bot's OCR can publish revisions before the removal commits.
    let revision = empty["library_revision"].as_i64().unwrap();
    loop {
        let change = changes.until("library_changed").await;
        if change["bot_id"] == bot && change["library_revision"].as_i64().unwrap() >= revision {
            assert_eq!(change["library_revision"], revision);
            break;
        }
    }
    drop(changes);
    assert!(!original.try_exists()?);
    for suffix in [
        format!("library/{id}"),
        format!("attachments/{asset}"),
        format!("attachments/{asset}/thumbnail"),
    ] {
        assert_eq!(
            client
                .get(format!("{url}/{suffix}"))
                .bearer_auth(&token)
                .send()
                .await?
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let remaining = client
        .get(format!(
            "{other_url}/attachments/{}",
            copy["asset_id"].as_str().unwrap()
        ))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(remaining.bytes().await?.as_ref(), png);
    assert_eq!(put(&url, key).await?.status(), StatusCode::CONFLICT);
    let fresh: Value = put(&url, Uuid::new_v4())
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_ne!(receipt["document_id"], fresh["document_id"]);
    assert_ne!(receipt["asset_id"], fresh["asset_id"]);
    daemon.stop().await;
    let daemon = Daemon::start(&db, &provider).await;
    let url = format!("{}/bots/{bot}", daemon.url);
    assert_eq!(put(&url, key).await?.status(), StatusCode::CONFLICT);
    let page: Value = client
        .post(format!("{url}/library/search"))
        .bearer_auth(&token)
        .json(&json!({"query":"pixel"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["document_id"], fresh["document_id"]);
    daemon.stop().await;
    let db = rusqlite::Connection::open(super::daemon_home(&db).join("knowledge.db"))?;
    assert!(db.query_row(
        "SELECT removed_from_library FROM documents WHERE document_id = ?1",
        [Uuid::parse_str(id)?.as_bytes()],
        |row| row.get::<_, bool>(0)
    )?);
    Ok(())
}

#[tokio::test]
async fn pdf_thumbnail_and_mixed_text_survive_a_one_time_phase_2a_upgrade() -> anyhow::Result<()> {
    use metheus_daemon_core::store::knowledge::{IndexResult, JobProgress, KnowledgeIndex, Stage};
    let directory = tempfile::tempdir()?;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let token = super::host_tools::pair(&daemon, &client, "Library").await;
    let bot = daemon.create(&client).await;
    let other = daemon.create(&client).await;
    let url = format!("{}/bots/{}", daemon.url, bot_id(&bot));
    let receipt: Value = upload(
        &client,
        &url,
        &token,
        "library",
        Uuid::new_v4(),
        "ledger.pdf",
    )
    .body(LEDGER_PDF)
    .send()
    .await?
    .error_for_status()?
    .json()
    .await?;
    let asset = receipt["asset_id"].as_str().unwrap();
    let get = |id: &str| {
        client
            .get(format!(
                "{}/bots/{id}/attachments/{asset}/thumbnail",
                daemon.url
            ))
            .bearer_auth(&token)
            .send()
    };
    assert_eq!(get(bot_id(&other)).await?.status(), StatusCode::NOT_FOUND);
    let thumbnail = get(bot_id(&bot)).await?.error_for_status()?;
    assert_eq!(thumbnail.headers()["content-type"], "image/png");
    assert_eq!(thumbnail.headers()["cache-control"], "no-store");
    let png = thumbnail.bytes().await?;
    assert!(png.len() <= 64 * 1024);
    let pixels = image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.to_luma8();
    assert_eq!(pixels.height(), 256);
    assert!((180..=256).contains(&pixels.width()));
    // The first page contains only text at the top. The next has a receipt below.
    let dark = || pixels.enumerate_pixels().filter(|(_, _, p)| p[0] < 220);
    assert!(dark().filter(|(_, y, _)| *y < 102).count() >= 8);
    assert!(dark().filter(|(_, y, _)| *y >= 102).count() < 64);
    let id = Uuid::parse_str(receipt["document_id"].as_str().unwrap())?;
    let owner = Uuid::parse_str(bot_id(&bot))?;
    let parsed = async |daemon: &Daemon| {
        wait_for_parse(
            &client,
            &token,
            &format!("{}/bots/{owner}", daemon.url),
            id,
            SCAN_STATUS,
        )
        .await
    };
    let metadata = parsed(&daemon).await?;
    let revision = metadata["item"]["document_revision"].as_i64().unwrap();
    let render = |bot: &str, revision| {
        client
            .get(format!(
                "{}/bots/{bot}/library/{id}/revisions/{revision}/pages/2",
                daemon.url
            ))
            .bearer_auth(&token)
            .send()
    };
    assert_eq!(
        render(bot_id(&other), revision).await?.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        render(bot_id(&bot), revision + 1).await?.status(),
        StatusCode::NOT_FOUND
    );
    let page = render(bot_id(&bot), revision).await?.error_for_status()?;
    assert_eq!(page.headers()["content-type"], "image/png");
    assert_eq!(page.headers()["cache-control"], "no-store");
    let pixels =
        image::load_from_memory_with_format(&page.bytes().await?, image::ImageFormat::Png)?
            .to_luma8();
    assert!(pixels.height() > 256);
    assert!(
        pixels
            .enumerate_pixels()
            .any(|(_, y, p)| y > pixels.height() / 2 && p[0] < 220)
    );
    daemon.stop().await;
    {
        let index = open_library(&db, owner)?;
        assert_eq!(
            index.search_chunks("采购合同", 1).await?[0].page_number,
            Some(1)
        );
        // Recreate the Phase 2A state with the original verified bytes in place.
        index.reindex(id, "pdf-pending".into(), None).await?;
        assert!(matches!(
            index
                .run_next(Stage::Parse, "pdf-pending", |_| async {
                    Ok(IndexResult::UnsupportedPending)
                })
                .await?,
            JobProgress::Published(_)
        ));
        assert!(index.search_chunks("采购合同", 1).await?.is_empty());
    }
    let daemon = Daemon::start(&db, &provider).await;
    let recovered = parsed(&daemon).await?;
    daemon.stop().await;
    {
        let index = open_library(&db, owner)?;
        let hits = index.search_chunks("請求書", 1).await?;
        assert_eq!((hits[0].document_id, hits[0].page_number), (id, Some(4)));
    }
    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(parsed(&daemon).await?, recovered);
    daemon.stop().await;
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn image_upload_reports_unavailable_ocr_and_never_calls_the_provider() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let provider = Provider::start().await;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let client = http_client();
    let token = super::host_tools::pair(&daemon, &client, "Composer").await;
    let url = format!(
        "{}/bots/{}",
        daemon.url,
        bot_id(&daemon.create(&client).await)
    );
    let receipt: Value = upload(&client, &url, &token, "library", Uuid::new_v4(), "旅费.png")
        .body(STANDARD.decode(PNG)?)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = Uuid::parse_str(receipt["document_id"].as_str().unwrap())?;
    let item = wait_for_parse(&client, &token, &url, id, "needs_ocr").await?;
    assert_eq!(item["item"]["ocr_status"], "unavailable");
    let search: Value = client
        .post(format!("{url}/library/search"))
        .bearer_auth(&token)
        .json(&json!({"query":"旅费"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(search["items"][0]["document_id"], receipt["document_id"]);
    daemon.stop().await;
    assert!(provider.calls.is_empty());
    Ok(())
}

#[tokio::test]
async fn staged_upload_verifies_format_quota_and_thumbnail_without_publishing() -> anyhow::Result<()>
{
    let directory = tempfile::tempdir()?;
    let provider = Provider::start().await;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let png = STANDARD.decode(PNG)?;
    let mut command = Daemon::command(&db, &provider);
    command
        .env("METHEUS_LIBRARY_QUOTA_BYTES", png.len().to_string())
        .env("METHEUS_AGENT_MODEL", VISION_MODEL)
        .env("OPENAI_API_KEY", super::BOOTSTRAP_KEY);
    let daemon = Daemon::launch(command).await;
    let client = http_client();
    let token = super::host_tools::pair(&daemon, &client, "Composer").await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let url = format!("{}/bots/{bot}", daemon.url);
    let put = |name: &str| upload(&client, &url, &token, "chat", Uuid::new_v4(), name);
    for name in ["../escape.png", "other.jpg", "false.txt", "archive.docx"] {
        assert_eq!(
            put(name).body(png.clone()).send().await?.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{name}"
        );
    }
    assert_eq!(
        put("bad.png")
            .body(png[..28].to_vec())
            .send()
            .await?
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        put("bad.png")
            .header("content-type", "image/jpeg")
            .body(png.clone())
            .send()
            .await?
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let receipt: Value = put("sample.png")
        .body(png.clone())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(receipt["document_id"].is_null());
    assert_eq!(
        put("again.png").body(png).send().await?.status(),
        StatusCode::INSUFFICIENT_STORAGE
    );
    let page: Value = client
        .get(format!("{url}/library"))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["items"], json!([]));
    let id = receipt["asset_id"].as_str().unwrap();
    let thumbnail = client
        .get(format!("{url}/attachments/{id}/thumbnail"))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(thumbnail.headers()["content-type"], "image/png");
    assert!(thumbnail.bytes().await?.starts_with(b"\x89PNG"));
    let assets = super::daemon_home(&db).join("library-assets").join(bot);
    let path = assets.join(format!("{id}.original"));
    let held = path.with_extension("held");
    std::fs::rename(&path, &held)?;
    std::fs::create_dir(&path)?;
    let cancel = || {
        client
            .delete(format!("{url}/uploads/{id}"))
            .bearer_auth(&token)
            .send()
    };
    assert_eq!(cancel().await?.status(), StatusCode::NO_CONTENT);
    let rejected = send(
        &daemon,
        &client,
        bot,
        json!({"text":"Read this.","attachments":[{"type":"reference","id":id}]}),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    std::fs::remove_dir(&path)?;
    std::fs::rename(held, &path)?;
    assert_eq!(cancel().await?.status(), StatusCode::NO_CONTENT);
    let original = client
        .get(format!("{url}/attachments/{id}"))
        .bearer_auth(&token)
        .send()
        .await?;
    assert_eq!(original.status(), StatusCode::NOT_FOUND);
    put("abandoned.png")
        .body(STANDARD.decode(PNG)?)
        .send()
        .await?
        .error_for_status()?;
    daemon.stop().await;
    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(std::fs::read_dir(assets)?.count(), 0);
    daemon.stop().await;
    Ok(())
}

fn open_library(
    db: &Path,
    bot: Uuid,
) -> anyhow::Result<metheus_daemon_core::store::knowledge::BotLibrary> {
    use metheus_daemon_core::store::{Store, schema, vault::KeySource};
    Ok(Store::recover_on_startup(
        schema::open(db)?,
        schema::open_knowledge(&super::daemon_home(db).join("knowledge.db"))?,
        KeySource::Fixture,
    )?
    .knowledge_index(bot))
}

#[tokio::test]
async fn private_text_is_indexed_after_upload_and_requeued_on_restart() -> anyhow::Result<()> {
    private_document_round_trip(
        "route.md",
        b"# Inventory\n\nShip the persimmons to Shanghai.",
        "persimmons",
        "Shanghai",
        "Inventory",
    )
    .await
}

#[tokio::test]
async fn private_docx_is_searchable_by_table_cell_and_requeued_on_restart() -> anyhow::Result<()> {
    private_document_round_trip(
        "filing.docx",
        include_bytes!(
            "../../../../crates/daemon-core/src/store/knowledge/markdown/fixtures/filing.docx"
        ),
        "海淀库区",
        "Kingston",
        "采购合同 > Settlement > 境内交割",
    )
    .await
}

#[tokio::test]
async fn private_pptx_is_searchable_by_notes_and_requeued_on_restart() -> anyhow::Result<()> {
    private_document_round_trip(
        "dispatch.pptx",
        include_bytes!(
            "../../../../crates/daemon-core/src/store/knowledge/markdown/fixtures/dispatch.pptx"
        ),
        "barometer",
        "签收手续",
        "Slide 3",
    )
    .await
}

#[tokio::test]
async fn private_spreadsheets_are_searchable_after_upload_and_reindex() -> anyhow::Result<()> {
    for (name, bytes) in [
        (
            "ledger.xlsx",
            include_bytes!(
                "../../../../crates/daemon-core/src/store/knowledge/markdown/fixtures/ledger.xlsx"
            )
            .as_slice(),
        ),
        (
            "ledger.xls",
            include_bytes!(
                "../../../../crates/daemon-core/src/store/knowledge/markdown/fixtures/ledger.xls"
            )
            .as_slice(),
        ),
        (
            "ledger.ods",
            include_bytes!(
                "../../../../crates/daemon-core/src/store/knowledge/markdown/fixtures/ledger.ods"
            )
            .as_slice(),
        ),
    ] {
        private_document_round_trip(name, bytes, "深圳", "Montréal", "Tarifs").await?;
    }
    Ok(())
}

async fn private_document_round_trip(
    filename: &str,
    bytes: &'static [u8],
    query: &str,
    after_restart: &str,
    section: &str,
) -> anyhow::Result<()> {
    use metheus_daemon_core::store::knowledge::KnowledgeIndex;
    let directory = tempfile::tempdir()?;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let token = super::host_tools::pair(&daemon, &client, "Reader").await;
    let bot = Uuid::parse_str(bot_id(&daemon.create(&client).await))?;
    let url = format!("{}/bots/{bot}", daemon.url);
    let receipt: Value = upload(&client, &url, &token, "library", Uuid::new_v4(), filename)
        .body(bytes)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = Uuid::parse_str(receipt["document_id"].as_str().unwrap())?;
    let open = || open_library(&db, bot);
    let ready = async |url: String| {
        wait_for_parse(&client, &token, &format!("{url}/bots/{bot}"), id, "ready").await
    };
    ready(daemon.url.clone()).await?;
    let page: Value = client
        .post(format!("{url}/library/search"))
        .bearer_auth(&token)
        .json(&json!({"query": query}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["items"][0]["document_id"], receipt["document_id"]);
    let revision = page["items"][0]["document_revision"].as_i64().unwrap();
    let preview = |revision, section: &str| {
        client
            .post(format!("{url}/library/{id}/preview"))
            .bearer_auth(&token)
            .json(&json!({"documentRevision": revision, "locator": {"sectionPath": section}}))
            .send()
    };
    assert_eq!(
        preview(revision + 1, section).await?.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        preview(revision, "Unknown").await?.status(),
        StatusCode::NOT_FOUND
    );
    let text = preview(revision, section)
        .await?
        .error_for_status()?
        .json::<String>()
        .await?;
    assert!(text.contains(after_restart), "{text}");
    daemon.stop().await;
    {
        let index = open()?;
        let page = index.search_hits(query, 1).await?;
        let hit = &page.hits[0];
        assert_eq!(hit.chunk.as_ref().unwrap().document_id, id);
        index
            .reindex(id, hit.document.parser_version.clone().unwrap(), None)
            .await?;
    }
    let daemon = Daemon::start(&db, &provider).await;
    ready(daemon.url.clone()).await?;
    daemon.stop().await;
    assert_eq!(
        open()?.search_chunks(after_restart, 1).await?[0]
            .section_path
            .as_deref(),
        Some(section)
    );
    Ok(())
}

pub(super) async fn stage(
    daemon: &Daemon,
    client: &Client,
    bot: &str,
    token: &str,
    name: &str,
    bytes: impl Into<reqwest::Body>,
) -> Value {
    let url = format!("{}/bots/{bot}", daemon.url);
    let receipt: Value = upload(client, &url, token, "chat", Uuid::new_v4(), name)
        .body(bytes)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    json!({"type":"reference", "id":receipt["asset_id"]})
}

pub(super) fn inline_references(part: &Value, filenames: &[&str]) -> Value {
    assert_eq!(part["type"], "text");
    let data: Value = serde_json::from_str(part["text"].as_str().unwrap()).unwrap();
    let refs = data["attachments"].as_array().unwrap();
    assert_eq!(refs.len(), filenames.len());
    for (i, name) in filenames.iter().enumerate() {
        assert_eq!(refs[i]["filename"], *name);
        assert_eq!(refs[i]["position"], i + 1);
        Uuid::parse_str(refs[i]["document_id"].as_str().unwrap()).unwrap();
    }
    json!({"type":"text", "text":data.to_string()})
}

#[tokio::test]
async fn same_name_files_have_inline_document_ids_and_searchable_send_metadata()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let token = super::host_tools::pair(&daemon, &client, "Reports").await;
    let first = stage(&daemon, &client, bot, &token, "notes.txt", "First body").await;
    let second = stage(&daemon, &client, bot, &token, "notes.txt", "Second body").await;
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            bot,
            json!({
                "text":"cerulean", "attachments":[first, second]
            }),
        )
        .await,
    );
    let call = provider.next().await;
    let content = &call.chat_messages()[0]["content"];
    assert_eq!(content[1]["text"], "First body");
    assert_eq!(content[2]["text"], "Second body");
    let refs: Value =
        serde_json::from_str(content[3]["text"].as_str().expect("inline references"))?;
    let mut date = String::new();
    for (position, file) in [first, second.clone()].iter().enumerate() {
        let reference = &refs["attachments"][position];
        assert_eq!(reference["filename"], "notes.txt");
        let id = Uuid::parse_str(reference["document_id"].as_str().unwrap())?;
        let metadata = wait_for_parse(
            &client,
            &token,
            &format!("{}/bots/{bot}", daemon.url),
            id,
            "ready",
        )
        .await?;
        assert_eq!(metadata["item"]["asset_id"], file["id"]);
        date = metadata["item"]["created_local"].as_str().unwrap()[..10].to_owned();
    }
    chat_reply(call, &mut stream, "assistantonly").await;
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            bot,
            json!({
                "text":"vermillion", "attachments":[second]
            }),
        )
        .await,
    );
    chat_reply(provider.next().await, &mut stream, "Done").await;
    daemon.stop().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    for (query, count) in [
        ("cerulean", 2),
        ("vermillion", 1),
        (&date, 2),
        ("assistantonly", 0),
    ] {
        let result: Value = client
            .post(format!("{}/bots/{bot}/library/search", daemon.url))
            .bearer_auth(&token)
            .json(&json!({"query":query}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(result["items"].as_array().unwrap().len(), count, "{query}");
        if count == 1 {
            assert_eq!(result["items"][0]["asset_id"], second["id"]);
        }
    }
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn forwards_text_and_image_through_chat_completions() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let bot = daemon.create(&client).await;
    let token = super::host_tools::pair(&daemon, &client, "Chat").await;
    let mut changes = daemon.notifications(&client, &token).await;
    let sample = stage(&daemon, &client, bot_id(&bot), &token, "sample.txt", TEXT).await;
    let gbk = stage(
        &daemon,
        &client,
        bot_id(&bot),
        &token,
        "GBK.txt",
        b"\xd6\xd0\xce\xc4".as_slice(),
    )
    .await;
    let pixel = stage(
        &daemon,
        &client,
        bot_id(&bot),
        &token,
        "pixel.png",
        STANDARD.decode(PNG).unwrap(),
    )
    .await;
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            bot_id(&bot),
            json!({"text": "What are the sample and pixel colors?", "attachments": [sample, pixel, gbk]}),
        )
        .await,
    );
    let call = provider.next().await;
    call.assert_request(super::CHAT_PATH, VISION_MODEL, super::BOOTSTRAP_KEY);
    assert_eq!(
        changes.until("library_changed").await,
        json!({"bot_id": bot_id(&bot), "library_revision": 1})
    );
    let message = &call.chat_messages()[0];
    assert_eq!(message["role"], "user");
    assert_eq!(
        message["content"][0],
        json!({"type": "text", "text": "What are the sample and pixel colors?"})
    );
    assert_eq!(message["content"][1], json!({"type": "text", "text": TEXT}));
    assert_eq!(message["content"][2]["type"], "image_url");
    assert_eq!(
        message["content"][2]["image_url"]["url"],
        format!("data:image/png;base64,{PNG}")
    );
    assert_eq!(
        message["content"][3],
        json!({"type": "text", "text": "中文"})
    );
    chat_reply(call, &mut stream, "Cobalt and red").await;

    let mut follow_up = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Thanks.").await);
    let call = provider.next().await;
    let history = call.chat_messages();
    assert_eq!(
        history[0]["content"],
        "What are the sample and pixel colors?"
    );
    assert!(
        !history
            .iter()
            .any(|message| message.to_string().contains(TEXT))
    );
    assert!(
        !history
            .iter()
            .any(|message| message.to_string().contains(PNG))
    );
    chat_reply(call, &mut follow_up, "You're welcome.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn large_text_and_binary_have_bounded_source_references_and_intact_originals()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let token = super::host_tools::pair(&daemon, &client, "Reports").await;
    let text = format!("Shanghai balance {} NEVER-IN-PROMPT", "货".repeat(30_000));
    let report = stage(&daemon, &client, bot, &token, "report.txt", text.clone()).await;
    let invoice = stage(&daemon, &client, bot, &token, "invoice.pdf", LEDGER_PDF).await;
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            bot,
            json!({
                "text":"Compare the reports.", "attachments":[report, invoice]
            }),
        )
        .await,
    );
    let call = provider.next().await;
    let content = &call.chat_messages()[0]["content"];
    let prompt = content.to_string();
    assert!(prompt.len() < 4096);
    assert!(!prompt.contains("NEVER-IN-PROMPT"));
    assert!(!prompt.contains("%PDF-"));
    let report_summary: Value = serde_json::from_str(content[1]["text"].as_str().unwrap())?;
    let invoice_summary: Value = serde_json::from_str(content[2]["text"].as_str().unwrap())?;
    assert!(
        report_summary["excerpt"]
            .as_str()
            .unwrap()
            .contains("Shanghai balance")
    );
    assert!(invoice_summary["excerpt"].is_null());
    chat_reply(call, &mut stream, "I will check the files.").await;

    let url = format!("{}/bots/{bot}", daemon.url);
    for (summary, reference, name, bytes, parsed) in [
        (
            &report_summary,
            report,
            "report.txt",
            text.as_bytes(),
            "ready",
        ),
        (
            &invoice_summary,
            invoice,
            "invoice.pdf",
            LEDGER_PDF,
            SCAN_STATUS,
        ),
    ] {
        assert_eq!(summary["filename"], name);
        assert_eq!(summary["byte_size"], bytes.len());
        assert_eq!(summary["parse_status"], "pending");
        let id = Uuid::parse_str(summary["document_id"].as_str().unwrap())?;
        let metadata = wait_for_parse(&client, &token, &url, id, parsed).await?;
        assert_eq!(metadata["item"]["document_id"], summary["document_id"]);
        assert_eq!(metadata["item"]["asset_id"], reference["id"]);
        assert_eq!(metadata["item"]["origin"], "chat_upload");
        let asset = reference["id"].as_str().unwrap();
        let original = download(&daemon, &client, bot, asset)
            .await
            .error_for_status()?;
        assert_eq!(original.bytes().await?.as_ref(), bytes);
    }
    daemon.stop().await;
    let index = open_library(&db, Uuid::parse_str(bot)?)?;
    let hits = index.search_chunks("請求書", 1).await?;
    let hit = hits.first().expect("indexed chat PDF page");
    assert_eq!(hit.document_id.to_string(), invoice_summary["document_id"]);
    assert_eq!(hit.page_number, Some(4));
    Ok(())
}

#[tokio::test]
async fn reply_snapshots_recover_after_interrupted_publication_and_stay_bounded_on_reuse()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let client = http_client();
    let (daemon, workspace) =
        super::host_tools::start_for_model(directory.path(), &provider, VISION_MODEL).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let mut events = daemon.events(&client, bot, 0).await;
    let text = format!("Annual review {} PRIVATE-TAIL", "balance ".repeat(140_000));
    std::fs::write(workspace.join("review.txt"), &text)?;
    std::fs::write(workspace.join("ledger.pdf"), LEDGER_PDF)?;
    let knowledge = rusqlite::Connection::open(db.with_file_name("knowledge.db"))?;
    knowledge.execute_batch(
        "CREATE TRIGGER stop_projection BEFORE INSERT ON document_messages
         BEGIN SELECT RAISE(ABORT, 'interrupted reply publication'); END;",
    )?;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot, "Share the annual review and ledger.")
            .await,
    );
    let call = provider.next().await;
    let call =
        super::tool_discovery_search::load_native(&mut provider, call, "attach_images").await;
    let paths = json!(["review.txt", "ledger.pdf"]);
    call.tools(&[("reports", "attach_images", json!({"paths":paths}))])
        .await;
    super::host_tools::decide_attachments(&daemon, bot, &mut events, &paths, "approve").await;
    let call = provider.next().await;
    assert!(super::host_tools::latest_result(&call).contains("Attached 2"));
    std::fs::remove_file(workspace.join("ledger.pdf"))?;
    call.text("Here are both reports.").await;
    let committed = stream.expect("committed").await;
    let files = committed["attachments"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(
        knowledge.query_row("SELECT count(*) FROM documents", [], |row| row
            .get::<_, usize>(0))?,
        0
    );

    // Kill the process with a second approved batch still waiting for an answer.
    let _unfinished = daemon.send(&client, bot, "Prepare another copy.").await;
    let call = provider.next().await;
    let call =
        super::tool_discovery_search::load_native(&mut provider, call, "attach_images").await;
    call.tools(&[("another", "attach_images", json!({"paths":["review.txt"]}))])
        .await;
    super::host_tools::decide_attachments(
        &daemon,
        bot,
        &mut events,
        &json!(["review.txt"]),
        "approve",
    )
    .await;
    let unfinished = provider.next().await;
    assert!(super::host_tools::latest_result(&unfinished).contains("Attached 1"));
    daemon.stop().await;
    drop(unfinished);
    assert_eq!(
        knowledge.query_row("SELECT count(*) FROM library_assets", [], |row| row
            .get::<_, usize>(0))?,
        3
    );
    knowledge.execute_batch("DROP TRIGGER stop_projection")?;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    assert_eq!(
        knowledge.query_row("SELECT count(*) FROM library_assets", [], |row| row
            .get::<_, usize>(0))?,
        2
    );
    let token = super::host_tools::pair(&daemon, &client, "Reports").await;
    let url = format!("{}/bots/{bot}", daemon.url);
    let mut references = Vec::new();
    for (file, bytes, status) in [
        (&files[0], text.as_bytes(), "ready"),
        (&files[1], LEDGER_PDF, SCAN_STATUS),
    ] {
        let id = file["id"].as_str().unwrap();
        let document = knowledge.query_row(
            "SELECT document_id FROM documents WHERE asset_id = ?1 AND origin = 'bot_reply'",
            [Uuid::parse_str(id)?.as_bytes()],
            |row| row.get(0).map(Uuid::from_bytes),
        )?;
        wait_for_parse(&client, &token, &url, document, status).await?;
        assert_eq!(
            download(&daemon, &client, bot, id)
                .await
                .bytes()
                .await?
                .as_ref(),
            bytes
        );
        references.push(json!({"type":"reference", "id":id}));
    }
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            bot,
            json!({"text":"Compare these copies.", "attachments":references}),
        )
        .await
        .error_for_status()?,
    );
    let call = provider.next().await;
    let prompt = call.chat_messages().last().unwrap()["content"].to_string();
    assert!(
        prompt.contains("review.txt")
            && prompt.contains("ledger.pdf")
            && prompt.contains("document_id")
    );
    assert!(prompt.len() < 8192 && !prompt.contains("PRIVATE-TAIL") && !prompt.contains("%PDF-"));
    chat_reply(call, &mut stream, "I have both copies.").await;
    daemon.stop().await;
    assert_eq!(knowledge.query_row("SELECT count(*) FROM document_messages JOIN documents USING(document_id) WHERE origin = 'bot_reply'", [], |row| row.get::<_, usize>(0))?, 4);
    let index = open_library(&db, Uuid::parse_str(bot)?)?;
    assert_eq!(
        index.search_chunks("請求書", 1).await?[0].page_number,
        Some(4)
    );
    Ok(())
}

#[tokio::test]
async fn restart_sweeps_only_uncommitted_stages_and_same_keys_recover_without_duplicate_sends()
-> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let token = super::host_tools::pair(&daemon, &client, "Restart").await;
    let key = Uuid::new_v4();
    let request = Uuid::new_v4();
    let stage = async |daemon: &Daemon| -> anyhow::Result<Value> {
        Ok(upload(
            &client,
            &format!("{}/bots/{bot}", daemon.url),
            &token,
            "chat",
            key,
            "notes.txt",
        )
        .body(TEXT)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
    };
    let submit = async |daemon: &Daemon, asset: &Value| {
        send(daemon, &client, bot, json!({"requestId":request, "text":"Read notes", "attachments":[{"type":"reference", "id":asset["asset_id"]}]})).await
    };
    let old = stage(&daemon).await?;
    assert_eq!(stage(&daemon).await?, old);
    daemon.stop().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let stale = submit(&daemon, &old).await;
    assert_eq!(stale.status(), StatusCode::NOT_FOUND);
    assert_eq!(stale.json::<Value>().await?["code"], "attachment_not_found");
    let fresh = stage(&daemon).await?;
    assert_ne!(old["asset_id"], fresh["asset_id"]);
    let mut stream = ReplyStream::new(submit(&daemon, &fresh).await);
    chat_reply(provider.next().await, &mut stream, "Received").await;
    // Simulate a lost acknowledgment after commit and another reconnect.
    daemon.stop().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    assert!(submit(&daemon, &fresh).await.status().is_success());
    assert_eq!(
        daemon.read(&client, bot).await["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn restores_attachment_ownership_and_reuses_only_authorized_references() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let other = daemon.create(&client).await;
    let other = bot_id(&other);
    let token = super::host_tools::pair(&daemon, &client, "Samples").await;
    let sample = stage(&daemon, &client, bot, &token, "sample.txt", TEXT).await;
    let pixel = stage(
        &daemon,
        &client,
        bot,
        &token,
        "pixel.png",
        STANDARD.decode(PNG).unwrap(),
    )
    .await;
    let rejected = send(
        &daemon,
        &client,
        other,
        json!({"text":"Read this.","attachments":[sample]}),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    // A crash after knowledge.db commits can leave acknowledged links in the outbox.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER stop_ack BEFORE DELETE ON pending_library_submissions
         BEGIN SELECT RAISE(ABORT, 'interrupted acknowledgement'); END;",
        )
        .unwrap();
    let request = json!({"requestId":Uuid::new_v4(), "text": "Keep these samples available.", "attachments":[sample,pixel]});
    let mut stream = ReplyStream::new(send(&daemon, &client, bot, request.clone()).await);
    chat_reply(provider.next().await, &mut stream, "Stored").await;
    let before_restart = daemon.read(&client, bot).await;
    let library = format!("{}/bots/{bot}/library", daemon.url);
    let page = client
        .get(&library)
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let image = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "image")
        .unwrap();
    let removed = Uuid::parse_str(image["document_id"].as_str().unwrap()).unwrap();
    let deletion = client
        .delete(format!("{library}/{removed}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(deletion.status(), StatusCode::NO_CONTENT);
    assert_eq!(daemon.read(&client, bot).await, before_restart);
    daemon.stop().await;

    {
        let main = rusqlite::Connection::open(&db).unwrap();
        main.execute_batch("DROP TRIGGER stop_ack").unwrap();
        assert_eq!(
            main.query_row(
                "SELECT count(*) FROM pending_library_submissions",
                [],
                |row| row.get::<_, usize>(0)
            )
            .unwrap(),
            2
        );
    }
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let retry = send(&daemon, &client, bot, request).await;
    assert_eq!(retry.status(), StatusCode::OK);
    let restored = daemon.read(&client, bot).await;
    assert_eq!(restored, before_restart);
    let first = &restored["messages"][0];
    assert_eq!(first["text"], "Keep these samples available.");
    let attachments = first["attachments"].as_array().unwrap();
    assert_eq!(attachments.len(), 2);
    for (attachment, name, media_type) in [
        (&attachments[0], "sample.txt", "text/plain"),
        (&attachments[1], "pixel.png", "image/png"),
    ] {
        assert_eq!(attachment["name"], name);
        assert_eq!(attachment["mediaType"], media_type);
        assert_eq!(attachment["available"], true);
        assert!(attachment.get("content").is_none());
    }
    let sample = attachments[0]["id"].as_str().unwrap();
    let image = attachments[1]["id"].as_str().unwrap();
    assert!(restored["messages"][1].get("attachments").is_none());

    let response = download(&daemon, &client, bot, sample).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "text/plain; charset=utf-8"
    );
    assert_eq!(response.text().await.unwrap(), TEXT);
    let response = download(&daemon, &client, bot, image).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(
        &response.bytes().await.unwrap()[..],
        STANDARD.decode(PNG).unwrap()
    );

    let unknown = Uuid::new_v4().to_string();
    for (target, id) in [(other, image), (bot, unknown.as_str())] {
        let response = download(&daemon, &client, target, id).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.json::<Value>().await.unwrap()["code"],
            "attachment_not_found"
        );
        let unused = stage(&daemon, &client, target, &token, "unused.txt", "unused").await;
        let response = send(
            &daemon,
            &client,
            target,
            json!({
                "text": "Reject the entire submission.", "attachments": [unused,
                    {"type": "reference", "id": id}
                ]
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.json::<Value>().await.unwrap()["code"],
            "attachment_not_found"
        );
    }
    let legacy = send(&daemon, &client, bot, json!({
        "text":"No inline uploads.","attachments":[{"type":"inline","name":"x.txt","mediaType":"text/plain","content":"x"}]
    })).await;
    assert_eq!(legacy.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let response = send(&daemon, &client, bot, json!({
        "text": "Reject a malformed ID.", "attachments": [{"type": "reference", "id": "not-a-uuid"}]
    })).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(daemon.read(&client, bot).await, restored);
    assert_eq!(daemon.read(&client, other).await["messages"], json!([]));

    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            bot,
            json!({
                "text": "Use the same samples again.", "attachments": [
                    {"type": "reference", "id": image}, {"type": "reference", "id": sample}
                ]
            }),
        )
        .await,
    );
    let call = provider.next().await;
    let messages = call.chat_messages();
    assert_eq!(messages[0]["content"], "Keep these samples available.");
    let parts = messages.last().unwrap()["content"].as_array().unwrap();
    assert_eq!(
        parts[1]["image_url"]["url"],
        format!("data:image/png;base64,{PNG}")
    );
    assert_eq!(parts[2], json!({"type": "text", "text": TEXT}));
    chat_reply(call, &mut stream, "Used again").await;
    assert_eq!(
        daemon.read(&client, bot).await["messages"][2]["attachments"],
        json!([attachments[1], attachments[0]])
    );
    daemon.stop().await;
    let main = rusqlite::Connection::open(&db).unwrap();
    assert_eq!(
        main.query_row(
            "SELECT count(*) FROM pragma_table_info('attachments') WHERE name = 'content'",
            [],
            |row| row.get::<_, usize>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        main.query_row(
            "SELECT count(*) FROM pending_library_submissions",
            [],
            |row| row.get::<_, usize>(0)
        )
        .unwrap(),
        0
    );
    let knowledge =
        rusqlite::Connection::open(super::daemon_home(&db).join("knowledge.db")).unwrap();
    assert_eq!(
        knowledge
            .query_row("SELECT count(*) FROM documents", [], |row| row
                .get::<_, usize>(0))
            .unwrap(),
        2
    );
    assert!(
        knowledge
            .query_row(
                "SELECT removed_from_library FROM documents WHERE document_id = ?1",
                [removed.as_bytes()],
                |row| row.get::<_, bool>(0)
            )
            .unwrap()
    );
    for id in [image, sample] {
        assert_eq!(knowledge.query_row("SELECT count(*) FROM document_messages JOIN documents USING(document_id) WHERE asset_id = ?1 AND origin = 'chat_upload'", [Uuid::parse_str(id).unwrap().as_bytes()], |row| row.get::<_, usize>(0)).unwrap(), 2);
    }
}

#[tokio::test]
async fn deleting_a_bot_removes_its_private_copy_and_preserves_another_bots_identical_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, VISION_MODEL).await;
    let owner = daemon.create(&client).await;
    let owner = bot_id(&owner);
    let survivor = daemon.create(&client).await;
    let survivor = bot_id(&survivor);

    let token = super::host_tools::pair(&daemon, &client, "Copies").await;
    let first = stage(&daemon, &client, owner, &token, "shared.txt", TEXT).await;
    let second = stage(&daemon, &client, survivor, &token, "shared.txt", TEXT).await;
    assert_ne!(first, second);
    let extra = stage(&daemon, &client, owner, &token, "exclusive.txt", "Ochre.").await;
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            owner,
            json!({
                "text": "Save both samples.", "attachments": [first, extra]
            }),
        )
        .await,
    );
    chat_reply(provider.next().await, &mut stream, "Saved both.").await;
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            survivor,
            json!({"text":"Keep my sample.", "attachments":[second]}),
        )
        .await,
    );
    chat_reply(provider.next().await, &mut stream, "Saved.").await;
    let owner_history = daemon.read(&client, owner).await;
    let survivor_history = daemon.read(&client, survivor).await;
    let copy = survivor_history["messages"][0]["attachments"][0]["id"]
        .as_str()
        .unwrap();
    let attachments = &owner_history["messages"][0]["attachments"];
    let shared = attachments[0]["id"].as_str().unwrap();
    let exclusive = attachments[1]["id"].as_str().unwrap();
    daemon.stop().await;

    let daemon = start(&db, &provider, VISION_MODEL).await;
    assert_eq!(
        download(&daemon, &client, survivor, shared).await.status(),
        StatusCode::NOT_FOUND
    );
    let shared_bytes = download(&daemon, &client, survivor, copy).await;
    assert_eq!(shared_bytes.text().await.unwrap(), TEXT);
    let response = client
        .delete(format!("{}/bots/{owner}", daemon.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        download(&daemon, &client, owner, exclusive).await.status(),
        StatusCode::NOT_FOUND
    );
    daemon.stop().await;

    let fixture = rusqlite::Connection::open(&db).unwrap();
    let remaining: bool = fixture
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM attachments WHERE id = ?1)",
            [Uuid::parse_str(exclusive).unwrap().as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!remaining, "the unreferenced attachment bytes were removed");
    drop(fixture);
    let daemon = start(&db, &provider, VISION_MODEL).await;
    assert_eq!(
        download(&daemon, &client, owner, shared).await.status(),
        StatusCode::NOT_FOUND
    );
    let shared_bytes = download(&daemon, &client, survivor, copy).await;
    assert_eq!(shared_bytes.text().await.unwrap(), TEXT);
    daemon.stop().await;
}

#[tokio::test]
async fn warns_about_unsupported_images_and_keeps_the_message() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    let daemon = start(&db, &provider, "gpt-3.5-turbo").await;
    let bot = daemon.create(&client).await;
    let bot = bot_id(&bot);
    let before = daemon.snapshot(&client, bot).await;
    let cursor = before["cursor"].as_str().unwrap().parse().unwrap();
    let text = "  Explain the failed samples.  ";
    let token = super::host_tools::pair(&daemon, &client, "Warnings").await;
    let pixel = stage(
        &daemon,
        &client,
        bot,
        &token,
        "pixel.png",
        STANDARD.decode(PNG).unwrap(),
    )
    .await;
    let sample = stage(&daemon, &client, bot, &token, "sample.txt", TEXT).await;
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            bot,
            json!({"text":text,"attachments":[pixel,sample]}),
        )
        .await,
    );
    let message = &daemon.read(&client, bot).await["messages"][0];
    assert_eq!(message["text"], text);
    let warning = stream.expect("attachment_warning").await;
    assert_eq!(warning["code"], "attachment_model_unsupported");
    assert_eq!(warning["attachmentId"], message["attachments"][0]["id"]);
    assert_eq!(message["attachments"][0]["available"], true);
    let id = stream.cursor.expect("warnings have a durable event ID");
    assert!(id > cursor);
    let call = provider.next().await;
    let refs = inline_references(
        &call.chat_messages()[0]["content"][2],
        &["pixel.png", "sample.txt"],
    );
    assert_eq!(
        call.chat_messages()[0]["content"],
        json!([
            {"type": "text", "text": text.trim()}, {"type": "text", "text": TEXT}, refs
        ])
    );
    chat_reply(call, &mut stream, "The text sample is cobalt").await;

    let mut replay = daemon.events(&client, bot, cursor).await;
    assert_eq!(replay.until("attachment_warning").await, warning);
    assert_eq!(replay.cursor, Some(id));
    let snapshot = daemon.snapshot(&client, bot).await;
    let items = super::timeline_items(&snapshot);
    assert_eq!(items.len(), 2, "only the user message and Bot reply remain");
    assert!(items.iter().all(|item| item["kind"] == "message"));

    daemon.stop().await;
}

#[tokio::test]
async fn forwards_text_and_image_through_an_unlisted_messages_alias() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory
        .path()
        .join("conversation/.metheus/metheus.sqlite3");
    let client = http_client();
    let mut provider = Provider::start().await;
    super::provision_settings(&db);
    let daemon = Daemon::launch(super::settings_command(&db, &provider)).await;
    super::put_settings(
        &client,
        &daemon,
        json!({
            "provider": "anthropic", "model": super::MESSAGES_MODEL, "apiKey": super::ANTHROPIC_KEY
        }),
        StatusCode::OK,
    )
    .await;
    let bot = daemon.create(&client).await;
    let token = super::host_tools::pair(&daemon, &client, "Messages").await;
    let sample = stage(&daemon, &client, bot_id(&bot), &token, "sample.txt", TEXT).await;
    let pixel = stage(
        &daemon,
        &client,
        bot_id(&bot),
        &token,
        "pixel.png",
        STANDARD.decode(PNG).unwrap(),
    )
    .await;
    let mut stream = ReplyStream::new(
        send(
            &daemon,
            &client,
            bot_id(&bot),
            json!({
                "text": "What are the sample and pixel colors?", "attachments": [sample, pixel]
            }),
        )
        .await,
    );
    let call = provider.next().await;
    call.assert_request(
        super::MESSAGES_PATH,
        super::MESSAGES_MODEL,
        super::ANTHROPIC_KEY,
    );
    assert_eq!(
        call.body["messages"][0],
        json!({"role": "user", "content": [
            {"type": "text", "text": "What are the sample and pixel colors?"},
            {"type": "text", "text": TEXT},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG}},
            inline_references(&call.body["messages"][0]["content"][3], &["sample.txt", "pixel.png"])
        ]})
    );
    call.messages_reply("Cobalt and red").await;

    assert_eq!(stream.expect("committed").await["text"], "Cobalt and red");
    assert!(stream.next().await.is_none());
    daemon.stop().await;
}
