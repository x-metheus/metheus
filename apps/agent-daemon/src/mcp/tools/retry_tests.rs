use axum::http::StatusCode;
use metheus_daemon_instance::McpReadTool;
use rig_core::message::ToolName;

use super::*;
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
        let config = Configuration {
            name: "Fixture MCP".into(),
            description: String::new(),
            endpoint: peer.endpoint.clone(),
            account: None,
            identity: None,
            official_app: None,
            authentication: Authentication::Bearer,
            permission: Permission::AlwaysAllow,
        };
        let (entry, _) = store
            .save_mcp(None, config.clone(), Some(Secret::from("fixture-token")))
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
            binding: None,
            execution: None,
            args: serde_json::from_value(arguments.clone()).unwrap(),
            function: ToolFunction::new(ToolName::new(CALL).unwrap(), arguments),
        };
        let replies = async {
            peer.handshake(Some("Bearer fixture-token"), "2025-11-25", None)
                .await;
            let tools = json!({"tools":[{"name":name,"inputSchema":schema}]});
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
                    peer.next("tools/call").await.result(json!({"content":[]}));
                }
                Scenario::SchemaChanged => {
                    first.reply(StatusCode::SERVICE_UNAVAILABLE);
                    peer.next("tools/list").await.result(json!({"tools":[{
                        "name":name,"inputSchema":{"type":"object","required":["different"]}
                    }]}));
                }
                Scenario::TargetChanged => {
                    store
                        .save_mcp(
                            Some(connection),
                            Configuration {
                                endpoint: "http://127.0.0.1:1/different-target".into(),
                                ..config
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
                                ..config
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
                            config,
                            Some(Secret::from("rotated-token")),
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
        let (result, ()) = tokio::join!(registry.execute(call, None), replies);
        match scenario {
            Scenario::Repeat => assert_eq!(result.unwrap()["content"], json!([])),
            Scenario::SchemaChanged
            | Scenario::TargetChanged
            | Scenario::PermissionChanged
            | Scenario::CredentialChanged => {
                assert_eq!(result.unwrap_err().to_string(), CHANGED.to_string());
            }
            Scenario::Mutating => assert_eq!(result.unwrap_err().to_string(), UNKNOWN.to_string()),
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
