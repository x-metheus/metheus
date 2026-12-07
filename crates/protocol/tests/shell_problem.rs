use metheus_protocol::{Problem, ProblemBody, ShellProblem};
use serde_json::json;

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
