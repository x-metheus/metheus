use axum::http::StatusCode;

use super::*;
use crate::config::McpReadTool;
use crate::mcp::Configuration;
use crate::mcp::client::tests::Fixture;
use crate::store::Store;

#[derive(Clone, Copy, Debug)]
enum Scenario {
    Repeat,
    SchemaChanged,
    TargetChanged,
    PermissionChanged,
    CredentialChanged,
    Mutating,
    TokenRejected,
}

#[tokio::test]
async fn mcp_retries_only_a_verified_read_with_unchanged_authorization() {
    for scenario in [
        Scenario::Repeat,
        Scenario::SchemaChanged,
        Scenario::TargetChanged,
        Scenario::PermissionChanged,
        Scenario::CredentialChanged,
        Scenario::Mutating,
        Scenario::TokenRejected,
    ] {
        let database = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(database.path()).unwrap();
        let bot = store
            .create_bot("MCP read fixture".into())
            .await
            .unwrap()
            .id;
        let mut peer = Fixture::start().await;
        let endpoint = peer.endpoint.clone();
        let config = || Configuration {
            name: "Fixture MCP".into(),
            description: String::new(),
            endpoint: endpoint.clone(),
            account: None,
            identity: None,
            official_app: None,
            authentication: Authentication::Bearer,
            permission: Permission::AlwaysAllow,
        };
        let (entry, _) = store
            .save_mcp(
                None,
                config(),
                Some(SecretValue::from("fixture-token".to_owned())),
            )
            .await
            .unwrap()
            .unwrap();
        let connection = entry.binding.connection;
        let schema = json!({"type":"object"});
        let registry = Registry::new(
            store.clone(),
            vec![McpReadTool {
                endpoint: peer.endpoint.clone(),
                name: "lookup".to_owned(),
                input_schema: schema.to_string(),
            }],
            Default::default(),
            12345,
        )
        .unwrap();
        let name = if matches!(scenario, Scenario::Mutating) {
            "write"
        } else {
            "lookup"
        };
        let arguments = json!({"app":connection, "tool":name, "arguments":{}});
        let call = Call {
            bot,
            source: None,
            mode: PermissionMode::Normal,
            args: serde_json::from_value(arguments.clone()).unwrap(),
            owner: None,
        };
        let replies = async {
            peer.discover(Some("Bearer fixture-token")).await;
            let tools =
                json!({"resultType":"complete", "tools":[{"name":name,"inputSchema":schema}]});
            // Discovery for authorization, and again just before the first dispatch.
            peer.next("tools/list").await.result(tools.clone());
            peer.next("tools/list").await.result(tools.clone());
            let first = peer.next("tools/call").await;
            assert_eq!(first.body["params"]["name"], name);
            match scenario {
                Scenario::Repeat => {
                    first.reply(StatusCode::SERVICE_UNAVAILABLE);
                    peer.next("tools/list").await.result(tools.clone());
                    peer.next("tools/call")
                        .await
                        .reply(StatusCode::TOO_MANY_REQUESTS);
                    peer.next("tools/list").await.result(tools);
                    peer.next("tools/call")
                        .await
                        .result(json!({"resultType":"complete", "content":[]}));
                }
                Scenario::SchemaChanged => {
                    first.reply(StatusCode::SERVICE_UNAVAILABLE);
                    peer.next("tools/list").await.result(
                        json!({"resultType":"complete", "tools":[{
                            "name":name,"inputSchema":{"type":"object","required":["different"]}
                        }]}),
                    );
                }
                Scenario::TargetChanged => {
                    store
                        .save_mcp(
                            Some(connection),
                            Configuration {
                                endpoint: "http://127.0.0.1:1/different-target".into(),
                                ..config()
                            },
                            None,
                        )
                        .await
                        .unwrap()
                        .unwrap();
                    first.reply(StatusCode::SERVICE_UNAVAILABLE);
                }
                Scenario::PermissionChanged => {
                    store
                        .save_mcp(
                            Some(connection),
                            Configuration {
                                permission: Permission::Blocked,
                                ..config()
                            },
                            None,
                        )
                        .await
                        .unwrap()
                        .unwrap();
                    first.reply(StatusCode::SERVICE_UNAVAILABLE);
                }
                Scenario::CredentialChanged => {
                    store
                        .save_mcp(
                            Some(connection),
                            config(),
                            Some(SecretValue::from("rotated-token".to_owned())),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                    first.reply(StatusCode::SERVICE_UNAVAILABLE);
                }
                Scenario::Mutating => first.reply(StatusCode::SERVICE_UNAVAILABLE),
                Scenario::TokenRejected => first.reply(StatusCode::UNAUTHORIZED),
            }
        };
        let execution = registry.execute(call, async |_, _, _| {
            panic!("Always allow should bypass model-backed approval review");
        });
        let (result, ()) = tokio::join!(execution, replies);
        match scenario {
            Scenario::Repeat => assert_eq!(result.unwrap()["content"], json!([])),
            Scenario::SchemaChanged
            | Scenario::TargetChanged
            | Scenario::PermissionChanged
            | Scenario::CredentialChanged => {
                assert_eq!(result.unwrap_err().to_string(), CHANGED.to_string());
            }
            Scenario::Mutating => assert!(matches!(
                result.unwrap_err().guard,
                Some(DispatchError::OutcomeUnknown)
            )),
            Scenario::TokenRejected => assert_eq!(
                result.unwrap_err().to_string(),
                http_failure(HttpError::TokenRejected).to_string()
            ),
        }
        assert!(
            peer.requests.try_recv().is_err(),
            "unexpected request in {scenario:?}"
        );
    }
}
