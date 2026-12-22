use super::*;

#[tokio::test]
async fn collaboration_requires_one_current_paired_identity_before_any_action() -> anyhow::Result<()>
{
    let mut fixture = Fixture::start().await;
    let first = fixture.pair("First").await;
    let second = fixture.pair("Second").await;
    let (turns, mut runtime) = mpsc::unbounded_channel();
    let writer = fixture.run(turns);
    let path = format!("/bots/{}/collaborations/{}", fixture.bot, Uuid::new_v4());
    let body = json!({"action":"approve", "version":1});
    for base in [&fixture.url, &fixture.remote] {
        let url = format!("{base}{path}");
        let action = || fixture.client.post(&url).json(&body);
        let destination = || fixture.client.get(format!("{url}/destination"));
        for unpaired in [action(), destination()] {
            let response = unpaired
                .bearer_auth(&fixture.operator)
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
                .send()
                .await?;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        for request in [action(), destination()] {
            let response = request
                .bearer_auth(first["token"].as_str().unwrap())
                .header(PROTOCOL_VERSION_HEADER, 20)
                .send()
                .await?;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert_eq!(
                response.json::<Value>().await?["code"],
                "protocol_version_mismatch"
            );
        }
        let paired = |request: reqwest::RequestBuilder| {
            request
                .bearer_auth(second["token"].as_str().unwrap())
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION)
        };
        let forged = paired(fixture.client.post(&url))
            .json(&json!({
                "action":"approve", "version":1, "desktop":first["id"], "task":"changed"
            }))
            .send()
            .await?;
        assert_eq!(forged.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(forged.json::<Value>().await?["code"], "request_invalid");
        for name in ["approve", "decline", "cancel", "cancel_group"] {
            let response = paired(fixture.client.post(&url))
                .json(&json!({"action":name,"version":1}))
                .send()
                .await?;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert_eq!(
                response.json::<Value>().await?["code"],
                "collaboration_stale"
            );
        }
        assert_eq!(
            paired(destination()).send().await?.status(),
            StatusCode::NOT_FOUND
        );
    }
    assert!(runtime.try_recv().is_err());
    assert!(fixture.store.collaboration_queue().await?.is_empty());
    writer.abort();
    assert!(writer.await.unwrap_err().is_cancelled());
    Ok(())
}
