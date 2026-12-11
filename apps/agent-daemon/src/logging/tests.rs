use metheus_protocol::Problem;

use super::*;

#[test]
fn activity_logs_at_trace_use_fixed_labels_and_coded_errors() {
    let output = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(output.reopen().unwrap())
        .finish();
    let secret = "fixture-activity-title-and-error-parameter-secret";
    tracing::subscriber::with_default(subscriber, || {
        let bot = Uuid::from_u128(1);
        for (index, (kind, destination)) in [
            (ActivityKind::Tool, DestinationKind::Mcp),
            (ActivityKind::Subagent, DestinationKind::Model),
            (ActivityKind::Precheck, DestinationKind::Daemon),
            (ActivityKind::ScheduledTask, DestinationKind::Model),
        ]
        .into_iter()
        .enumerate()
        {
            let problem = ProblemKind::Daemon(Problem::ApprovalMcpPermissionRequired {
                connection: secret.to_owned(),
            });
            Activity::start(
                bot,
                Uuid::from_u128(index as u128 + 2),
                kind,
                secret,
                destination,
            )
            .finish(TerminalStatus::Failed, Some(&problem));
        }
    });
    let log = std::fs::read_to_string(output.path()).unwrap();
    assert!(!log.contains(secret));
    assert_eq!(log.matches("Activity started").count(), 4);
    assert_eq!(log.matches("Activity completed").count(), 4);
    for kind in ["tool", "subagent", "precheck", "scheduled_task"] {
        assert_eq!(log.matches(&format!("activity_kind=\"{kind}\"")).count(), 2);
    }
    assert_eq!(
        log.matches("error_code=\"approval_mcp_permission_required\"")
            .count(),
        4
    );
    assert_eq!(log.matches("terminal_status=\"failed\"").count(), 4);
    assert_eq!(log.matches("duration_ms=").count(), 4);
}

#[test]
fn tool_labels_keep_known_tool_names_and_hide_others() {
    for name in [
        "shell",
        "read",
        "edit",
        "write",
        "desktop_read",
        "desktop_edit",
        "desktop_write",
        "desktop_shell",
        "http_request",
        "vault_list",
        "mcp_call",
        "attach_images",
        "ask_question",
        "recall",
        "scheduled_tasks",
        "request_credential",
    ] {
        assert_eq!(tool_name(name), name);
    }
    assert_eq!(tool_name("user-titled secret tool"), "tool");
}
