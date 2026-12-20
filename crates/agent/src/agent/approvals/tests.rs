use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use super::authorize_attempt;
use metheus_daemon_core::approvals::{
    self, Authorization, Check, Decision, Mode, Proposal, ReviewArguments, ReviewMessage,
    ReviewRequest, Settings,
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
async fn run_all_bypasses_unavailable_review_for_file_operations_but_not_web_search() {
    let database = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(database.path()).unwrap();
    let bot = store
        .create_bot("Approval fixture".into())
        .await
        .unwrap()
        .id;
    store
        .save_bot_permissions(Settings::new(Mode::RunAll, vec![], vec![]))
        .await
        .unwrap();
    let host = Proposal {
        display: None,
        bot,
        source: None,
        target: approvals::Target::bot_computer(Uuid::new_v4()),
        tool: "read".into(),
        operation: "notes.txt".into(),
        arguments: ReviewArguments::WorkspaceRead(metheus_protocol::operation::ReadArgs {
            path: "notes.txt".into(),
            offset: None,
            limit: None,
        }),
    };
    let authorization = tokio::time::timeout(
        Duration::from_secs(5),
        authorize_attempt(&store, host, Check::bot_exists(bot)),
    )
    .await
    .expect("Run all should grant daemon host approval immediately");
    assert!(matches!(
        authorization.unwrap(),
        Some(Authorization::Automatic(_))
    ));

    let web = Proposal {
        display: None,
        bot,
        source: None,
        target: "Public Web · tavily".into(),
        tool: metheus_daemon_core::web_search::NAME.into(),
        operation: "solar eclipse".into(),
        arguments: ReviewArguments::PublicWeb(
            json!({"query": "solar eclipse", "provider": "tavily"}),
        ),
    };
    let mut changes = store.watch_events();
    let approve = async {
        let mut after = 0;
        loop {
            for event in store.events_after(bot, after).await.unwrap() {
                after = event.id;
                if event.name != approvals::EVENT {
                    continue;
                }
                let approval: Value = serde_json::from_str(&event.data).unwrap();
                if approval["status"] == "pending" {
                    assert_eq!(approval["tool"], metheus_daemon_core::web_search::NAME);
                    assert_eq!(approval["reason"]["code"], "approval_review_unavailable");
                    let id = serde_json::from_value(approval["id"].clone()).unwrap();
                    assert!(
                        store
                            .resolve_approval(bot, id, Decision::Approve, None)
                            .await
                            .unwrap()
                    );
                    return;
                }
            }
            changes.changed().await.unwrap();
        }
    };
    let (authorization, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(
            authorize_attempt(&store, web, Check::bot_exists(bot)),
            approve
        )
    })
    .await
    .expect("Web Search should request manual approval when review is unavailable");
    assert!(matches!(
        authorization.unwrap(),
        Some(Authorization::Once(_))
    ));
}
