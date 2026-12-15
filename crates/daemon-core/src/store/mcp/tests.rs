use super::{Binding, Entry, write_entry};
use serde_json::json;
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::ephemeral_credentials::SecretValue;
use crate::mcp::{Permission, Registry};
use crate::store::Store;
use crate::store::schema;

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
async fn custom_catalog_never_follows_a_replacement_token() {
    let file = NamedTempFile::new().unwrap();
    let mut db = schema::open(file.path()).unwrap();
    let tx = db.transaction().unwrap();
    let id = Uuid::new_v4();
    let mut draft = json!({"name":"Inventory", "endpoint":"https://example.org/mcp", "description":"Stock",
        "account":"Work", "authentication":"bearer", "permission":"requires_approval"});
    let metadata = json!({"status":"connected", "tools":[{"name":"private_stock", "description":"Look up stock", "inputSchema":{"type":"object"}}]});
    let entry = Entry {
        binding: Binding {
            connection: id,
            connection_revision: 2,
        },
        revision: 4,
        configuration: serde_json::from_value(draft.clone()).unwrap(),
        metadata: serde_json::from_value(metadata).unwrap(),
        has_credential: true,
    };
    write_entry(&tx, &entry, Some("previous")).unwrap();
    tx.commit().unwrap();
    drop(db);
    let registry_before = registry(&file);
    let store = registry_before.store();
    let scope = store.mcp_directory().await.unwrap()[0].authorization;
    store
        .refresh_mcp(entry.binding, scope, entry.metadata.tools)
        .await
        .unwrap()
        .unwrap();
    let before = registry_before.store().mcp_directory().await.unwrap();
    assert_eq!(before[0].tools.as_ref().unwrap()[0].name, "private_stock");
    let details = serde_json::to_value(registry_before.list().await.unwrap()).unwrap();
    assert_eq!(details[0]["permission"], "requires_approval");
    assert_eq!(details[0]["tools"][0]["description"], "Look up stock");
    draft["credential"] = json!("replacement");
    registry_before
        .save(Some(id), serde_json::from_value(draft).unwrap())
        .await
        .unwrap();
    let replaced = registry_before.store().mcp_directory().await.unwrap();
    assert_ne!(replaced[0].authorization, before[0].authorization);
    assert!(replaced[0].tools.is_none());
    registry_before.delete(id).await.unwrap();
    assert!(
        registry_before
            .store()
            .mcp_directory()
            .await
            .unwrap()
            .is_empty()
    );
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
    let mut db = schema::open(file.path()).unwrap();
    let tx = db.transaction().unwrap();
    for account in ["work", "home"] {
        let config = json!({"officialApp":app_id,"name":app["name"],"endpoint":app["endpoint"],
            "description":"", "account":account, "authentication":"oauth", "permission":"always_allow",
            "identity":{"accountId":account,"accountName":account,"accountEmail":"","workspaceId":"1","workspaceName":""}});
        let metadata = json!({"status":"connected","oauth_grant":true,"tools":[{
            "name":format!("{account}_private"),"description":null,"inputSchema":{"type":"object"}}]});
        let entry = Entry {
            binding: Binding {
                connection: Uuid::new_v4(),
                connection_revision: 2,
            },
            revision: 3,
            configuration: serde_json::from_value(config).unwrap(),
            metadata: serde_json::from_value(metadata).unwrap(),
            has_credential: true,
        };
        write_entry(&tx, &entry, Some(&format!("{account}-grant"))).unwrap();
    }
    tx.commit().unwrap();
    drop(db);
    let registry_before = registry(&file);
    let apps = registry_before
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
        registry_before.list_task_resources(None).await.unwrap()["connections"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let store = registry_before.store();
    let unindexed = store.mcp_directory().await.unwrap();
    assert!(unindexed.iter().all(|entry| entry.tools.is_none()));
    for (entry, detail) in unindexed.iter().zip(store.list_mcp().await.unwrap()) {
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
    let directory = registry_before
        .search_directory(Default::default())
        .await
        .unwrap();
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
    drop(registry_before);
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
