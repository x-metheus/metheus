use super::*;
use crate::store::knowledge::{DocumentSource, KnowledgeIndex, NewDocument, ParseStatus};

fn linked(title: &str, kind: &str, parse_status: ParseStatus) -> NewDocument {
    NewDocument {
        id: Uuid::new_v4(),
        title: title.into(),
        kind: kind.into(),
        caption: Some("季度 inventory".into()),
        source_uri: None,
        source: DocumentSource::WorkspaceLink {
            root_id: "private-root".into(),
            relative_path: format!("private-folder/{title}"),
            authorized_at: 1,
        },
        parse_status,
        parser_version: "v1".into(),
    }
}

#[tokio::test]
async fn library_metadata_matches_visible_items_only_in_the_owning_bot() -> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let device = fixture.pair("Library desktop").await;
    let index = fixture.store.knowledge_index(fixture.bot);
    let document = linked("scans.pdf", "file", ParseStatus::NeedsOcr);
    let id = document.id;
    index.add(document).await?;
    let other = fixture.store.create_bot("Other".into()).await?.id;
    let get = |bot, suffix: String| {
        fixture
            .client
            .get(format!("{}/bots/{bot}/library{suffix}", fixture.remote))
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .bearer_auth(device["token"].as_str().unwrap())
            .send()
    };
    let metadata = get(fixture.bot, format!("/{id}"))
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let item = &metadata["item"];
    assert_eq!(metadata["bot_id"], json!(fixture.bot));
    assert_eq!(metadata["library_revision"], 1);
    assert_eq!(item["document_id"], json!(id));
    assert_eq!(item["document_revision"], 1);
    assert_eq!(item["filename"], "scans.pdf");
    assert_eq!(item["origin"], "workspace_link");
    assert_eq!(item["storage_mode"], "workspace_link");
    assert_eq!(item["source_status"], "available");
    assert_eq!(item["parse_status"], "needs_ocr");
    assert_eq!(item["ocr_status"], "not_requested");
    assert_eq!(item["embed_status"], "pending");
    assert_eq!(
        item["available_actions"],
        json!(["preview", "disconnect", "remove"])
    );
    assert!(!metadata.to_string().contains("private-"));
    let page = get(fixture.bot, String::new())
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(page["items"], json!([item]));
    let created = chrono::DateTime::parse_from_rfc3339(item["created_local"].as_str().unwrap())?;
    assert_eq!(
        created.timestamp_millis(),
        item["created_at"].as_i64().unwrap()
    );
    let delete = |bot| {
        fixture
            .client
            .delete(format!("{}/bots/{bot}/library/{id}", fixture.remote))
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .bearer_auth(device["token"].as_str().unwrap())
            .send()
    };
    for (bot, code) in [
        (other, "library_document_not_found"),
        (Uuid::nil(), "bot_not_found"),
    ] {
        for response in [get(bot, format!("/{id}")).await?, delete(bot).await?] {
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response.json::<Value>().await?["code"], code);
        }
    }
    assert_eq!(delete(fixture.bot).await?.status(), StatusCode::NO_CONTENT);
    assert_eq!(delete(fixture.bot).await?.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        get(fixture.bot, format!("/{id}")).await?.status(),
        StatusCode::NOT_FOUND
    );
    let page = get(fixture.bot, String::new())
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(page["library_revision"], 2);
    assert_eq!(page["items"], json!([]));
    Ok(())
}

#[tokio::test]
async fn library_browse_and_search_filter_before_paging_and_reject_stale_cursors()
-> anyhow::Result<()> {
    let fixture = Fixture::start().await;
    let device = fixture.pair("Library desktop").await;
    let token = device["token"].as_str().unwrap();
    let index = fixture.store.knowledge_index(fixture.bot);
    for doc in [
        linked(
            "inventory inventory inventory.pdf",
            "file",
            ParseStatus::UnsupportedPending,
        ),
        linked("summary.txt", "file", ParseStatus::Failed),
        linked("photo.jpg", "image", ParseStatus::Pending),
    ] {
        index.add(doc).await?;
    }
    let other = fixture.store.create_bot("Other".into()).await?.id;
    let url = |bot| format!("{}/bots/{bot}/library", fixture.remote);
    let browse = |query: &str| {
        fixture
            .client
            .get(format!("{}?{query}", url(fixture.bot)))
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .bearer_auth(token)
            .send()
    };
    let search = |bot, input: Value| {
        fixture
            .client
            .post(format!("{}/search", url(bot)))
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .bearer_auth(token)
            .json(&input)
            .send()
    };
    let first = browse("filter=files&limit=1")
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(first["items"][0]["title"], "summary.txt");
    let next = first["next_cursor"].as_str().unwrap();
    let second = browse(&format!("filter=files&limit=1&cursor={next}"))
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(second["items"][0]["parse_status"], "unsupported_pending");
    assert_eq!(second["next_cursor"], Value::Null);
    let media = search(fixture.bot, json!({"query":"季度", "filter":"media"}))
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(media["items"].as_array().unwrap().len(), 1);
    assert_eq!(media["items"][0]["title"], "photo.jpg");
    let mut input = json!({"query":"inventory", "filter":"files", "limit":1});
    let ranked = search(fixture.bot, input.clone())
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(ranked["items"], second["items"]);
    assert_eq!(ranked["library_revision"], 3);
    assert_eq!(ranked["mode"], "lexical_only");
    assert!(ranked["note"].as_str().is_some_and(|note| !note.is_empty()));
    assert!(first.get("mode").is_none());
    input["cursor"] = ranked["next_cursor"].clone();
    let rest = search(fixture.bot, input.clone())
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(rest["items"], first["items"]);
    for (bot, body) in [
        (other, input.clone()),
        (
            fixture.bot,
            json!({"query":"季度", "filter":"files", "cursor":input["cursor"]}),
        ),
        (
            fixture.bot,
            json!({"query":"inventory", "filter":"media", "cursor":input["cursor"]}),
        ),
    ] {
        assert_eq!(search(bot, body).await?.status(), StatusCode::BAD_REQUEST);
    }
    index
        .add(linked("new.txt", "file", ParseStatus::Pending))
        .await?;
    let stale = search(fixture.bot, input).await?;
    assert_eq!(stale.status(), StatusCode::BAD_REQUEST);
    assert_eq!(stale.json::<Value>().await?["field"], "cursor");

    let mut manual = linked("guide.md", "file", ParseStatus::Pending);
    manual.parser_version = crate::store::knowledge::TEXT_PARSER_VERSION.into();
    index.add(manual).await?;
    index
        .parse_next_text(|_| async {
            Ok(b"# Outer\nwrap the parcel\n\n# Inner\nweigh the parcel".to_vec())
        })
        .await?;
    let page = search(fixture.bot, json!({"query":"parcel", "limit":1}))
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(page["mode"], "lexical_only");
    assert_eq!(page["items"][0]["title"], "guide.md");
    assert_eq!(page["next_cursor"], Value::Null);
    assert!(!page.to_string().contains("weigh"));
    Ok(())
}

#[tokio::test]
async fn library_queries_require_a_paired_device_and_bound_page_and_search_inputs() {
    let fixture = Fixture::start().await;
    let device = fixture.pair("Library desktop").await;
    let token = device["token"].as_str().unwrap();
    let url = format!("{}/bots/{}/library", fixture.remote, fixture.bot);
    let get = |suffix: &str| {
        fixture
            .client
            .get(format!("{url}{suffix}"))
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
    };
    let search = |query: &str| {
        fixture
            .client
            .post(format!("{url}/search"))
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
            .json(&json!({"query":query}))
    };
    for request in [get(""), get(&format!("/{}", Uuid::nil())), search("budget")] {
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let local = url.replace(&fixture.remote, &fixture.url);
    assert_eq!(
        fixture
            .client
            .get(local)
            .bearer_auth(&fixture.operator)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    for request in [
        get("?filter=private"),
        get("?limit=0"),
        get("?limit=101"),
        get("?cursor=bad"),
        get("?query=private"),
        search(&"文".repeat(129)),
    ] {
        let response = request.bearer_auth(token).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.json::<Value>().await.unwrap()["code"],
            "request_invalid"
        );
    }
    for request in [
        get(""),
        get("?filter=all&limit=100"),
        search(&"文".repeat(128)),
    ] {
        let response = request
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let mut expected = json!({
            "bot_id":fixture.bot, "library_revision":0, "items":[], "next_cursor":null
        });
        if response.url().path().ends_with("/search") {
            expected["mode"] = json!("lexical_only");
            expected["note"] = json!("Semantic search is unavailable. Results use keywords only.");
        }
        let mut result = response.json::<Value>().await.unwrap();
        let now = result.as_object_mut().unwrap().remove("local_now").unwrap();
        chrono::DateTime::parse_from_rfc3339(now.as_str().unwrap()).unwrap();
        assert_eq!(result, expected);
    }
}
