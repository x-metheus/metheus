use rusqlite::{Connection, params};
use serde_json::json;
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::{MIGRATIONS, initialize};
use crate::ephemeral_credentials::SecretValue;
use crate::mcp::{Permission, Registry};
use crate::store::Store;

fn registry(file: &NamedTempFile) -> Registry {
    Registry::new(
        Store::open(file.path()).unwrap(),
        vec![],
        Default::default(),
        0,
    )
    .unwrap()
}

#[tokio::test]
async fn custom_catalog_is_backfilled_but_never_follows_a_replacement_token() {
    let file = NamedTempFile::new().unwrap();
    let mut db = Connection::open(file.path()).unwrap();
    initialize(&mut db, None, &MIGRATIONS[..8]).unwrap();
    let id = Uuid::new_v4();
    let mut draft = json!({"name":"Inventory", "endpoint":"https://example.org/mcp", "description":"Stock",
        "account":"Work", "authentication":"bearer", "permission":"requires_approval"});
    let metadata = json!({"status":"connected", "tools":[{"name":"private_stock", "description":"Look up stock", "inputSchema":{"type":"object"}}]});
    db.execute(
        "INSERT INTO mcp_connections (id, revision, connection_revision, configuration, metadata, credential)
         VALUES (?1, 4, 2, ?2, ?3, 'previous')",
        params![id.as_bytes(), draft.to_string(), metadata.to_string()],
    ).unwrap();
    drop(db);
    let migrated = registry(&file);
    let before = migrated.store().mcp_directory().await.unwrap();
    assert_eq!(before[0].tools.as_ref().unwrap()[0].name, "private_stock");
    let details = serde_json::to_value(migrated.list().await.unwrap()).unwrap();
    assert_eq!(details[0]["permission"], "requires_approval");
    assert_eq!(details[0]["tools"][0]["description"], "Look up stock");
    draft["credential"] = json!("replacement");
    migrated
        .save(Some(id), serde_json::from_value(draft).unwrap())
        .await
        .unwrap();
    let replaced = migrated.store().mcp_directory().await.unwrap();
    assert_ne!(replaced[0].authorization, before[0].authorization);
    assert!(replaced[0].tools.is_none());
    migrated.delete(id).await.unwrap();
    assert!(migrated.store().mcp_directory().await.unwrap().is_empty());
}

#[tokio::test]
async fn existing_accounts_stay_grouped_and_rotation_invalidates_only_one_directory() {
    let catalog = registry(&NamedTempFile::new().unwrap())
        .list()
        .await
        .unwrap();
    let app = &serde_json::to_value(catalog).unwrap()[0];
    let app_id: Uuid = serde_json::from_value(app["id"].clone()).unwrap();
    let file = NamedTempFile::new().unwrap();
    let mut db = Connection::open(file.path()).unwrap();
    initialize(&mut db, None, &MIGRATIONS[..8]).unwrap();
    for account in ["work", "home"] {
        let config = json!({"officialApp":app_id,"name":app["name"],"endpoint":app["endpoint"],
            "description":"", "account":account, "authentication":"oauth", "permission":"always_allow",
            "identity":{"accountId":account,"accountName":account,"accountEmail":"","workspaceId":"1","workspaceName":""}});
        let metadata = json!({"status":"connected","oauth_grant":true,"tools":[{
            "name":format!("{account}_private"),"description":null,"inputSchema":{"type":"object"}}]});
        db.execute("INSERT INTO mcp_connections (id, revision, connection_revision, configuration, metadata, credential)
            VALUES (?1, 3, 2, ?2, ?3, ?4)", params![Uuid::new_v4().as_bytes(), config.to_string(), metadata.to_string(), format!("{account}-grant")]).unwrap();
    }
    drop(db);
    let migrated = registry(&file);
    let apps = migrated
        .catalog(serde_json::from_value(json!({})).unwrap(), None)
        .await
        .unwrap();
    assert_eq!(apps.as_array().unwrap().len(), 1);
    assert_eq!(apps[0]["connections"][0]["identity"]["accountId"], "work");
    assert_eq!(apps[0]["connections"][1]["account"], "home");
    // OAuth is not configured in this Registry. Chat and Trigger browsing have different rules.
    assert_eq!(
        apps[0]["connections"][0]["status"],
        "authorization_required"
    );
    assert_eq!(
        migrated.list_task_resources(None).await.unwrap()["connections"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let store = migrated.store();
    // A v8 grant might already have rotated after the last successful discovery.
    let legacy = store.mcp_directory().await.unwrap();
    assert!(legacy.iter().all(|entry| entry.tools.is_none()));
    for (entry, detail) in legacy.iter().zip(store.list_mcp().await.unwrap()) {
        assert_eq!(detail.metadata.tools.len(), 1);
        store
            .refresh_mcp(detail.binding, entry.authorization, detail.metadata.tools)
            .await
            .unwrap()
            .unwrap();
    }
    let before = store.mcp_directory().await.unwrap();
    assert_eq!(before[0].tools.as_ref().unwrap()[0].name, "work_private");
    assert_eq!(before[1].tools.as_ref().unwrap()[0].name, "home_private");
    // Retained grants and summaries cannot authorize either browsing path
    // when the official OAuth client is absent after restart.
    let directory = migrated.search_directory(Default::default()).await.unwrap();
    let accounts = directory.current().unwrap();
    assert_eq!(accounts.len(), 2);
    for account in accounts {
        assert!(matches!(
            account.index,
            crate::mcp::search::Index::Unavailable
        ));
        assert!(account.tools.is_empty());
        assert!(account.account.is_none());
    }
    let binding = before[0].connection.binding;
    assert!(
        store
            .rotate_mcp_grant(
                binding,
                SecretValue::from("work-grant".to_owned()),
                SecretValue::from("replacement".to_owned())
            )
            .await
            .unwrap()
    );
    drop(migrated);
    let reopened = registry(&file);
    let after = reopened.store().mcp_directory().await.unwrap();
    assert_eq!(after[0].connection.binding, binding);
    assert_eq!(after[0].connection.revision, 3);
    assert!(after[0].tools.is_none());
    assert_ne!(after[0].authorization, before[0].authorization);
    assert_eq!(after[1].authorization, before[1].authorization);
    let old_tools = reopened
        .store()
        .mcp_entry(binding.connection)
        .await
        .unwrap()
        .unwrap()
        .metadata
        .tools;
    assert!(
        reopened
            .store()
            .refresh_mcp(binding, before[0].authorization, old_tools.clone())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        reopened.store().mcp_directory().await.unwrap()[0]
            .tools
            .is_none()
    );
    reopened
        .store()
        .refresh_mcp(binding, after[0].authorization, old_tools)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reopened.store().mcp_directory().await.unwrap()[0]
            .tools
            .as_ref()
            .unwrap()[0]
            .name,
        "work_private"
    );
    assert_eq!(after[1].tools.as_ref().unwrap()[0].name, "home_private");
    reopened
        .official_permissions(app_id, Permission::Blocked)
        .await
        .unwrap();
    assert!(
        reopened
            .store()
            .mcp_directory()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.tools.is_none())
    );
    assert_eq!(
        reopened.list_task_resources(None).await.unwrap()["connections"],
        json!([])
    );
    reopened
        .remove_official_connection(app_id, binding.connection)
        .await
        .unwrap();
    assert!(
        reopened
            .store()
            .mcp_directory()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.connection.binding != binding)
    );
}
