use axum::http::StatusCode;
use serde_json::Value;

use super::{Daemon, Provider, bot_id, daemon_home, http_client};

#[tokio::test]
async fn malformed_body_path_and_query_return_coded_problems() {
    let directory = tempfile::tempdir().expect("temporary profile");
    let provider = Provider::start().await;
    let daemon = Daemon::start(
        &directory.path().join("daemon/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let requests = [
        (
            client
                .post(format!("{}/bots", daemon.url))
                .header("Content-Type", "application/json")
                .body("{"),
            StatusCode::BAD_REQUEST,
        ),
        (
            client.get(format!("{}/bots/private-invalid-id", daemon.url)),
            StatusCode::BAD_REQUEST,
        ),
        (
            client.get(format!(
                "{}/bots/{}/timeline?before=private-invalid-cursor&limit=10",
                daemon.url,
                bot_id(&bot)
            )),
            StatusCode::BAD_REQUEST,
        ),
        (
            client
                .put(format!("{}/settings/web-search", daemon.url))
                .json(&"private-invalid-settings"),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            client.post(format!("{}/bots", daemon.url)).body("{}"),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
    ];
    for (request, status) in requests {
        let response = request.send().await.expect("send malformed request");
        assert_eq!(response.status(), status);
        let body: Value = response.json().await.expect("coded JSON problem");
        assert_eq!(body["code"], "request_invalid");
        assert!(body["message"].is_string());
        assert!(body.get("output").is_none());
        assert!(!body.to_string().contains("private-invalid"));
    }
    let too_large = client
        .post(format!("{}/bots", daemon.url))
        .json(&serde_json::json!({"name": "x".repeat(2 * 1024 * 1024)}))
        .send()
        .await
        .expect("send oversized request");
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body: Value = too_large.json().await.expect("coded JSON problem");
    assert_eq!(body["code"], "request_body_too_large");
    daemon.stop().await;
}

#[tokio::test]
async fn storage_failure_returns_a_problem_and_logs_its_cause() {
    let directory = tempfile::tempdir().expect("temporary profile");
    let db = directory.path().join("daemon/.metheus/metheus.sqlite3");
    let provider = Provider::start().await;
    let mut command = Daemon::command(&db, &provider);
    command.arg("--file-logs");
    let daemon = Daemon::launch(command).await;
    rusqlite::Connection::open(&db)
        .expect("open test database")
        .execute_batch(
            "CREATE TRIGGER reject_bot BEFORE INSERT ON bots
             BEGIN SELECT RAISE(ABORT, 'private storage diagnostic'); END;",
        )
        .expect("install write failure");
    let response = http_client()
        .post(format!("{}/bots", daemon.url))
        .json(&serde_json::json!({"name": "Fixture"}))
        .send()
        .await
        .expect("create Bot");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body: Value = response.json().await.expect("coded JSON problem");
    assert_eq!(body["code"], "storage_failed");
    assert!(body.get("output").is_none());
    assert!(!body.to_string().contains("private storage diagnostic"));
    daemon.stop().await;

    let logs = std::fs::read_to_string(daemon_home(&db).join("logs/agent-daemon.log"))
        .expect("read daemon log");
    assert!(
        logs.lines().any(|line| {
            line.contains("storage_failed") && line.contains("ConstraintViolation")
        })
    );
    assert!(!logs.contains("private storage diagnostic"));
}
