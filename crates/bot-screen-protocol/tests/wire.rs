use metheus_bot_screen_protocol::{
    Input, InputEvent, LeaseKind, MAX_REPLY_BYTES, Observation, Operation, Reply, Request,
    ScreenState, State, VERSION,
};
use serde_json::json;
use uuid::Uuid;

#[test]
fn stop_requires_new_revision_and_all_attestations() {
    let bot = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let next_revision = Uuid::new_v4();
    let stop = Request::new(
        bot,
        Operation::Stop {
            revision,
            next_revision,
        },
    );
    let stopped = |revision| {
        State::Stopped(metheus_bot_screen_protocol::StopEvidence::verified(
            revision,
        ))
    };
    assert!(stop.reply(stopped(revision)).is_err());
    let wire = stop.reply(stopped(next_revision)).unwrap();
    for field in [
        "input_idle",
        "observation_idle",
        "cleanup_complete",
        "target_verified",
    ] {
        let mut invalid: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        invalid["state"][field] = json!(false);
        // An unconfirmed stop fails this request, not the shared channel.
        let incomplete = Reply::decode(format!("{invalid}\n").as_bytes()).unwrap();
        assert!(!incomplete.matches(&stop), "{field}");
    }
    let reply = Reply::decode(&wire).unwrap();
    assert!(reply.matches(&stop));
    assert!(!reply.matches(&Request::new(bot, Operation::Probe {})));
    assert!(
        Request::new(
            bot,
            Operation::Resume {
                revision,
                next_revision: revision
            }
        )
        .encode()
        .is_err()
    );
}

#[test]
fn input_is_bounded_at_both_ends() {
    let bot = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let input = |input| Request::new(bot, Operation::Input { revision, input }).encode();
    for text in [String::new(), "a\0b".into(), "字".repeat(4096)] {
        assert!(input(Input::Text { text }).is_err());
    }
    let wire = input(Input::Text {
        text: "你好🌍".into(),
    })
    .unwrap();
    assert!(Request::decode(&wire).is_ok());
    assert!(
        input(Input::Event {
            event: InputEvent::Move { x: 1280, y: 0 }
        })
        .is_err()
    );
    let invalid = json!({"version":1,"id":bot,"bot":bot,"operation":{"op":"input","revision":revision,"input":{"event":{"kind":"wheel","x":1,"y":2,"dx":5,"dy":0}}}});
    assert!(Request::decode(format!("{invalid}\n").as_bytes()).is_err());
}

#[test]
fn screen_refusals_are_specific_to_the_operation_and_revision() {
    let bot = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let next_revision = Uuid::new_v4();
    for (operation, status) in [
        (Operation::Close { revision }, "pinned"),
        (
            Operation::Stop {
                revision,
                next_revision,
            },
            "transition_in_progress",
        ),
        (
            Operation::Resume {
                revision,
                next_revision,
            },
            "transition_in_progress",
        ),
        (Operation::Open { revision }, "queue_full"),
    ] {
        let request = Request::new(bot, operation);
        let matches = |status: &str, revision: Uuid| {
            let wire = json!({"version":VERSION,"id":request.id,"bot":bot,"state":{"status":status,"revision":revision}});
            Reply::decode(format!("{wire}\n").as_bytes())
                .unwrap()
                .matches(&request)
        };
        assert!(matches(status, revision));
        assert!(!matches(status, next_revision));
        let conflict = status == "transition_in_progress";
        assert_eq!(matches("transition_in_progress", revision), conflict);
        assert_eq!(matches("queue_full", revision), !conflict);
        assert_eq!(matches("pinned", revision), status == "pinned");
    }
}

#[test]
fn previews_are_lease_and_revision_bound_and_never_part_of_a_probe() {
    let bot = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let lease = Uuid::new_v4();
    for op in [
        Operation::Open { revision },
        Operation::Close { revision },
        Operation::Windows { revision },
        Operation::Thumbnail { revision },
        Operation::Screenshot { revision },
        Operation::Retain {
            revision,
            lease,
            kind: LeaseKind::Controller,
        },
        Operation::Retain {
            revision,
            lease,
            kind: LeaseKind::Viewer,
        },
        Operation::Release { revision, lease },
        Operation::Cancel { target: lease },
    ] {
        let request = Request::new(bot, op);
        let decoded = Request::decode(&request.encode().unwrap()).unwrap();
        assert_eq!(decoded.id, request.id);
    }
    let active = |jpeg| State::Available {
        revision,
        observation: Observation {
            screen: Some(ScreenState::Active),
            jpeg,
            ..Default::default()
        },
    };
    let probe = Request::new(bot, Operation::Probe {});
    assert!(probe.reply(active(None)).is_ok());
    assert!(probe.reply(active(Some("YWJj".into()))).is_err());
    let thumb = Request::new(bot, Operation::Thumbnail { revision });
    assert!(thumb.reply(active(Some("a".repeat(61444)))).is_err());
    assert!(thumb.reply(active(Some("!!!!".into()))).is_err());
    assert!(thumb.reply(State::QueueFull { revision: bot }).is_err());
    assert!(Reply::decode(&vec![0; MAX_REPLY_BYTES + 1]).is_err());
}

#[test]
fn browser_rejects_unsafe_urls_cross_bot_downloads_and_anonymous_controls() {
    use metheus_bot_screen_protocol::browser::{Action, Document, Element, Inspection, Output};
    let bot = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let page = Uuid::new_v4();
    let url = "https://example.org/".to_owned();
    let request = |action| Request::new(bot, Operation::Browser { revision, action });
    for url in ["chrome://settings", "https://user@host/", "file:///tmp"] {
        assert!(
            request(Action::WebOpen { url: url.into() })
                .encode()
                .is_err()
        );
    }
    let mut pages = serde_json::to_value(request(Action::WebPages {})).unwrap();
    pages["operation"]["action"]["url"] = json!(url);
    assert!(Request::decode(format!("{pages}\n").as_bytes()).is_err());
    let read = request(Action::WebRead(Inspection::Anonymous {
        page,
        url: url.clone(),
    }));
    let response = |web| State::Available {
        revision,
        observation: Observation {
            screen: Some(ScreenState::Active),
            browser_actions: true,
            web: Some(web),
            ..Default::default()
        },
    };
    assert!(
        read.reply(response(Output::Read {
            text: String::new(),
            elements: vec![Element {
                element: page,
                kind: "link".into(),
                label: String::new()
            }]
        }))
        .is_err()
    );
    let document = Document {
        page,
        url,
        account: "demo".into(),
        identity_path: "/account".into(),
    };
    let download = request(Action::WebDownload {
        document,
        element: Uuid::new_v4(),
    });
    assert!(Request::decode(&download.encode().unwrap()).is_ok());
    let mut extra = serde_json::to_value(&download).unwrap();
    extra["operation"]["action"]["extra"] = json!(true);
    assert!(Request::decode(format!("{extra}\n").as_bytes()).is_err());
    for owner in [bot, Uuid::new_v4()] {
        let path = format!("Downloads/{owner}/report.pdf");
        assert_eq!(
            download.reply(response(Output::Download { path })).is_ok(),
            owner == bot
        );
    }
}

#[test]
fn short_observations_cannot_consume_a_screenshot_budget() {
    let revision = Uuid::new_v4();
    let windows = Request::new(Uuid::new_v4(), Operation::Windows { revision });
    let observation = Observation {
        windows: Some(vec!["a".repeat(4096); 16]),
        ..Default::default()
    };
    assert!(
        windows
            .reply(State::Available {
                revision,
                observation
            })
            .is_err()
    );
}

#[test]
fn probe_has_no_allocation_options_or_revision() {
    let bot = Uuid::new_v4();
    let request = Request::new(bot, Operation::Probe {});
    let wire = request.encode().unwrap();
    assert_eq!(wire.last(), Some(&b'\n'));
    let probe = json!({"version":1,"bot":bot,"id":request.id,"operation":{"op":"probe"}});
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&wire).unwrap(),
        probe
    );
    assert_eq!(Request::decode(&wire).unwrap().bot, bot);
    for (key, value) in [
        ("version", json!(2)),
        ("id", json!(Uuid::nil())),
        ("bot", json!(Uuid::nil())),
        ("extra", json!(true)),
        ("operation", json!({"op":"probe","revision":bot})),
    ] {
        let mut invalid = probe.clone();
        invalid[key] = value;
        assert!(Request::decode(format!("{invalid}\n").as_bytes()).is_err());
    }
    assert!(Request::decode(&wire[..wire.len() - 1]).is_err());
}
