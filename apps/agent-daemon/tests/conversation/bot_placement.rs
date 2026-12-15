use super::{Client, Daemon, Provider, Value, bot_id, http_client, json};

async fn edit(client: &Client, daemon: &Daemon, bot: &Value, change: Value) -> Value {
    client
        .patch(format!("{}/bots/{}", daemon.url, bot_id(bot)))
        .json(&change)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn list(client: &Client, daemon: &Daemon) -> Value {
    client
        .get(format!("{}/bots", daemon.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn pins_reorder_independently_and_unpin_to_the_saved_list_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let a = daemon.create_with(&client, json!({"name": "A"})).await;
    let b = daemon.create_with(&client, json!({"name": "B"})).await;
    let c = daemon.create_with(&client, json!({"name": "C"})).await;
    let d = daemon.create_with(&client, json!({"name": "D"})).await;
    let pin = json!({"pin": {"kind": "pin"}});
    let before = |bot: &Value| json!({"pin": {"kind": "pin", "before": bot_id(bot)}});
    let pinned_c = edit(&client, &daemon, &c, pin.clone()).await;
    let pinned_a = edit(&client, &daemon, &a, pin).await;
    let pinned_b = edit(&client, &daemon, &b, before(&a)).await;
    assert_eq!(
        list(&client, &daemon).await,
        json!([pinned_c, pinned_b, pinned_a, d])
    );

    edit(&client, &daemon, &a, before(&c)).await;
    assert_eq!(
        list(&client, &daemon).await,
        json!([pinned_a, pinned_c, pinned_b, d])
    );
    // A neighbor that left the pinned area counts as missing.
    edit(&client, &daemon, &a, before(&d)).await;
    let renamed = edit(&client, &daemon, &b, json!({"name": "Z"})).await;
    assert_eq!(renamed["pinned"], true);
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(
        list(&client, &daemon).await,
        json!([pinned_c, renamed, pinned_a, d])
    );
    let unpin = json!({"pin": {"kind": "unpin"}});
    for bot in [&b, &c, &a] {
        let updated = edit(&client, &daemon, bot, unpin.clone()).await;
        assert!(updated.get("pinned").is_none());
    }
    let mut z = b;
    z["name"] = json!("Z");
    assert_eq!(list(&client, &daemon).await, json!([a, z, c, d]));
    daemon.stop().await;
}
