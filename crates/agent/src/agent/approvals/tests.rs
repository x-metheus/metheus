use std::time::Duration;

use serde_json::json;
use uuid::Uuid;

use super::authorize_attempt;
use metheus_daemon_core::approvals::{
    self, Authorization, Check, Proposal, ReviewArguments, ReviewMessage, ReviewRequest, Settings,
};
use metheus_daemon_core::store::Store;

#[test]
fn disclosure_requires_a_complete_match_in_one_original_message() {
    let message = |message_id, text: &str| ReviewMessage {
        message_id,
        text: text.to_owned(),
        device: None,
    };
    let request = ReviewRequest::Chat {
        original: vec![message(5, "Replace alpha"), message(8, "beta with gamma")],
        subsequent: vec![message(11, "Do not include delta")],
    };
    assert!(request.contains_authored_text("alpha"));
    assert!(request.contains_authored_text("gamma"));
    for text in ["alphabeta", "alpha beta", "alpha\nbeta", "delta"] {
        assert!(!request.contains_authored_text(text));
    }
}

#[tokio::test]
async fn empty_rules_allow_host_and_web_operations_without_review() {
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let bot = store
        .create_bot("Approval fixture".into())
        .await
        .unwrap()
        .id;
    store
        .save_bot_permissions(Settings::new(vec![]))
        .await
        .unwrap();
    for (tool, arguments) in [
        (
            "read",
            ReviewArguments::WorkspaceRead(metheus_protocol::operation::ReadArgs {
                path: "notes.txt".into(),
                offset: None,
                limit: None,
            }),
        ),
        (
            metheus_daemon_core::web_search::NAME,
            ReviewArguments::PublicWeb(json!({"query": "solar eclipse", "provider": "tavily"})),
        ),
    ] {
        let proposal = Proposal {
            display: None,
            bot,
            source: None,
            target: approvals::Target::bot_computer(Uuid::new_v4()),
            tool: tool.into(),
            operation: "ordinary operation".into(),
            arguments,
        };
        let authorization = tokio::time::timeout(
            Duration::from_secs(5),
            authorize_attempt(&store, proposal, Check::bot_exists(bot)),
        )
        .await
        .unwrap();
        assert!(matches!(
            authorization.unwrap(),
            Some(Authorization::Automatic(_))
        ));
    }
}
