//! Script the provider's choices. Check only evidence the daemon really returns and commits.

#[path = "library_tools/collaboration.rs"]
mod collaboration;

use super::{
    Daemon, Provider, ProviderCall, ReplyStream, attachments, bot_id, chat_reply,
    committed_message, host_tools, http_client, scheduled_tasks::tool_definition, timeline_items,
    tool_discovery_search::load_native,
};
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
async fn transcription_from_chat_waits_for_a_paired_human_and_shares_the_library_cache()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let daemon = Daemon::start_with_model(
        &dir.path().join(".metheus/metheus.sqlite3"),
        &provider,
        "gpt-4.1-mini",
    )
    .await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let receipt: Value = attachments::upload(
        &client,
        &url,
        &token,
        "library",
        Uuid::new_v4(),
        "columns.pdf",
    )
    .body(
        include_bytes!("../../../../crates/daemon-core/tests/fixtures/pdf/columns.pdf").as_slice(),
    )
    .send()
    .await?
    .error_for_status()?
    .json()
    .await?;
    let id: Uuid = serde_json::from_value(receipt["document_id"].clone())?;
    let metadata = attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
    assert_eq!(
        metadata["item"]["available_actions"],
        json!(["preview", "open", "remove", "transcribe"])
    );
    let action = format!("{url}/library/{id}/transcription");
    let scope = json!({"document_revision":1,"selection":{"kind":"current","value":1}});
    let quote = || {
        client
            .post(format!("{action}/plan"))
            .bearer_auth(&token)
            .json(&scope)
    };
    let plan: Value = quote().send().await?.error_for_status()?.json().await?;
    assert_eq!(plan["send_pages"], json!([1]));
    let mut events = ReplyStream::new(
        client
            .get(format!("{url}/events"))
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?,
    );
    let mut reply = ReplyStream::new(
        daemon
            .send(&client, bot, "Please transcribe the first page visually.")
            .await,
    );
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "library_transcribe").await;
    call.tools(&[(
        "scan",
        "library_transcribe",
        json!({"document_id":id,"document_revision":1,"pages":[1]}),
    )])
    .await;
    let pending = host_tools::approval(&mut events).await;
    assert_eq!(pending["display"]["plan"], plan);
    assert_eq!(pending["status"], "pending");
    for expected in [
        "columns.pdf",
        "gpt-4.1-mini",
        "[1]",
        &plan["max_tokens"].to_string(),
        &id.to_string(),
    ] {
        assert!(
            pending["operation"].as_str().unwrap().contains(expected),
            "{pending}"
        );
    }
    let status: Value = client
        .get(&action)
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(status["active_requests"][0], pending["id"]);
    client
        .post(format!(
            "{url}/approvals/{}",
            pending["id"].as_str().unwrap()
        ))
        .bearer_auth(&token)
        .json(&json!({"decision":"approve"}))
        .send()
        .await?
        .error_for_status()?;
    let image = provider.next().await;
    assert!(image.body.to_string().contains("data:image/png;base64,"));
    image
        .text(r#"{"title":"Balance sheet","markdown":"QuayDue 599"}"#)
        .await;
    let call = provider.next().await;
    assert!(output(&call, "scan").contains("completed_pages"));
    let call = load_native(&mut provider, call, "library_search").await;
    call.tools(&[("find", "library_search", json!({"query":"QuayDue"}))])
        .await;
    let call = provider.next().await;
    let evidence: Value = serde_json::from_str(&output(&call, "find"))?;
    assert_eq!(evidence["hits"][0]["extraction_method"], "vlm");
    assert!(
        evidence["hits"][0]["verification"]
            .as_str()
            .unwrap()
            .contains("uncertain")
    );
    chat_reply(call, &mut reply, "The amount is uncertain.").await;
    let hit: Value = quote().send().await?.error_for_status()?.json().await?;
    assert_eq!(hit["max_tokens"], 0);
    // Reconnecting on another desktop can cancel even while the first client
    // is waiting for approval. A stale approval cannot restart that operation.
    let peer = host_tools::pair(&daemon, &client, "Tablet").await;
    let _resolved = host_tools::approval(&mut events).await;
    let post = client.post(&action).bearer_auth(&token).json(&scope).send();
    let cancel = async {
        let approval = host_tools::approval(&mut events).await;
        assert_eq!(approval["display"]["plan"]["max_tokens"], 0);
        let id = approval["id"].as_str().unwrap();
        let response = client
            .delete(format!("{action}/{id}"))
            .bearer_auth(&peer)
            .send()
            .await?;
        assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
        anyhow::Ok(())
    };
    let (response, cancelled) = tokio::join!(post, cancel);
    cancelled?;
    assert_eq!(response?.status(), reqwest::StatusCode::CONFLICT);
    let status: Value = client
        .get(&action)
        .bearer_auth(&peer)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(status["completed_pages"], json!([1]));
    assert_eq!(status["active_requests"], json!([]));
    Ok(())
}

#[tokio::test]
async fn repeated_attachment_can_be_read_directly_but_not_by_a_subagent() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        host_tools::start_for_model(dir.path(), &provider, super::FULL_CONTEXT_MODEL).await;
    std::fs::write(workspace.join("private.txt"), "Private workspace draft")?;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let report = attachments::stage(
        &daemon,
        &client,
        bot,
        &token,
        "north.md",
        format!(
            "# North\n\nPrivate report code Kestrel. {}",
            "Revenue ".repeat(9000)
        ),
    )
    .await;
    let mut first = None;
    for prompt in [
        "What is the reference in north.md?",
        "Check this attachment again.",
    ] {
        let mut stream = ReplyStream::new(
            attachments::send(
                &daemon,
                &client,
                bot,
                json!({"text":prompt, "attachments":[report]}),
            )
            .await,
        );
        let call = provider.next().await;
        let summary: Value = serde_json::from_str(
            call.chat_messages().last().unwrap()["content"][1]["text"]
                .as_str()
                .unwrap(),
        )?;
        let id: Uuid = serde_json::from_value(summary["document_id"].clone())?;
        assert_eq!(*first.get_or_insert(id), id);
        attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
        let call = load_native(&mut provider, call, "library_read").await;
        call.tools(&[(
            "open",
            "library_read",
            json!({"document_id":id, "chunk_index":1}),
        )])
        .await;
        let call = provider.next().await;
        let page: Value = serde_json::from_str(&output(&call, "open"))?;
        assert_eq!(page["more"], true);
        assert_eq!(page["chunks"].as_array().unwrap().len(), 3);
        let passage = page["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|part| part["text"].as_str().unwrap().contains("Kestrel"))
            .expect("the requested window contains the report code");
        let marker = passage["citation"].as_str().unwrap();
        call.text(&format!("Kestrel{marker}")).await;
        let committed = stream.until("committed").await;
        assert_eq!(
            committed["citations"][0]["documentId"],
            summary["document_id"]
        );
    }
    let history = daemon.read(&client, bot).await;
    let reader = daemon.create(&client).await;
    let mut provenance = ReplyStream::new(
        daemon
            .send(
                &client,
                bot_id(&reader),
                "我之前把 north.md 发给谁了？发过几次？",
            )
            .await,
    );
    let call = provider.next().await;
    assert!(tool_definition(&call, "ask_bot").is_none());
    let call = load_native(&mut provider, call, "ask_bot").await;
    let call = load_native(&mut provider, call, "library_search").await;
    let query = json!({"query":"NORTH.md", "scope":"source_bot", "kind":"files"});
    call.tools(&[("locate", "library_search", query.clone())])
        .await;
    let call = provider.next().await;
    assert!(!call.body.to_string().contains("Kestrel"));
    let page: Value = serde_json::from_str(&output(&call, "locate"))?;
    let messages = &history["messages"];
    let hit = &page["hits"][0];
    let link = hit["source_link"].as_str().expect("navigation marker");
    assert!(link.starts_with("[[source:"));
    assert!(hit.get("citation").is_none());
    assert_eq!(
        page,
        json!({"hits":[{
            "document_id":first, "bot_id":bot, "bot_name":owner["name"], "kind":"file",
            "title":"north.md", "locator":"north.md", "created_at":hit["created_at"],
            "source_link":link,
            "source_message_ids":[messages[2]["id"], messages[0]["id"]],
            "source_message_created_at":hit["source_message_created_at"],
        }]})
    );
    assert_eq!(
        hit["source_message_created_at"].as_array().unwrap().len(),
        2
    );
    assert!(hit["created_at"].is_string());
    call.text(&format!(
        "发过两次。{link}[[source:{}]]{}",
        Uuid::new_v4(),
        link.replace("source:", "cite:")
    ))
    .await;
    let committed = provenance.until("committed").await;
    assert_eq!(committed["text"], "发过两次。");
    assert!(committed.get("citations").is_none());
    let links = committed["sourceLinks"].as_array().unwrap();
    assert_eq!(links.len(), 1);
    let target = &links[0];
    assert_eq!(target["botId"], bot);
    assert_eq!(target["messageId"], messages[2]["id"]);
    let source_path = format!(
        "{}/bots/{}/messages/{}/sources/{}",
        daemon.url,
        bot_id(&reader),
        committed["id"],
        target["id"].as_str().unwrap()
    );
    let resolve = || client.get(&source_path).bearer_auth(&token).send();
    assert_eq!(
        resolve().await?.error_for_status()?.json::<Value>().await?,
        *target
    );
    assert!(!target.to_string().contains("Kestrel"));
    assert_eq!(
        daemon.read(&client, bot_id(&reader)).await["messages"][1]["sourceLinks"],
        committed["sourceLinks"]
    );

    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot, "Delegate a permissions check.")
            .await,
    );
    let prompt = "Check your available tools";
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description":"Permissions", "prompt":prompt}),
        )])
        .await;
    let (root, mut child) = provider.delegated_calls(prompt).await;
    chat_reply(root, &mut stream, "Checking.").await;
    for name in [
        "library_read",
        "library_search",
        "library_save",
        "library_transcribe",
        "ask_bot",
    ] {
        let (next, result) = super::scheduled_tasks::discovery::search(
            &mut provider,
            child,
            name,
            json!({"source":"builtin", "query":name,"intent":"load"}),
        )
        .await;
        assert_ne!(result["status"], "loaded", "{result}");
        assert!(tool_definition(&next, name).is_none());
        child = next;
    }
    child
        .tools(&[
            ("guess", "library_read", json!({"document_id":first})),
            (
                "forward",
                "ask_bot",
                json!({"recipient":bot_id(&reader),"task":"Answer me","output":"answer"}),
            ),
            (
                "archive",
                "library_save",
                json!({"mode":"snapshot","path":"private.txt"}),
            ),
        ])
        .await;
    let child = provider.next().await;
    assert!(!output(&child, "guess").contains("Kestrel"));
    assert!(!output(&child, "forward").contains("request_id"));
    assert!(!output(&child, "archive").contains("document_id"));
    child.text("Unavailable.").await;
    provider.next().await.text("Checked.").await;
    client
        .delete(format!("{url}/library/{}", first.unwrap()))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(resolve().await?.status(), reqwest::StatusCode::NOT_FOUND);
    let mut check = ReplyStream::new(daemon.send(&client, bot_id(&reader), "现在还在吗？").await);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "library_search").await;
    call.tools(&[("removed", "library_search", query)]).await;
    let call = provider.next().await;
    assert_eq!(
        serde_json::from_str::<Value>(&output(&call, "removed"))?,
        json!({"hits":[]})
    );
    chat_reply(call, &mut check, "文件已移除。").await;
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn library_save_rejects_denial_and_a_replaced_workspace_during_approval() -> anyhow::Result<()>
{
    use host_tools::{NO_MATCH, approval, review};
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        host_tools::start_automatic(dir.path(), &provider, super::FULL_CONTEXT_MODEL).await;
    std::fs::write(workspace.join("draft.txt"), "Original draft")?;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reviewer").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let mut events = daemon.events(&client, bot, 0).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "Summarize my draft.").await);
    let first = provider.next().await;
    let mut call = load_native(&mut provider, first, "library_save").await;
    for (mode, decision, status, resolution) in [
        ("snapshot", "deny", reqwest::StatusCode::ACCEPTED, "denied"),
        (
            "workspace_link",
            "deny",
            reqwest::StatusCode::ACCEPTED,
            "denied",
        ),
        (
            "workspace_link",
            "approve",
            reqwest::StatusCode::CONFLICT,
            "stale",
        ),
        (
            "snapshot",
            "approve",
            reqwest::StatusCode::CONFLICT,
            "stale",
        ),
    ] {
        let attempt = format!("{mode}_{decision}");
        call.tools(&[(
            &attempt,
            "library_save",
            json!({"mode":mode,"path":"draft.txt"}),
        )])
        .await;
        if mode == "snapshot" {
            review(&mut provider, NO_MATCH).await;
        }
        let pending = approval(&mut events).await;
        assert_eq!(pending["status"], "pending");
        assert_eq!(pending["tool"], "library_save");
        let kind = if mode == "snapshot" {
            "workspace_snapshot"
        } else {
            "workspace_link"
        };
        assert_eq!(pending["display"], json!({"kind":kind, "path":"draft.txt"}));
        let operation = pending["operation"].as_str().unwrap();
        assert!(operation.contains("draft.txt"));
        assert!(operation.contains(if mode == "snapshot" {
            "snapshot"
        } else {
            "ongoing"
        }));
        if decision == "approve" {
            std::fs::rename(&workspace, dir.path().join(mode))?;
            std::fs::create_dir(&workspace)?;
            std::fs::write(workspace.join("draft.txt"), "Different draft")?;
        }
        let id = pending["id"].as_str().unwrap();
        let response = client
            .post(format!("{url}/approvals/{id}"))
            .bearer_auth(&token)
            .json(&json!({"decision":decision}))
            .send()
            .await?;
        assert_eq!(response.status(), status);
        assert_eq!(approval(&mut events).await["status"], resolution);
        call = provider.next().await;
        assert!(output(&call, &attempt).contains("denied or its approval expired"));
    }
    chat_reply(call, &mut stream, "No copy saved.").await;
    let page: Value = client
        .get(format!("{url}/library"))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["items"], json!([]));
    assert_eq!(page["library_revision"], 0);
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn paired_link_previews_use_the_live_revision_and_stop_on_revocation() -> anyhow::Result<()> {
    use base64::Engine;
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        host_tools::start_automatic(dir.path(), &provider, super::FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Viewer").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let mut events = daemon.events(&client, bot, 0).await;
    let png = base64::engine::general_purpose::STANDARD.decode(attachments::PNG)?;
    std::fs::write(workspace.join("receipt.png"), &png)?;
    std::fs::write(
        workspace.join("scan.pdf"),
        include_bytes!("../../../../crates/daemon-core/tests/fixtures/pdf/scan.pdf"),
    )?;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, bot, "Follow changes to both scans in my Library.")
            .await,
    );
    let first = provider.next().await;
    let mut call = load_native(&mut provider, first, "library_save").await;
    for (name, suffix) in [("receipt.png", "image"), ("scan.pdf", "pages/1")] {
        call.tools(&[(
            name,
            "library_save",
            json!({"mode":"workspace_link", "path":name}),
        )])
        .await;
        let pending = host_tools::approval(&mut events).await;
        assert_eq!(
            pending["display"],
            json!({"kind":"workspace_link", "path":name})
        );
        client
            .post(format!(
                "{url}/approvals/{}",
                pending["id"].as_str().unwrap()
            ))
            .bearer_auth(&token)
            .json(&json!({"decision":"approve"}))
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(host_tools::approval(&mut events).await["status"], "allowed");
        call = provider.next().await;
        let saved: Value = serde_json::from_str(&output(&call, name))?;
        let item = format!("{url}/library/{}", saved["document_id"].as_str().unwrap());
        let preview = || {
            client
                .get(format!("{item}/revisions/1/{suffix}"))
                .bearer_auth(&token)
                .send()
        };
        let response = preview().await?.error_for_status()?;
        assert_eq!(response.headers()["content-type"], "image/png");
        let data = response.bytes().await?;
        assert!(data.starts_with(b"\x89PNG"));
        if suffix == "image" {
            assert_eq!(data, png);
        }
        client
            .delete(format!("{item}/authorization"))
            .bearer_auth(&token)
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(preview().await?.status(), reqwest::StatusCode::NOT_FOUND);
    }
    chat_reply(call, &mut stream, "Reviewed").await;
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn workspace_link_requires_human_consent_tracks_edits_and_stays_revoked_after_restart()
-> anyhow::Result<()> {
    use host_tools::{approval, pair};
    use reqwest::StatusCode;
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        host_tools::start_automatic(dir.path(), &provider, super::FULL_CONTEXT_MODEL).await;
    let client = http_client();
    let reviewer = pair(&daemon, &client, "Reviewer").await;
    let token = pair(&daemon, &client, "Reader").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let mut events = daemon.events(&client, bot, 0).await;
    std::fs::create_dir(workspace.join("internal"))?;
    let file = workspace.join("internal/orders.md");
    std::fs::write(&file, "Juniper stock 230")?;
    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                bot,
                "Keep following changes in internal/orders.md in the Library.",
            )
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "library_save").await;
    call.tools(&[(
        "follow",
        "library_save",
        json!({"mode":"workspace_link","path":"internal/orders.md"}),
    )])
    .await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    assert!(pending["operation"].as_str().unwrap().contains("ongoing"));
    client
        .post(format!(
            "{url}/approvals/{}",
            pending["id"].as_str().unwrap()
        ))
        .bearer_auth(&reviewer)
        .json(&json!({"decision":"approve"}))
        .send()
        .await?
        .error_for_status()?;
    let call = provider.next().await;
    let saved: Value = serde_json::from_str(&output(&call, "follow"))?;
    assert_eq!(saved["mode"], "workspace_link");
    assert!(!saved.to_string().contains("internal"));
    let id: Uuid = serde_json::from_value(saved["document_id"].clone())?;
    let item = attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
    assert_eq!(item["item"]["storage_mode"], "workspace_link");
    assert!(item["item"]["asset_id"].is_null());
    assert!(!item.to_string().contains("internal"));
    let preview = |revision| {
        client
            .post(format!("{url}/library/{id}/preview"))
            .bearer_auth(&token)
            .json(&json!({"documentRevision": revision}))
            .send()
    };
    assert!(
        preview(1)
            .await?
            .error_for_status()?
            .text()
            .await?
            .contains("Juniper")
    );
    let call = load_native(&mut provider, call, "library_search").await;
    call.tools(&[("find", "library_search", json!({"query":"Juniper"}))])
        .await;
    let call = provider.next().await;
    let found: Value = serde_json::from_str(&output(&call, "find"))?;
    let marker = found["hits"][0]["citation"].as_str().unwrap();
    let mut changes = daemon.notifications(&client, &token).await;
    std::fs::write(&file, "Thyme stock 180")?;
    // No Library requests between the edit and the paired desktop event.
    assert_eq!(changes.until("library_changed").await["bot_id"], bot);
    assert_eq!(preview(1).await?.status(), StatusCode::NOT_FOUND);
    let item = attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
    assert_eq!(item["item"]["document_revision"], 2);
    assert!(
        preview(2)
            .await?
            .error_for_status()?
            .text()
            .await?
            .contains("Thyme")
    );
    call.tools(&[("stale", "library_search", json!({"query":"Juniper"}))])
        .await;
    let call = provider.next().await;
    assert!(!output(&call, "stale").contains("Juniper stock"));
    call.text(&format!("Updated.{marker}")).await;
    assert!(stream.until("committed").await.get("citations").is_none());
    daemon.stop().await;
    let db = dir.path().join("conversation/.metheus/metheus.sqlite3");
    std::fs::write(&file, "Rosemary stock 700")?;
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let url = format!("{}/bots/{bot}", daemon.url);
    let item = attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
    assert_eq!(item["item"]["document_revision"], 3);
    let mut changes = daemon.notifications(&client, &token).await;
    let path = format!("{url}/library/{id}");
    let revoke = client
        .delete(format!("{path}/authorization"))
        .bearer_auth(&reviewer)
        .send()
        .await?;
    assert_eq!(revoke.status(), StatusCode::NO_CONTENT);
    assert_eq!(changes.until("library_changed").await["bot_id"], bot);
    assert_eq!(
        client
            .post(format!("{path}/preview"))
            .bearer_auth(&token)
            .json(&json!({"documentRevision":3}))
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    daemon.stop().await;
    std::fs::write(&file, "Private replacement")?;
    let daemon = Daemon::start_with_model(&db, &provider, super::FULL_CONTEXT_MODEL).await;
    let path = format!("{}/bots/{bot}/library/{id}", daemon.url);
    let metadata: Value = client
        .get(&path)
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(metadata["item"]["source_status"], "disconnected");
    assert_eq!(metadata["item"]["available_actions"], json!(["remove"]));
    client
        .delete(&path)
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?;
    client
        .delete(format!("{}/bots/{bot}", daemon.url))
        .send()
        .await?
        .error_for_status()?;
    daemon.stop().await;
    assert_eq!(std::fs::read_to_string(file)?, "Private replacement");
    Ok(())
}

#[tokio::test]
async fn library_save_refuses_unsafe_files_and_unrecognized_modes() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut provider = Provider::start().await;
    let (daemon, workspace) =
        host_tools::start_for_model(dir.path(), &provider, super::FULL_CONTEXT_MODEL).await;
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "Never archive this")?;
    std::fs::write(workspace.join("valid.txt"), "Local draft")?;
    std::fs::write(workspace.join("broken.pdf"), "Invalid PDF")?;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), "Archive a file.").await);
    let first = provider.next().await;
    let mut call = load_native(&mut provider, first, "library_save").await;
    let mut invalid = vec![
        (
            json!({"mode":"workspace_link","path":"../outside.txt"}),
            "relative file path",
        ),
        (
            json!({"mode":"workspace_link","url":"https://example.org","path":"valid.txt"}),
            "only path",
        ),
        (json!({"mode":"workspace_link"}), "only path"),
        (
            json!({"mode":"snapshot","path":"../outside.txt"}),
            "relative file path",
        ),
        (
            json!({"mode":"snapshot","path":outside}),
            "relative file path",
        ),
        (
            json!({"mode":"snapshot","path":"broken.pdf"}),
            "invalid or unsupported",
        ),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, workspace.join("link.txt"))?;
        std::os::unix::fs::symlink(dir.path(), workspace.join("alias"))?;
        for path in ["link.txt", "alias/outside.txt"] {
            invalid.push((json!({"mode":"snapshot","path":path}), "without symlinks"));
        }
    }
    invalid.push((json!({"mode":"move","path":"valid.txt"}), "snapshot"));
    for (index, (args, expected)) in invalid.into_iter().enumerate() {
        let id = format!("reject_{index}");
        call.tools(&[(&id, "library_save", args)]).await;
        call = provider.next().await;
        let result = output(&call, &id);
        assert!(result.contains(expected), "{result}");
        assert!(!result.contains("document_id"));
    }
    chat_reply(call, &mut stream, "No files saved.").await;
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn spreadsheet_attachment_returns_exact_later_rows_and_binds_their_range()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&path, &provider).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let bytes = include_bytes!(
        "../../../../crates/daemon-core/src/store/knowledge/markdown/fixtures/ledger.xlsx"
    );
    let file =
        attachments::stage(&daemon, &client, bot, &token, "运费.xlsx", bytes.as_slice()).await;
    let mut stream = ReplyStream::new(
        attachments::send(
            &daemon,
            &client,
            bot,
            json!({"text":"What did the last outbound shipment cost?", "attachments":[file]}),
        )
        .await,
    );
    let call = provider.next().await;
    let summary: Value = serde_json::from_str(
        call.chat_messages().last().unwrap()["content"][1]["text"]
            .as_str()
            .unwrap(),
    )?;
    let id: Uuid = serde_json::from_value(summary["document_id"].clone())?;
    assert!(!summary.to_string().contains("Rotterdam"));
    attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
    let call = load_native(&mut provider, call, "library_search").await;
    call.tools(&[("find", "library_search", json!({"query":"Ledger"}))])
        .await;
    let call = provider.next().await;
    let search: Value = serde_json::from_str(&output(&call, "find"))?;
    let hit = &search["hits"][0];
    assert_eq!(hit["sheet"], "发运 Ledger");
    assert!(!hit.to_string().contains("Rotterdam"));
    let call = load_native(&mut provider, call, "library_read").await;
    let range = json!({"document_id":id,"document_revision":hit["document_revision"],"sheet":hit["sheet"],"row_start":6,"row_limit":1});
    let mut foreign_scope = range.clone();
    foreign_scope["scope"] = json!("source_bot");
    let mut mixed = range.clone();
    mixed["chunk_index"] = json!(0);
    call.tools(&[
        ("cells", "library_read", range),
        ("scope", "library_read", foreign_scope),
        ("mixed", "library_read", mixed),
    ])
    .await;
    let call = provider.next().await;
    for refused in ["scope", "mixed"] {
        assert!(!output(&call, refused).contains("Rotterdam"));
    }
    let cells = output(&call, "cells");
    let data: Value = serde_json::from_str(&cells)
        .unwrap_or_else(|e| panic!("expected structured row evidence, got {cells}: {e}"));
    assert_eq!(
        data["rows"],
        json!([["Rotterdam", "NL-9", "99.25", "quarantine"]])
    );
    let citation = data["citation"].as_str().unwrap();
    call.text(&format!("€99.25{citation}")).await;
    let committed = stream.until("committed").await;
    let bound = &committed["citations"][0];
    assert_eq!(bound["documentId"], id.to_string());
    assert_eq!(bound["documentRevision"], hit["document_revision"]);
    assert_eq!(bound["locator"]["sheet"], "发运 Ledger");
    assert_eq!(bound["locator"]["rowStart"], 6);
    assert_eq!(bound["locator"]["rowEnd"], 6);
    assert_eq!(bound["locator"]["cellRange"], "A6:D6");
    assert!(bound["locator"]["chunkIndex"].is_null());
    let preview = |locator: &Value| {
        client
            .post(format!("{url}/library/{id}/preview"))
            .bearer_auth(&token)
            .json(&json!({"documentRevision":bound["documentRevision"], "locator":locator}))
            .send()
    };
    let cells = preview(&bound["locator"])
        .await?
        .error_for_status()?
        .json::<String>()
        .await?;
    assert_eq!(cells, "A6\tRotterdam\nB6\tNL-9\nC6\t99.25\nD6\tquarantine");
    let mut wrong = bound["locator"].clone();
    wrong["cellRange"] = json!("A5:D5");
    assert_eq!(
        preview(&wrong).await?.status(),
        reqwest::StatusCode::NOT_FOUND
    );
    assert!(
        std::fs::read_dir(super::daemon_home(&path).join("workspace"))?
            .next()
            .is_none()
    );
    daemon.stop().await;
    Ok(())
}

#[tokio::test]
async fn removing_a_slide_after_an_interim_citation_prevents_new_citations() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&path, &provider).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let owner = daemon.create(&client).await;
    let bot = bot_id(&owner);
    let url = format!("{}/bots/{bot}", daemon.url);
    let deck = include_bytes!(
        "../../../../crates/daemon-core/src/store/knowledge/markdown/fixtures/dispatch.pptx"
    );
    let receipt: Value = attachments::upload(
        &client,
        &url,
        &token,
        "library",
        Uuid::new_v4(),
        "dispatch.pptx",
    )
    .body(deck.as_slice())
    .send()
    .await?
    .error_for_status()?
    .json()
    .await?;
    let id = serde_json::from_value(receipt["document_id"].clone())?;
    attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
    let mut stream = ReplyStream::new(daemon.send(&client, bot, "幻灯片中有哪些签收手续？").await);
    provider
        .next()
        .await
        .tools(&[("find", "library_search", json!({"query":"签收手续"}))])
        .await;
    let call = provider.next().await;
    let page: Value = serde_json::from_str(&output(&call, "find"))?;
    let hit = &page["hits"][0];
    assert_eq!(hit["slide_number"], 3);
    assert!(hit["page_number"].is_null());
    let marker = hit["citation"].as_str().unwrap();
    call.text_and_tools(
        &format!("签收手续{marker}"),
        &[(
            "open",
            "library_read",
            json!({"document_id":id,"chunk_index":hit["chunk_index"]}),
        )],
    )
    .await;
    let interim = stream.until("committed").await;
    assert_eq!(interim["text"], "签收手续");
    let bound = &interim["citations"][0];
    assert_eq!(bound["locator"]["slideNumber"], 3);
    let preview = |locator: &Value| {
        client
            .post(format!("{url}/library/{id}/preview"))
            .bearer_auth(&token)
            .json(&json!({"documentRevision":bound["documentRevision"], "locator":locator}))
            .send()
    };
    let slide = preview(&bound["locator"])
        .await?
        .error_for_status()?
        .json::<String>()
        .await?;
    assert!(slide.contains("签收手续"));
    let mut wrong = bound["locator"].clone();
    wrong["slideNumber"] = json!(2);
    assert_eq!(
        preview(&wrong).await?.status(),
        reqwest::StatusCode::NOT_FOUND
    );
    let call = provider.next().await;
    assert!(output(&call, "open").contains("countersignature"));
    client
        .delete(format!("{url}/library/{id}"))
        .bearer_auth(&token)
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        preview(&bound["locator"]).await?.status(),
        reqwest::StatusCode::NOT_FOUND
    );
    call.text(&format!("File no longer available.{marker}"))
        .await;
    let final_reply = stream.until("committed").await;
    assert_eq!(final_reply["text"], "File no longer available.");
    assert!(final_reply.get("citations").is_none());
    let saved = daemon.snapshot(&client, bot).await;
    assert_eq!(
        timeline_items(&saved)[1]["message"]["citations"],
        interim["citations"]
    );
    daemon.stop().await;
    Ok(())
}

pub(super) fn output(call: &ProviderCall, id: &str) -> String {
    call.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["tool_call_id"] == id)
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn only_current_library_evidence_binds_claims_in_live_and_saved_replies() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(".metheus/metheus.sqlite3");
    let mut provider = Provider::start().await;
    let daemon = Daemon::start(&path, &provider).await;
    let client = http_client();
    let token = host_tools::pair(&daemon, &client, "Reader").await;
    let bot = daemon.create(&client).await;
    let other = daemon.create(&client).await;
    let owner = bot_id(&bot);
    let upload = async |bot: &str, name: &str, body: String| -> anyhow::Result<Uuid> {
        let url = format!("{}/bots/{bot}", daemon.url);
        let receipt: Value =
            attachments::upload(&client, &url, &token, "library", Uuid::new_v4(), name)
                .body(body)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
        let id = serde_json::from_value(receipt["document_id"].clone())?;
        attachments::wait_for_parse(&client, &token, &url, id, "ready").await?;
        Ok(id)
    };
    let current = upload(
        owner,
        "policy.md",
        format!(
            "# Rates\n\nMistral effective 2026: 42 EUR. {}",
            "Terms ".repeat(90)
        ),
    )
    .await?;
    let earlier = upload(
        owner,
        "annex.md",
        "# Rates\n\nMistral effective 2024: 32 EUR.".into(),
    )
    .await?;
    let foreign = upload(
        bot_id(&other),
        "confidential.md",
        "Mistral SECRET-FOREIGN 92 EUR".into(),
    )
    .await?;
    let mut draft = ReplyStream::new(
        daemon
            .send(&client, owner, "Write a birthday toast for Pat.")
            .await,
    );
    let first = provider.next().await;
    for tool in ["library_read", "library_search"] {
        assert!(tool_definition(&first, tool).is_none());
    }
    assert!(!first.body.to_string().contains("Mistral"));
    chat_reply(first, &mut draft, "To Pat!").await;
    let mut reply = ReplyStream::new(
        daemon
            .send(
                &client,
                owner,
                "Which Mistral rate applies under the policy and annex?",
            )
            .await,
    );
    let first = provider.next().await;
    let call = load_native(&mut provider, first, "library_search").await;
    call.tools(&[
        ("lookup", "library_search", json!({"query":"Mistral"})),
        (
            "images",
            "library_search",
            json!({"query":"Mistral", "kind":"media"}),
        ),
    ])
    .await;
    let call = provider.next().await;
    let results: Value = serde_json::from_str(&output(&call, "lookup"))?;
    assert_eq!(results["mode"], "lexical_only");
    assert!(results["note"].is_string());
    assert_eq!(
        serde_json::from_str::<Value>(&output(&call, "images"))?["hits"],
        json!([])
    );
    let hits = results["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    let hit = |id: Uuid| hits.iter().find(|h| h["document_id"] == json!(id)).unwrap();
    assert_eq!(hit(current)["section_path"], "Rates");
    assert_eq!(hit(current)["extraction_method"], "parser");
    assert_eq!(hit(current)["truncated"], true);
    assert!(hit(current)["snippet"].as_str().unwrap().chars().count() <= 480);
    let call = load_native(&mut provider, call, "library_read").await;
    call.tools(&[
        ("read", "library_read", json!({"document_id":current, "section_path":"Rates", "document_revision":hit(current)["document_revision"]})),
        ("foreign", "library_read", json!({"document_id":foreign})),
        ("scope", "library_read", json!({"document_id":current,"scope":"source_bot"})),
        ("stale", "library_read", json!({"document_id":current, "document_revision":99})),
    ]).await;
    let call = provider.next().await;
    assert!(!call.body.to_string().contains("SECRET-FOREIGN"));
    for id in ["foreign", "scope", "stale"] {
        let rejection = output(&call, id);
        assert!(
            !rejection.contains("42 EUR") && !rejection.contains("chunks"),
            "{rejection}"
        );
    }
    let read: Value = serde_json::from_str(&output(&call, "read"))?;
    let chunk = &read["chunks"][0];
    assert!(chunk["text"].as_str().unwrap().len() > 480);
    let verified = chunk["citation"]
        .as_str()
        .expect("turn-bound marker for retrieved passage");
    let old = hit(earlier)["citation"].as_str().unwrap();
    call.text(&format!(
        "📄 42 EUR{verified} vs 32 EUR{old}. Which applies?[[cite:{foreign}]]"
    ))
    .await;
    let committed = reply.until("committed").await;
    assert_eq!(committed["text"], "📄 42 EUR vs 32 EUR. Which applies?");
    let citations = committed["citations"].as_array().unwrap();
    assert_eq!(citations.len(), 2);
    for (citation, id, offset) in [(&citations[0], current, 9), (&citations[1], earlier, 19)] {
        assert_eq!(citation["afterUtf16"], offset);
        assert_eq!(citation["botId"], owner);
        assert_eq!(citation["documentId"], json!(id));
        assert_eq!(citation["documentRevision"], hit(id)["document_revision"]);
        assert_eq!(citation["locator"]["sectionPath"], "Rates");
    }
    let snapshot = daemon.snapshot(&client, owner).await;
    assert_eq!(
        timeline_items(&snapshot).last().unwrap()["message"],
        committed_message(&committed)
    );
    let mut later = ReplyStream::new(daemon.send(&client, owner, "Thank you.").await);
    provider
        .next()
        .await
        .text(&format!("You're welcome.{verified}"))
        .await;
    assert!(later.until("committed").await.get("citations").is_none());
    daemon.stop().await;
    let daemon = Daemon::start(&path, &provider).await;
    let history = daemon.read(&client, owner).await;
    assert_eq!(history["messages"][3], committed_message(&committed));
    daemon.stop().await;
    Ok(())
}
