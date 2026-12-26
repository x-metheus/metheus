use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::json;
use tempfile::NamedTempFile;

use super::*;
use crate::execution_scope::PermissionMode;
use crate::store::{Store, mcp::Publication, schema, vault::KeySource};

// Count access to the source columns, even if SQLite extracts just part of their JSON.
fn monitor(file: &NamedTempFile) -> (Registry, Arc<AtomicUsize>) {
    let key = KeySource::Fixture;
    let db = schema::open(file.path()).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    db.authorizer(Some(move |context: AuthContext<'_>| {
        if let AuthAction::Read {
            table_name: "mcp_connections",
            column_name: "metadata" | "credential",
        } = context.action
        {
            count.fetch_add(1, Ordering::Relaxed);
        }
        Authorization::Allow
    }));
    let store =
        Store::recover_on_startup(db, schema::open_knowledge_in_memory().unwrap(), key).unwrap();
    (
        Registry::new(store, vec![], Default::default(), 0).unwrap(),
        reads,
    )
}

#[test]
fn persisted_summary_requires_explicit_review_state() {
    let mut row = json!({"name":"lookup", "description":null});
    assert!(serde_json::from_value::<ToolSummary>(row.clone()).is_err());
    for review in [Value::Null, json!("fingerprint")] {
        row["review"] = review;
        let summary: ToolSummary = serde_json::from_value(row.clone()).unwrap();
        assert_eq!(serde_json::to_value(summary).unwrap(), row);
    }
}

#[tokio::test]
async fn local_directory_distinguishes_unindexed_empty_and_last_successful_listing() {
    let file = NamedTempFile::new().unwrap();
    let store = Store::open(file.path()).unwrap();
    let draft: SaveInput = serde_json::from_value(
        json!({"name":"Inventory", "endpoint":"https://example.org/mcp", "authentication":"none"}),
    )
    .unwrap();
    let (config, _) = draft.validate().unwrap();
    let (entry, _) = store.save_mcp(None, config, None).await.unwrap().unwrap();
    let binding = entry.binding;
    let directory = store.mcp_directory().await.unwrap();
    assert!(directory[0].tools.is_none());
    let scope = directory[0].authorization;
    store
        .refresh_mcp(binding, scope, vec![])
        .await
        .unwrap()
        .unwrap();
    assert!(
        store.mcp_directory().await.unwrap()[0]
            .tools
            .as_ref()
            .unwrap()
            .is_empty()
    );
    let tool = Definition {
        name: "lookup".into(),
        description: Some("Search records".into()),
        input_schema: json!({"type":"object", "description":"x".repeat(2_000_000)}),
    };
    store
        .refresh_mcp(binding, scope, vec![tool])
        .await
        .unwrap()
        .unwrap();
    store
        .publish_mcp(binding, scope, None, Publication::Unavailable)
        .await
        .unwrap()
        .unwrap();
    drop(store);
    let (registry, reads) = monitor(&file);
    let directory = registry.store().mcp_directory().await.unwrap();
    assert_eq!(directory[0].connection.metadata.status, Status::Unavailable);
    let tools = directory[0].tools.as_ref().unwrap();
    assert_eq!(tools[0].name, "lookup");
    assert_eq!(tools[0].description.as_deref(), Some("Search records"));
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn reviewed_summaries_require_a_current_review_and_fresh_listing_without_schema_reads() {
    use crate::config::McpReadTool;
    use std::time::Duration;

    let file = NamedTempFile::new().unwrap();
    let (initial, reads) = monitor(&file);
    let store = initial.store();
    let endpoint = "https://example.org/mcp";
    let schema = json!({"type":"object", "description":"x".repeat(2_000_000)});
    let reviewed = |url: &str, schema: &serde_json::Value| {
        Registry::new(
            store.clone(),
            vec![McpReadTool {
                endpoint: url.into(),
                name: "lookup".into(),
                input_schema: schema.to_string(),
            }],
            Default::default(),
            0,
        )
        .unwrap()
    };
    let registry = reviewed(endpoint, &schema);
    let other_endpoint = reviewed("https://example.org/other", &schema);
    let other_schema = reviewed(endpoint, &json!({"type":"object"}));
    let draft: SaveInput = serde_json::from_value(json!({
        "name":"Inventory", "endpoint":endpoint, "authentication":"none"
    }))
    .unwrap();
    let (config, _) = draft.validate().unwrap();
    let (entry, _) = store.save_mcp(None, config, None).await.unwrap().unwrap();
    let scope = store.mcp_directory().await.unwrap()[0].authorization;
    let lookup = Definition {
        name: "lookup".into(),
        description: None,
        input_schema: schema,
    };
    // Retain the same definition across an upgrade from an unclassified index.
    store
        .refresh_mcp(entry.binding, scope, vec![lookup.clone()])
        .await
        .unwrap()
        .unwrap();
    let ttl = Duration::from_secs(60);
    store
        .publish_mcp(
            entry.binding,
            scope,
            None,
            Publication::Connected {
                tools: vec![lookup],
                reviews: registry.reviews().clone(),
                expires: Some(tokio::time::Instant::now() + ttl),
            },
        )
        .await
        .unwrap()
        .unwrap();
    reads.store(0, Ordering::Relaxed);
    let pending = registry
        .search_directory(PermissionMode::ReadOnly)
        .await
        .unwrap();
    assert_eq!(pending.current().unwrap()[0].tools[0].name, "lookup");
    for changed in [&initial, &other_endpoint, &other_schema] {
        let restricted = changed
            .search_directory(PermissionMode::ReadOnly)
            .await
            .unwrap();
        assert!(restricted.current().unwrap()[0].tools.is_empty());
    }
    tokio::time::advance(ttl).await;
    let stale = registry
        .search_directory(PermissionMode::ReadOnly)
        .await
        .unwrap();
    assert!(stale.current().unwrap()[0].tools.is_empty());
    assert!(
        pending.current().is_none(),
        "expired while waiting for delivery"
    );
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn browsing_accounts_and_trigger_candidates_never_reads_definitions_or_credentials() {
    for bytes in [0, 2_000_000] {
        let file = NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let registry = Registry::new(store, vec![], Default::default(), 0).unwrap();
        for (account, permission) in [("Work", "automatic_review"), ("Private", "blocked")] {
            let draft = json!({"name":"Inventory", "endpoint":"https://example.org/mcp",
                "authentication":"bearer", "credential":"fixture-token", "account":account,
                "permission": permission});
            registry
                .save(None, serde_json::from_value(draft).unwrap())
                .await
                .unwrap();
        }
        let directory = registry.store().mcp_directory().await.unwrap();
        let binding = directory[0].connection.binding;
        let scope = directory[0].authorization;
        let tool = Definition {
            name: "lookup".into(),
            description: Some("Search records".into()),
            input_schema: json!({"type":"object", "description":"x".repeat(bytes)}),
        };
        let start = Instant::now();
        registry
            .store()
            .refresh_mcp(binding, scope, vec![tool])
            .await
            .unwrap()
            .unwrap();
        let update = start.elapsed();
        drop(registry);
        let (registry, reads) = monitor(&file);
        for pass in ["cold", "warm"] {
            let start = Instant::now();
            let apps = registry
                .catalog(serde_json::from_value(json!({})).unwrap(), None)
                .await
                .unwrap();
            let browse = start.elapsed();
            assert_eq!(apps.as_array().unwrap().len(), 2);
            assert_eq!(apps[0]["status"], "connected");
            assert_eq!(apps[1]["account"], "Private");
            assert!(apps[1].get("tools").is_none());
            let start = Instant::now();
            let triggers = registry.list_task_resources(None).await.unwrap();
            eprintln!(
                "schema bytes={bytes} {pass} update={update:?} browse={browse:?} triggers={:?}",
                start.elapsed()
            );
            assert_eq!(triggers["connections"].as_array().unwrap().len(), 1);
            assert_eq!(triggers["connections"][0]["account"], "Work");
            let start = Instant::now();
            let directory = registry
                .search_directory(PermissionMode::Normal)
                .await
                .unwrap();
            let visible = directory.current().unwrap();
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0].tools[0].name, "lookup");
            eprintln!("schema bytes={bytes} {pass} search={:?}", start.elapsed());
            let restricted = registry
                .search_directory(PermissionMode::ReadOnly)
                .await
                .unwrap();
            assert!(restricted.current().unwrap()[0].tools.is_empty());
            assert_eq!(reads.load(Ordering::Relaxed), 0);
        }
        // A completed read queued for delivery cannot outlive a permission change.
        let pending = registry
            .search_directory(PermissionMode::Normal)
            .await
            .unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 0);
        let draft = json!({"name":"Inventory", "endpoint":"https://example.org/mcp",
            "authentication":"bearer", "account":"Work", "permission":"blocked"});
        registry
            .save(
                Some(binding.connection),
                serde_json::from_value(draft).unwrap(),
            )
            .await
            .unwrap();
        assert!(pending.current().is_none());
        assert!(
            registry
                .search_directory(PermissionMode::Normal)
                .await
                .unwrap()
                .current()
                .unwrap()
                .is_empty()
        );
        reads.store(0, Ordering::Relaxed);
        // Positive control for the probe, including the separate credential lookup.
        registry
            .store()
            .mcp_snapshot(binding.connection)
            .await
            .unwrap()
            .unwrap();
        assert!(reads.load(Ordering::Relaxed) >= 2);
    }
}
