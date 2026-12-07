use std::borrow::Cow;

use metheus_credential_redaction::Scrubber;
use metheus_protocol::{Problem, ProblemBody};
use rig_core::tool::ToolErrorKind;

pub(crate) fn problem(code: Problem, message: &'static str) -> ProblemBody {
    ProblemBody::new(code, Cow::Borrowed(message))
}

pub(crate) fn tool_error(kind: ToolErrorKind) -> ProblemBody {
    let (code, message) = match kind {
        ToolErrorKind::InvalidArgs => (
            Problem::ToolInvalidArguments,
            "The tool received invalid arguments.",
        ),
        ToolErrorKind::Timeout => (Problem::ToolTimedOut, "The tool timed out."),
        ToolErrorKind::Cancelled => (Problem::ToolCancelled, "The tool call was cancelled."),
        ToolErrorKind::NotFound => (
            Problem::ToolNotFound,
            "The tool or requested resource was not found.",
        ),
        ToolErrorKind::PermissionDenied => (
            Problem::ToolPermissionDenied,
            "The tool did not have permission to continue.",
        ),
        ToolErrorKind::RateLimited => (Problem::ToolRateLimited, "The tool reached a rate limit."),
        ToolErrorKind::Provider => (
            Problem::ToolProviderFailed,
            "The service used by the tool failed.",
        ),
        ToolErrorKind::Network => (
            Problem::ToolNetworkFailed,
            "The tool could not reach its service.",
        ),
        ToolErrorKind::Other => (Problem::ToolFailed, "The tool failed."),
    };
    problem(code, message)
}

pub(crate) fn scrub_display_output(text: &str, scrubber: &Scrubber) -> String {
    const MAX_BYTES: usize = 1024;
    let mut output = scrubber.redact(text);
    if output.len() > MAX_BYTES {
        output.truncate(output.floor_char_boundary(MAX_BYTES - '…'.len_utf8()));
        output.push('…');
    }
    output
}
