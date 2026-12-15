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
async fn placement_preserves_hidden_neighbors_and_membership_across_restart() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let spaces = format!("{}/spaces", daemon.url);
    let mut created = Vec::new();
    for name in ["Work", "Art"] {
        created.push(
            client
                .post(&spaces)
                .json(&json!({"name": name}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
        );
    }
    let work = &created[0]["id"];
    let art = daemon
        .create_with(&client, json!({"name":"Art", "space":created[1]["id"]}))
        .await;
    let a = daemon
        .create_with(&client, json!({"name":"A", "space":work}))
        .await;
    let b = daemon
        .create_with(&client, json!({"name":"B", "space":work}))
        .await;
    let c = daemon
        .create_with(&client, json!({"name":"C", "space":work}))
        .await;
    let d = daemon.create_with(&client, json!({"name":"D"})).await;
    let home = daemon.create_with(&client, json!({"name":"Home"})).await;
    assert_eq!(a["space"], *work);
    assert_eq!(list(&client, &daemon).await, json!([d, home, a, b, c, art]));
    let pin = json!({"pin":{"kind":"pin"}});
    let pinned = edit(&client, &daemon, &b, pin.clone()).await;
    let moved = edit(
        &client,
        &daemon,
        &d,
        json!({"space":{"kind":"space", "id":work, "before":bot_id(&c)}}),
    )
    .await;
    assert_eq!(moved["space"], *work);
    assert_eq!(
        list(&client, &daemon).await,
        json!([pinned, home, a, moved, c, art])
    );
    edit(&client, &daemon, &b, json!({"pin":{"kind":"unpin"}})).await;
    assert_eq!(
        list(&client, &daemon).await,
        json!([home, a, b, moved, c, art])
    );
    edit(
        &client,
        &daemon,
        &a,
        json!({"space":{"kind":"space", "id":work, "before":bot_id(&home)}}),
    )
    .await;
    edit(&client, &daemon, &d, pin).await;
    let returned = edit(
        &client,
        &daemon,
        &d,
        json!({"pin":{"kind":"unpin"}, "space":{"kind":"home", "before":bot_id(&home)}}),
    )
    .await;
    assert_eq!(returned, d);
    assert_eq!(list(&client, &daemon).await, json!([d, home, b, c, a, art]));
    edit(&client, &daemon, &d, json!({"space": {"kind": "home"}})).await;
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    let listed = client
        .get(format!("{}/spaces", daemon.url))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(listed, json!(created));
    assert_eq!(list(&client, &daemon).await, json!([home, d, b, c, a, art]));

    edit(&client, &daemon, &c, json!({"pin":{"kind":"pin"}})).await;
    let deleted = client
        .delete(format!("{}/spaces/{}", daemon.url, work.as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
    let mut moved = [b, c, a];
    for bot in &mut moved {
        bot.as_object_mut().unwrap().remove("space");
    }
    let [b, c, a] = moved;
    let mut pinned = c.clone();
    pinned["pinned"] = json!(true);
    assert_eq!(
        list(&client, &daemon).await,
        json!([pinned, home, d, b, a, art])
    );
    edit(&client, &daemon, &c, json!({"pin":{"kind":"unpin"}})).await;
    assert_eq!(list(&client, &daemon).await, json!([home, d, b, c, a, art]));
    daemon.stop().await;
}

#[tokio::test]
async fn unknown_space_rejects_creation_and_rolls_back_the_entire_edit() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join(".metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let daemon = Daemon::start(&db, &provider).await;
    let client = http_client();
    let a = daemon.create_with(&client, json!({"name":"A"})).await;
    let pinned = edit(&client, &daemon, &a, json!({"pin":{"kind":"pin"}})).await;
    let missing = bot_id(&a);
    let bots = format!("{}/bots", daemon.url);
    let patch =
        json!({"name":"Renamed", "pin":{"kind":"unpin"}, "space":{"kind":"space", "id": missing}});
    for request in [
        client.patch(format!("{bots}/{missing}")).json(&patch),
        client
            .post(&bots)
            .json(&json!({"name":"B", "space":missing})),
    ] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(list(&client, &daemon).await, json!([pinned]));
    }
    daemon.stop().await;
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
