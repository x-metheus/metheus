use super::*;
use bevy_ecs::system::RunSystemOnce;
use metheus_daemon_core::store::{Store, events::ActivityStart};

#[test]
fn app_labels_never_fall_back_to_accounts_destinations_or_identifiers() {
    for value in [
        "Checking Warehouse A",
        "Checking Warehouse\nA",
        "account@example.org",
        "https://example.org/apps",
        "App 00000000-0000-0000-0000-000000000001",
    ] {
        assert!(!safe_app_label(value, Some("Warehouse A")));
    }
    assert!(safe_app_label("Fixture inventory", Some("Warehouse A")));
}

#[test]
fn native_kinds_and_purpose_boundary() {
    use ActivityKind::*;
    for (name, kind, purpose) in [
        ("web_search", Searching, true),
        ("web_fetch", Reading, true),
        ("read", Reading, false),
        ("recall", Reading, false),
        ("edit", Writing, false),
        ("write", Writing, false),
        ("attach_images", Writing, false),
        ("shell", RunningCommand, true),
        ("bot_computer_request_help", UsingComputer, true),
        ("bot_computer_browser_read", UsingComputer, true),
        ("bot_computer_screenshot", UsingComputer, true),
        ("bot_computer_windows", UsingComputer, true),
        ("mcp_call", UsingApp, true),
        ("http_request", ContactingService, true),
        ("task", Delegating, true),
        ("message", Delegating, false),
        ("wait", Delegating, false),
    ] {
        assert_eq!(tool(name), Some((kind, purpose)), "{name}");
    }
    for name in [
        "mcp_list",
        "mcp_register",
        "tool_search",
        "ask_question",
        "work_status",
        "vault_list",
        "show_card",
    ] {
        assert_eq!(tool(name), None, "{name}");
    }
}

#[tokio::test]
async fn late_details_cannot_replace_a_lower_sibling_new_step_settlement_or_handoff() {
    let db = tempfile::NamedTempFile::new().unwrap();
    let store = Store::open(db.path()).unwrap();
    let bot = store.create_bot("Reviewer".into()).await.unwrap().id;
    let mut app = App::new();
    crate::agent::recovery::register(&mut app, &store);
    crate::agent::conversation::add(&mut app, tokio::sync::mpsc::unbounded_channel().1);
    let world = app.world_mut();
    let root = world.spawn(BotAgent(bot)).id();
    let model = EffectId::from_raw(1);
    let candidate = |call, index| Selection {
        call,
        model,
        at: CallRef {
            reply: "m4".parse().unwrap(),
            index,
        },
        kind: ActivityKind::Searching,
    };
    let earlier = candidate(world.spawn_empty().id(), 1);
    let later = candidate(world.spawn_empty().id(), 2);
    for cause in [
        "current",
        "scrub failure",
        "lower sibling",
        "next model",
        "steering",
        "settlement",
        "handoff",
    ] {
        let turn = world.spawn(TurnOf(root)).id();
        let mut reply = world.get_mut::<ReplyTurn>(turn).unwrap();
        let id = reply.id;
        reply.begin_model_step(model, 0);
        reply.select_activity(later);
        store.begin_activity(bot, id, vec![1], ActivityStart::Message);
        store.publish_activity_status(bot, id, bare(ActivityKind::Searching));
        // Hold the scrubber result until the competing event has taken effect.
        let (send, result) = oneshot::channel();
        world.entity_mut(turn).insert(Pending {
            selection: later,
            result,
        });
        world.run_system_once(finish_details).unwrap();
        match cause {
            "lower sibling" => {
                let mut reply = world.get_mut::<ReplyTurn>(turn).unwrap();
                reply.select_activity(earlier);
                reply.select_activity(later);
                assert!(reply.selection() == Some(earlier));
            }
            "next model" | "steering" => {
                world
                    .get_mut::<ReplyTurn>(turn)
                    .unwrap()
                    .begin_model_step(EffectId::from_raw(2), usize::from(cause == "steering"));
                store.publish_activity_status(bot, id, bare(ActivityKind::Thinking));
            }
            "settlement" => {
                world
                    .entity_mut(turn)
                    .insert(TurnOutcome::Failed("failed".into()));
            }
            "handoff" => store.begin_activity(bot, Uuid::new_v4(), vec![2], ActivityStart::Message),
            _ => {}
        }
        let mut live = store.subscribe_replies(bot).unwrap();
        if cause == "scrub failure" {
            drop(send);
        } else {
            send.send(Activity {
                text: Some("Finding reports".into()),
                ..bare(ActivityKind::Searching)
            })
            .unwrap();
        }
        world.run_system_once(finish_details).unwrap();
        assert_eq!(
            live.replies.try_recv().is_ok(),
            cause == "current",
            "{cause}"
        );
        assert!(world.get::<Pending>(turn).is_none(), "{cause}");
    }
}

#[test]
fn purpose_decoding_keeps_the_wrapped_arguments_strict() {
    #[derive(Debug, serde::Deserialize, PartialEq)]
    #[serde(deny_unknown_fields)]
    struct Strict {
        url: String,
    }

    let decoded: WithPurpose<Strict> = serde_json::from_value(
        serde_json::json!({ "url": "https://example.org", "purpose": "Reading the page" }),
    )
    .unwrap();
    assert_eq!(
        decoded.operation,
        Strict {
            url: "https://example.org".into()
        }
    );
    let bare: WithPurpose<Strict> =
        serde_json::from_value(serde_json::json!({ "url": "u" })).unwrap();
    assert_eq!(bare.operation.url, "u");

    for rejected in [
        serde_json::json!({ "url": "u", "purpose": "p", "credential": ["typo"] }),
        serde_json::json!({ "url": "u", "purpose": 3 }),
    ] {
        assert!(
            serde_json::from_value::<WithPurpose<Strict>>(rejected.clone()).is_err(),
            "{rejected}"
        );
    }
}
