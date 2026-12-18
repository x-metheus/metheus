use rig_core::error::{ErrorKind, ErrorReport};

use metheus_daemon_core::store::work::TurnFailure;

pub(super) fn classify_model_error(error: &ErrorReport) -> TurnFailure {
    let provider_unavailable = matches!(error.kind, ErrorKind::Http | ErrorKind::Timeout)
        || (matches!(
            error.kind,
            ErrorKind::ProviderResponse | ErrorKind::Response
        ) && error.retryable);
    match error.http_status {
        Some(401 | 403) => TurnFailure::ProviderAuthentication,
        Some(429) => TurnFailure::ProviderRateLimit,
        Some(500..=599) => TurnFailure::ProviderUnavailable,
        _ if error.refusal => TurnFailure::EmptyModelReply,
        Some(_) => TurnFailure::BotFailed,
        _ if provider_unavailable => TurnFailure::ProviderUnavailable,
        _ => TurnFailure::BotFailed,
    }
}

#[cfg(test)]
mod tests {
    use metheus_protocol::{Problem, ProblemKind};

    use super::*;

    #[test]
    fn model_failure_keeps_http_status_and_refusal_precedence() {
        for (status, code) in [
            (401, Problem::TurnProviderAuthenticationFailed),
            (403, Problem::TurnProviderAuthenticationFailed),
            (429, Problem::TurnProviderRateLimited),
            (500, Problem::TurnProviderUnavailable),
            (503, Problem::TurnProviderUnavailable),
            (400, Problem::TurnBotFailed),
        ] {
            let mut error = ErrorReport::new(ErrorKind::Http, "fixture").with_http_status(status);
            assert_eq!(
                classify_model_error(&error).problem().problem,
                ProblemKind::Daemon(code.clone())
            );
            error.refusal = true;
            let expected = if status == 400 {
                Problem::TurnEmptyModelReply
            } else {
                code
            };
            assert_eq!(
                classify_model_error(&error).problem().problem,
                ProblemKind::Daemon(expected)
            );
        }
    }

    #[test]
    fn infrastructure_failures_without_status_allow_retry_unless_refused() {
        for mut error in [
            ErrorReport::new(ErrorKind::Http, "fixture"),
            ErrorReport::new(ErrorKind::Timeout, "fixture").with_retryable(true),
            rig_core::serve::stream_truncated(),
            ErrorReport::new(ErrorKind::Response, "fixture").with_retryable(true),
            ErrorReport::new(ErrorKind::ProviderResponse, "fixture").with_retryable(true),
        ] {
            assert!(matches!(
                classify_model_error(&error),
                TurnFailure::ProviderUnavailable
            ));
            error.refusal = true;
            assert!(matches!(
                classify_model_error(&error),
                TurnFailure::EmptyModelReply
            ));
        }
    }
}
