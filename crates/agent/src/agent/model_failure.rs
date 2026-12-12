use rig_core::error::{ErrorKind, ErrorReport};

use metheus_daemon_core::store::work::TurnFailure;

#[derive(Clone, Copy)]
pub(super) enum StreamProgress {
    BeforeOutput,
    AfterOutput,
}

pub(super) fn classify_model_error(error: &ErrorReport, progress: StreamProgress) -> TurnFailure {
    let provider_unavailable = matches!(error.kind, ErrorKind::Http | ErrorKind::Timeout)
        // Rig 0.47.1 classifies a truncated stream as a retryable Response.
        || (matches!(error.kind, ErrorKind::ProviderResponse | ErrorKind::Response)
            && error.retryable);
    match error.http_status {
        Some(401 | 403) => TurnFailure::ProviderAuthentication,
        Some(429) => TurnFailure::ProviderRateLimit,
        Some(500..=599) => TurnFailure::ProviderUnavailable,
        _ if error.refusal => TurnFailure::EmptyModelReply,
        Some(_) => TurnFailure::BotFailed,
        _ if provider_unavailable && matches!(progress, StreamProgress::AfterOutput) => {
            TurnFailure::StreamTruncated
        }
        _ if provider_unavailable => TurnFailure::ProviderUnavailable,
        _ => TurnFailure::BotFailed,
    }
}

#[cfg(test)]
mod tests {
    use metheus_protocol::{Problem, ProblemKind};

    use super::*;

    #[test]
    fn model_failure_keeps_http_status_precedence_after_output() {
        for (status, code) in [
            (401, Problem::TurnProviderAuthenticationFailed),
            (403, Problem::TurnProviderAuthenticationFailed),
            (429, Problem::TurnProviderRateLimited),
            (500, Problem::TurnProviderUnavailable),
            (503, Problem::TurnProviderUnavailable),
            (400, Problem::TurnBotFailed),
        ] {
            let error = ErrorReport::new(ErrorKind::Http, "fixture").with_http_status(status);
            let expected = ProblemKind::Daemon(code);
            for progress in [StreamProgress::BeforeOutput, StreamProgress::AfterOutput] {
                let failure = classify_model_error(&error, progress);
                assert_eq!(failure.problem().problem, expected);
            }
        }
    }

    #[test]
    fn infrastructure_failures_without_status_account_for_output_already_sent() {
        for error in [
            ErrorReport::new(ErrorKind::Http, "fixture"),
            rig_core::serve::stream_truncated(),
            ErrorReport::new(ErrorKind::Response, "private provider diagnostic")
                .with_retryable(true),
        ] {
            assert!(matches!(
                classify_model_error(&error, StreamProgress::BeforeOutput),
                TurnFailure::ProviderUnavailable
            ));
            assert!(matches!(
                classify_model_error(&error, StreamProgress::AfterOutput),
                TurnFailure::StreamTruncated
            ));
        }
        let mut refusal = ErrorReport::new(ErrorKind::ProviderResponse, "fixture");
        refusal.refusal = true;
        assert!(matches!(
            classify_model_error(&refusal, StreamProgress::AfterOutput),
            TurnFailure::EmptyModelReply
        ));
    }
}
