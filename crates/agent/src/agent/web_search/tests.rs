use std::sync::Arc;
use std::time::Duration;

use metheus_daemon_instance::DaemonHome;
use rig_core::completion::{AssistantContent, CompletionResponse, FinishReason, Usage};
use rig_core::effect::{
    Answered, EffectKind, FamilyDescriptor, HandlerDescriptor, family, model_key,
};
use rig_core::message::{Message, Origin, UserContent};
use rig_core::serve::{Dispatch, Reply, Serve};
use rig_core::tool::ToolErrorKind;
use serde_json::{Value, json};

use super::{Args, Failure, ToolResult, authorize_attempt, execute, search_client, tool_error};
use metheus_daemon_core::approvals;
use metheus_daemon_core::instance::Instance;
use metheus_daemon_core::store::web_search::Update;
use metheus_daemon_core::store::{
    Admission, History, MessageInput, Store, work::UserMessageSource,
};
use metheus_daemon_core::web_search::AttemptFailure;

const TAVILY: &[u8] = br#"{
    "query": "solar eclipse",
    "answer": "An answer without a citation",
    "results": [
        {"title": "Eclipse maps", "url": "https://example.net/maps", "content": "Maps by date", "score": 0.9}
    ]
}"#;

const TAVILY_KEY: &str = "test-tavily-key";
const ROTATED_TAVILY_KEY: &str = "rotated-tavily-fixture-key";

async fn save_tavily(store: &Store, key: &str) {
    let input = serde_json::from_value(json!({"tavilyApiKey": key})).unwrap();
    assert!(matches!(
        store.update_web_search(input).await.unwrap(),
        Update::Saved(_)
    ));
}

#[tokio::test]
async fn search_respects_automatic_review_and_user_rules_in_run_all() {
    let directory = tempfile::tempdir().expect("temporary Daemon Home");
    let mut home = DaemonHome::at(directory.path())
        .expect("absolute Daemon Home")
        .lock()
        .expect("lock Daemon Home");
    let instance = Instance::initialize(&mut home).expect("initialize Daemon Home");
    let store = Store::open(&instance.database).expect("open store");
    let bot = store
        .create_bot("Search Bot".into())
        .await
        .expect("create Bot")
        .id;
    let _model = crate::agent::providers::override_model(&store, bot, Reviewer)
        .await
        .expect("install the simulated reviewer model");
    let Admission::Accepted { message_id, .. } = store
        .accept_message(
            bot,
            MessageInput::Text {
                request_id: None,
                text: "Find solar eclipse maps with Tavily.".into(),
                submissions: vec![],
            },
            None,
            History::Live,
        )
        .await
        .expect("commit the originating user message")
    else {
        panic!("the test reviewer model should make message admission possible");
    };
    let original_request = Some(UserMessageSource { bot, message_id });
    let (created, _) = store
        .manage_scheduled(
            bot,
            serde_json::from_value(json!({
                "action": "create", "name": "Eclipse maps", "instructions": "Search with Tavily",
                "timeZone": "Etc/UTC", "recurrence": {"kind": "interval", "seconds": 3600},
                "permissionMode": "read_only",
            }))
            .unwrap(),
            original_request,
        )
        .await
        .unwrap();
    let id = created["plan"]["id"].as_str().unwrap().parse().unwrap();
    store
        .manage_scheduled(
            bot,
            serde_json::from_value(json!({
                "action": "edit", "id": id, "name": "Solar eclipse maps",
            }))
            .unwrap(),
            None,
        )
        .await
        .unwrap();
    let plan = store
        .scheduled_plans(Some(bot))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let run = store
        .start_scheduled(bot, id, plan.next_occurrence.unwrap(), History::Live)
        .await
        .unwrap()
        .run
        .unwrap();
    let scope = run.task.execution(run.id);
    assert_eq!(
        scope.request,
        Some(metheus_daemon_core::execution_scope::TaskRequest::Message(
            message_id
        ))
    );
    let source = scope.approval_source(bot);
    let client = search_client().expect("test HTTP client");
    save_tavily(&store, TAVILY_KEY).await;
    let args = Args {
        query: "solar eclipse".into(),
        provider: None,
    };
    let mut attempts = 0;
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        execute(
            &store,
            &client,
            bot,
            source,
            args.clone(),
            authorize_attempt,
            |request| {
                assert_eq!(
                    request.headers()[reqwest::header::AUTHORIZATION],
                    format!("Bearer {TAVILY_KEY}")
                );
                attempts += 1;
                std::future::ready(if attempts < 3 {
                    Err(transient_fixture())
                } else {
                    Ok(TAVILY.to_vec())
                })
            },
        ),
    )
    .await
    .expect("a verified read with no matching rule should proceed")
    .expect("an allowed search uses the simulated API");
    let reply = serde_json::to_value(reply).unwrap();
    assert_eq!(reply["results"][0]["url"], "https://example.net/maps");
    assert_eq!(attempts, 3);
    let automatic = store
        .events_after(bot, 0)
        .await
        .expect("read automatic review decision");
    let automatic = automatic
        .iter()
        .find(|event| event.name == approvals::EVENT)
        .expect("automatic approval event");
    let decision: Value =
        serde_json::from_str(&automatic.data).expect("decode automatic review decision");
    assert_eq!(decision["status"], "allowed");
    assert_eq!(
        decision["reason"]["code"],
        "approval_read_without_matching_rule"
    );

    let permissions = serde_json::from_value(json!({
        "mode": "run_all",
        "alwaysAsk": ["Ask before sending a query to Tavily"],
        "allowWithoutAsking": []
    }))
    .expect("user-managed rules");
    store
        .save_bot_permissions(permissions)
        .await
        .expect("save Bot permissions");

    save_tavily(&store, ROTATED_TAVILY_KEY).await;
    let mut events = store.watch_events();
    let mut after = automatic.id;
    for decision in [approvals::Decision::Deny, approvals::Decision::Approve] {
        let (sent, mut sent_request) = tokio::sync::oneshot::channel();
        let mut sent = Some(sent);
        let search = execute(
            &store,
            &client,
            bot,
            source,
            args.clone(),
            authorize_attempt,
            |request| {
                sent.take()
                    .expect("single-use consent permits one attempt")
                    .send(request)
                    .expect("record the external search request");
                std::future::ready(Err(transient_fixture()))
            },
        );
        let decide = async {
            let approval = tokio::time::timeout(Duration::from_secs(5), async {
                'pending: loop {
                    for event in store
                        .events_after(bot, after)
                        .await
                        .expect("read Conversation events")
                    {
                        after = event.id;
                        if event.name == approvals::EVENT {
                            let approval: Value =
                                serde_json::from_str(&event.data).expect("approval event");
                            if approval["status"] == "pending" {
                                assert!(!event.data.contains(ROTATED_TAVILY_KEY));
                                break 'pending approval;
                            }
                        }
                    }
                    events.changed().await.expect("listen for approval event");
                }
            })
            .await
            .expect("search requests approval");
            assert_eq!(approval["tool"], "web_search");
            assert!(approval["target"].as_str().unwrap().contains("tavily"));
            assert_eq!(approval["operation"], "solar eclipse");
            assert_eq!(approval["reason"]["code"], "approval_always_ask");
            assert!(
                matches!(
                    sent_request.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                ),
                "provider dispatch must wait for a decision"
            );
            let id = serde_json::from_value(approval["id"].clone()).expect("approval ID");
            assert!(
                store
                    .resolve_approval(bot, id, decision, None)
                    .await
                    .expect("resolve approval")
            );
        };
        let (result, ()) = tokio::join!(search, decide);
        match decision {
            approvals::Decision::Deny => {
                assert!(
                    ToolResult::failed(tool_error(result.expect_err("denied search"))).is_refused()
                );
                assert!(
                    sent_request.try_recv().is_err(),
                    "denied call reached a provider"
                );
            }
            approvals::Decision::Approve => {
                let request = sent_request
                    .try_recv()
                    .expect("approved call sent a search query");
                assert_eq!(
                    request.headers()[reqwest::header::AUTHORIZATION],
                    format!("Bearer {ROTATED_TAVILY_KEY}")
                );
                assert_eq!(
                    tool_error(result.expect_err("single-use search stops after failure")).kind(),
                    ToolErrorKind::RateLimited
                );
            }
        }
    }

    // Removing the provider's key while approval is pending refuses dispatch after approval.
    let (sent, mut sent_request) = tokio::sync::oneshot::channel();
    let mut sent = Some(sent);
    let search = execute(
        &store,
        &client,
        bot,
        source,
        args.clone(),
        authorize_attempt,
        move |request| {
            let _ = sent.take().expect("one request").send(request);
            std::future::ready(Ok(TAVILY.to_vec()))
        },
    );
    let remove_then_approve = async {
        let approval = tokio::time::timeout(Duration::from_secs(5), async {
            'pending: loop {
                for event in store
                    .events_after(bot, after)
                    .await
                    .expect("read Conversation events")
                {
                    after = event.id;
                    if event.name == approvals::EVENT {
                        let approval: Value =
                            serde_json::from_str(&event.data).expect("approval event");
                        if approval["status"] == "pending" {
                            break 'pending approval;
                        }
                    }
                }
                events.changed().await.expect("listen for approval event");
            }
        })
        .await
        .expect("search requests approval");
        let id = serde_json::from_value(approval["id"].clone()).expect("approval ID");
        assert!(matches!(
            store
                .update_web_search(
                    serde_json::from_value(json!({"tavilyApiKey": null})).expect("remove input")
                )
                .await
                .expect("remove Tavily key"),
            metheus_daemon_core::store::web_search::Update::Saved(_)
        ));
        assert!(
            store
                .resolve_approval(bot, id, approvals::Decision::Approve, None)
                .await
                .expect("approve after removal")
        );
    };
    let (result, ()) = tokio::join!(search, remove_then_approve);
    assert!(
        ToolResult::failed(tool_error(
            result.expect_err("removed key refuses dispatch")
        ))
        .is_refused(),
        "removing a provider key during approval must refuse dispatch"
    );
    assert!(
        sent_request.try_recv().is_err(),
        "removed provider must never receive a request"
    );
}

fn transient_fixture() -> AttemptFailure {
    AttemptFailure {
        error: Failure::RateLimited,
        transient: true,
    }
}

struct Reviewer;

impl Serve for Reviewer {
    type Family = family::Completion;

    fn descriptor(&self) -> HandlerDescriptor {
        HandlerDescriptor {
            key: model_key("openai/test-reviewer"),
            family: FamilyDescriptor::Completion {
                model: "openai/test-reviewer".into(),
                capabilities: Default::default(),
            },
            layers: Vec::new(),
        }
    }

    async fn serve(&self, kind: EffectKind, _: Dispatch) -> Reply {
        let EffectKind::Completion { request, .. } = kind else {
            panic!("approval uses a model completion");
        };
        let Some(Message::User { content }) = request.chat_history.last().map(AsRef::as_ref) else {
            panic!("approval sends a structured proposal");
        };
        let Some(UserContent::Text(text)) = content.last() else {
            panic!("the proposal is a text message");
        };
        assert!(
            !text.text.contains(TAVILY_KEY) && !text.text.contains(ROTATED_TAVILY_KEY),
            "credentials stay out of review input"
        );
        let review: Value = serde_json::from_str(&text.text).expect("structured review input");
        assert_eq!(review["request"], "Find solar eclipse maps with Tavily.");
        assert_eq!(
            review["proposed_call"]["arguments"],
            json!({"query":"solar eclipse", "provider":"tavily"})
        );
        let always_ask = match review["saved_rules"]["always_ask"] {
            ref rules if *rules == json!([]) => "no_match",
            ref rules if *rules == json!(["Ask before sending a query to Tavily"]) => "match",
            _ => panic!("unexpected rules sent to the model reviewer"),
        };
        let answer = json!({"always_ask": always_ask, "allow_without_asking": "no_match"});
        let response = CompletionResponse::new(
            vec![AssistantContent::text(answer.to_string())],
            Usage::default(),
            Origin::new("test.api", "test", "test-reviewer"),
            Value::Null,
        )
        .with_finish_reason(FinishReason::Stop);
        Reply::Outcome(Ok(Answered::Completion(Arc::new(response))))
    }
}
