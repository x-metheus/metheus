use metheus_protocol::{
    Health, MIN_CLIENT_PROTOCOL_VERSION, MIN_DAEMON_PROTOCOL_VERSION, PROTOCOL_VERSION, Problem,
    ProblemBody, SERVICE, ShellProblem, accepts_daemon,
};
use serde_json::json;
use uuid::Uuid;

#[test]
fn health_and_protocol_version_contracts_stay_frozen() {
    const {
        assert!(PROTOCOL_VERSION >= MIN_CLIENT_PROTOCOL_VERSION);
        assert!(PROTOCOL_VERSION >= MIN_DAEMON_PROTOCOL_VERSION);
    }
    assert!(!accepts_daemon(11), "v11 still exposes queued operations");
    assert!(!accepts_daemon(19), "v19 predates the Bot Library contract");
    assert!(!accepts_daemon(20), "v20 predates Bot Collaboration");
    assert!(!accepts_daemon(21), "v21 predates the protocol 22 contract");
    const { assert!(MIN_CLIENT_PROTOCOL_VERSION >= 22) };
    assert!(accepts_daemon(PROTOCOL_VERSION));
    assert!(!accepts_daemon(MIN_DAEMON_PROTOCOL_VERSION - 1));
    assert_eq!(SERVICE, "metheus-agent-daemon");

    let instance_id = Uuid::from_u128(7);
    let health = Health {
        service: SERVICE.into(),
        instance_id,
        protocol_version: PROTOCOL_VERSION,
    };
    let wire = json!({
        "service": "metheus-agent-daemon",
        "instanceId": instance_id,
        "protocolVersion": PROTOCOL_VERSION,
    });
    assert_eq!(serde_json::to_value(&health).unwrap(), wire);
    let decoded: Health = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded.service, SERVICE);
    assert_eq!(decoded.instance_id, instance_id);
    assert_eq!(decoded.protocol_version, PROTOCOL_VERSION);
}

#[test]
fn shell_problem_serializes_as_a_flat_body_with_typed_params_and_detail() {
    let mut problem = ProblemBody::shell(
        ShellProblem::ShellImageTooLarge { max_mib: 20 },
        "Image exceeded the download limit".into(),
    );
    problem.output = Some("Response exceeded the byte limit".into());

    let wire = json!({
        "code": "shell_image_too_large",
        "params": { "max_mib": 20 },
        "message": "Image exceeded the download limit",
        "output": "Response exceeded the byte limit",
    });
    assert_eq!(serde_json::to_value(&problem).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<ProblemBody>(wire).unwrap(),
        problem
    );
}

#[test]
fn stored_stream_truncation_notices_still_decode() {
    let stored = json!({
        "code": "turn_stream_truncated",
        "message": "The model provider's stream ended before the reply finished"
    });
    let problem: ProblemBody = serde_json::from_value(stored).unwrap();
    assert_eq!(
        problem.problem,
        metheus_protocol::ProblemKind::Daemon(Problem::TurnStreamTruncated)
    );
}

#[test]
fn the_daemon_problem_body_keeps_its_wire_shape() {
    let problem = ProblemBody::new(Problem::BotNotFound, "Bot not found".into());
    let wire: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/bot-not-found.json")).unwrap();

    assert_eq!(serde_json::to_value(&problem).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<ProblemBody>(wire).unwrap(),
        problem
    );
}
